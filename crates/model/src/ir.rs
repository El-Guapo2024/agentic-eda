//! The geometry IR — `design.json`.
//!
//! One nested document that fills in stage by stage (schematic → placement →
//! routing). Frozen sections never change; the running loop regenerates only
//! its own section across N candidates. All coordinates are integer
//! nanometres (`crate::units`), as KiCad holds them: floats in a hashed file
//! are a canonicalization landmine.
//!
//! Canonical form contract (what makes byte-hash == content-hash):
//! - serialization uses sorted object keys (serde_json with BTreeMap-backed
//!   structs / preserve_order off) and no floats anywhere
//! - all IDs are derived from intent (reference designators, net names),
//!   never random — the same intent always yields the same IDs
//! - vectors are sorted by `id` before serialization

use serde::{Deserialize, Serialize};

/// Integer nanometres, KiCad's board unit. 1 mm = 1_000_000 nm. See [`crate::units`].
pub use crate::units::Nm;

/// Rotation in millidegrees (0..360_000) so 45° etc. stay exact integers.
pub type Millideg = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub struct Point {
    #[serde(deserialize_with = "crate::units::de")]
    pub x: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub y: Nm,
}

impl crate::units::Lengths for Point {
    fn scale_lengths(&mut self, k: i64) {
        self.x *= k;
        self.y *= k;
    }
}

/// The version of the design file this code writes: 2, every length in nanometres. Version 1 (and a file without `schema`) was micrometres; it is read
/// with every length x1000 ([`Design`]'s reader, `docs/NANOMETRES.md`), and written back as 2. The change is one way: an older binary reading a version 2
/// file would take every nanometre for a micrometre.
pub const SCHEMA_VERSION: u32 = 2;

/// The document's version as written: always [`SCHEMA_VERSION`], since a design in memory is always in nanometres whatever file it was read from.
pub(crate) fn write_schema<S: serde::Serializer>(_: &u32, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u32(SCHEMA_VERSION)
}

// `remote = "Self"`: the derived reader and writer are the inherent `Design::deserialize` / `Design::serialize`, which the trait impls below wrap (the
// reader to migrate an older document's units).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(remote = "Self")]
#[serde(deny_unknown_fields)]
pub struct Design {
    /// The document's version ([`SCHEMA_VERSION`]): what unit its lengths are in. Read, it is always the current one.
    #[serde(default, serialize_with = "write_schema")]
    pub schema: u32,
    pub provenance: Provenance,
    /// Filled by loop 1 (E1). Artifact 1 when frozen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schematic: Option<SchematicSection>,
    /// Schematic-derived net list: `None` for every design built by the
    /// ordinary intent -> schematic -> placement -> routing pipeline (the
    /// intent's own `ConstraintModel::nets` is already authoritative
    /// there, and `crates/cli/src/board.rs::load` leaves it alone). Set,
    /// and from then on authoritative, the first time a studio schematic
    /// `Cmd` (`crates/ops::Cmd::domain` -- `Domain::Schematic`) lands on
    /// this design: `board::reconcile_schematic` retraces `schematic`'s
    /// own wires/labels/power symbols/no-connects (the same union-find
    /// `eda_kicad::sch_import::reconcile` runs on an imported `.kicad_sch`)
    /// and writes the result here, so a hand-drawn wire that merges two
    /// nets, or a label that renames one, is reflected everywhere a net
    /// matters -- the PCB ratsnest, ERC's pin-electrical checks -- without
    /// ever touching the intent file itself. See GAPS.md #1's "one
    /// netlist" rule and `crates/ops::Cmd`'s eeschema verbs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nets: Option<Vec<crate::Net>>,
    /// Filled by loop 2 (E2). Artifact 2 when frozen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<PlacementSection>,
    /// Filled by loop 3 (E3). Artifact 3 when frozen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<RoutingSection>,
    /// Free-standing board graphics and text -- KiCad's `PCB_SHAPE` and
    /// `PCB_TEXT` -- addressable the same way routing items are. Not a
    /// staged artifact like the three above (nothing freezes it): it exists
    /// once anything has drawn on the board, whichever stage that happened
    /// in, so it is its own optional section rather than folded into
    /// placement or routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawings: Option<DrawingsSection>,
    /// The Footprint Editor's own content (GAPS.md #8): footprint
    /// definitions the user created or edited here, by name ("Lib:Name",
    /// or a bare name for one authored from scratch). This is the one
    /// section `crate::footprint::Footprint`/`Pad` (the *intent*-derived,
    /// frozen `ConstraintModel::footprints`) has an editable counterpart
    /// of -- see `LibraryFootprint`'s own doc for why it is a distinct
    /// type rather than reusing `crate::footprint::Pad` directly. Absent
    /// on a `design.json` written before this editor existed, same as
    /// every other optional section here; a board footprint keeps
    /// pointing at its `Part::footprint` name regardless of whether that
    /// name has ever been opened here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footprint_library: Option<FootprintLibrarySection>,
    /// The Symbol Editor tab's own content: symbol definitions the user
    /// created or edited here, by `lib_id` -- the exact schematic-side
    /// counterpart of `footprint_library` above (see `SymbolLibrarySection`'s
    /// own doc for why it is a distinct section rather than folded into
    /// `schematic`). Absent on a `design.json` written before this editor
    /// existed, same convention as every other optional section here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_library: Option<SymbolLibrarySection>,
    /// Every non-root sheet's own drawn content (GAPS.md #6), keyed by its
    /// `SheetInstance::file` name -- KiCad's own "one `SCH_SCREEN` per
    /// unique file" convention: two `SheetInstance`s naming the same file
    /// (the same screen placed more than once) share the one entry here.
    /// `schematic` above is always the *root* sheet's own content, never an
    /// entry in this map -- a single-sheet design (everything before this
    /// field existed, and most designs even now) has this as `None`, same
    /// "absent means nothing to add" convention as every other optional
    /// section. See `crate::hierarchy`'s own doc (eda-kicad) for how this
    /// flattens into one netlist, and `SchematicSection::instance_overrides`
    /// for how a multiply-placed screen's own symbols get a different
    /// Reference per placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_contents: Option<std::collections::BTreeMap<String, SchematicSection>>,
    /// Project-scoped bus aliases (GAPS.md #20) — see [`BusAlias`]'s own
    /// doc for why these live here (one list for the whole design) rather
    /// than inside each `SchematicSection`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bus_aliases: Vec<BusAlias>,
}

impl Design {
    /// Backfill `id` on every routing/drawing item that does not have one
    /// yet (empty string: absent from an old `design.json`, or from a
    /// `RoutingSection`/`DrawingsSection` built by hand in a test). Ids are
    /// derived from each item's own content (see `RoutingSection` and
    /// `DrawingsSection`), so calling this on the same design ever again is
    /// a no-op, and calling it on two structurally-identical designs gives
    /// the same ids both times.
    pub fn assign_missing_ids(&mut self) {
        if let Some(sch) = &mut self.schematic {
            sch.assign_missing_ids();
        }
        if let Some(rt) = &mut self.routing {
            rt.assign_missing_ids();
        }
        if let Some(dr) = &mut self.drawings {
            dr.assign_missing_ids();
        }
        if let Some(lib) = &mut self.footprint_library {
            lib.assign_missing_ids();
        }
        if let Some(lib) = &mut self.symbol_library {
            lib.assign_missing_ids();
        }
        if let Some(screens) = &mut self.sheet_contents {
            for sch in screens.values_mut() {
                sch.assign_missing_ids();
            }
        }
    }
}

/// Every design.json can be traced to exactly what produced it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub engine_version: String,
    /// blake3 of the canonical intent slice this document was derived from.
    pub intent_hash: String,
    pub seed: u64,
    /// Per-stage hashes of the consumed intent slice, so adding a routing
    /// constraint later does not unfreeze the schematic (staged intent).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage_hashes: Vec<StageHash>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageHash {
    pub stage: Stage,
    pub intent_slice_hash: String,
    /// Set when the user acked this stage's render; freezes the section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen_at: Option<String>, // RFC 3339
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Schematic,
    Placement,
    Routing,
}

// ---------- stage 1: schematic ----------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchematicSection {
    /// Sorted by `(id, unit)`. Several entries can share one `id`: a
    /// multi-unit part (an op-amp's gates, a logic chip's one shared
    /// power unit, ...) is one `ConstraintModel::Part`/one footprint, one
    /// reference, placed as several `SymbolInstance`s -- one per used unit
    /// -- that all carry that same `id` and differ only by `unit`. A
    /// single-unit part (everything before multi-unit support existed, and
    /// the overwhelming majority of parts even now) still has exactly one.
    pub symbols: Vec<SymbolInstance>,
    /// Sorted by (net, then first point).
    pub wires: Vec<Wire>,
    /// Net label placements, sorted by (net, at).
    #[serde(default)]
    pub labels: Vec<NetLabel>,
    /// `T`: free-standing text, sorted by (content, at). See
    /// [`SchematicText`]'s own doc for why it's separate from `labels`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<SchematicText>,
    /// Power symbols (KiCad's `power:GND`/`power:VCC`/... instances) —
    /// one per power/ground pin, in place of a wire to a rail. Sorted by
    /// `id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub power_symbols: Vec<PowerSymbol>,
    /// No-connect flags (KiCad's `no_connect`): one at every pin the
    /// intent marks `nc`, so ERC does not report it unconnected. Sorted
    /// by `at`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub no_connects: Vec<NoConnect>,
    /// Bus entries (GAPS.md #20) — see [`BusEntry`]'s own doc.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bus_entries: Vec<BusEntry>,
    /// Explicit junctions (`J`) -- see [`Junction`]. Additive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub junctions: Vec<Junction>,
    /// Graphic lines on the notes layer (`I`) -- see [`SchLine`]. Additive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<SchLine>,
    /// Drawn shapes, text boxes, rule areas, directive labels, locks and body styles -- see
    /// [`crate::sch_extras::SchExtras`]. Additive; empty (and not written) for every design that
    /// never used those tools.
    #[serde(default, skip_serializing_if = "crate::sch_extras::SchExtras::writes_nothing")]
    pub extras: crate::sch_extras::SchExtras,
    /// Accepted ("excluded") ERC findings -- `dialog_erc.cpp`'s own
    /// per-sheet `SCHEMATIC::RecordERCExclusions`. Sorted by (check,
    /// location); see [`ErcExclusion`]'s own doc for why it has no `id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub erc_exclusions: Vec<ErcExclusion>,
    /// Per-design ERC pin-to-pin conflict matrix override --
    /// `ERC_SETTINGS::m_PinMap` (`erc_settings.cpp`), edited by
    /// `panel_setup_pinmap.cpp`. `None` (every design written before this
    /// existed) means KiCad's own default map (`m_defaultPinMap`): the
    /// derived project file then carries no `pin_map` and kicad-cli's ERC
    /// uses its own table. See [`ErcPinMap`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erc_pin_map: Option<ErcPinMap>,
    /// User-defined symbol fields (`SCH_FIELD`s beyond Reference/Value/
    /// Footprint/Datasheet), edited from the Symbol Fields Table
    /// (`dialog_symbol_fields_table.cpp`): reference -> (field name ->
    /// text). Part-wide, keyed by reference, for the same reason
    /// `value`/`footprint`/`datasheet` are (every unit of a multi-unit
    /// part shares them). A key with an empty value is a user-added
    /// column KiCad's `ApplyData` would also create as an empty field
    /// (`userAdded`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub user_fields: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    /// Where the fields of each placed symbol, power symbol and sheet are drawn, by [`field_key`] (a power symbol's id, a sheet's id):
    /// see [`FieldPlacement`]. An item with no entry has its fields placed the way KiCad's Autoplace Fields would
    /// (`eda_engine::fields`), so a design written before this existed reads the same as one that has them.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub field_layout: std::collections::BTreeMap<String, Vec<FieldPlacement>>,
    /// Title block. `None` keeps relying on the caller-supplied
    /// `ExportMeta` (title/date) the way every export always has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_block: Option<TitleBlock>,
    /// Child hierarchical sheets placed directly on *this* sheet -- each
    /// one's own content lives in `Design::sheet_contents[sheet.file]`, not
    /// here (GAPS.md #6). Empty for a single-sheet design, same as always.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sheets: Vec<SheetInstance>,
    /// `SCH_SYMBOL_INSTANCE`-style per-placement overrides for this
    /// screen's own symbols, keyed by `SymbolPathOverride::sheet_path` --
    /// only ever non-empty on a screen shown on more than one sheet path
    /// (placed twice, or inside a screen that is), and empty on the root
    /// sheet (nothing ever places it). See
    /// [`SymbolPathOverride`]'s own doc for why `at`, not a stored id, is
    /// the per-symbol key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instance_overrides: Vec<SymbolPathOverride>,
    /// True when this section was built by `eda_kicad::import_kicad_sch`
    /// from a real `.kicad_sch` file, rather than by this project's own
    /// `derive_schematic`. The two disagree on what `SymbolInstance::at`
    /// means: `derive_schematic` always places it at the engine's own
    /// "top-left of a synthesized box" corner (every downstream consumer —
    /// rendering, the exporter's `baked_local`, and the schematic checks'
    /// own pin resolution — agrees on that convention), while a real file's
    /// `(symbol (at X Y))` is the symbol's *native* KiCad origin, which for
    /// a real library symbol is almost never a bounding-box corner. Mixing
    /// the two conventions silently computes the wrong absolute pin
    /// position for an imported real symbol (`resolve_pins`' original bug
    /// this field exists to fix — see its own doc comment); setting this
    /// flag lets that one function recover the correct point the same way
    /// `import_kicad_sch::reconcile` itself does, without changing
    /// anything for a schematic this project generated itself. `#[serde(default)]`
    /// so every existing `design.json`/engine-constructed section (and
    /// every other crate's existing `SchematicSection { .. }` literal)
    /// keeps today's (correct, for them) engine-box behavior unchanged.
    #[serde(default)]
    pub imported_from_kicad: bool,
}

fn d_unit_one() -> u32 {
    1
}
fn is_unit_one(u: &u32) -> bool {
    *u == 1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SymbolInstance {
    /// Reference designator from intent ("U1") — the stable ID.
    pub id: String,
    pub at: Point,
    pub rot: Millideg,
    /// `X` ("Mirror Horizontally", KiCad's `SYM_MIRROR_Y`): negates local X
    /// before rotation. See [`Cmd::MirrorSymbol`](../../eda_ops/enum.Cmd.html)'s
    /// own doc.
    #[serde(default)]
    pub mirrored: bool,
    /// `Y` ("Mirror Vertically", KiCad's `SYM_MIRROR_X`): the other axis --
    /// never both at once in practice (KiCad's own symbols never carry two
    /// mirror flags; `transform_local_point` composes them as "cancel the
    /// library Y-up/Y-down flip instead of negating local X" rather than
    /// a true second negation, see its own doc comment for why). Added
    /// after `mirrored` already existed and was widely depended on, so
    /// this is a new, separate field rather than widening `mirrored` into
    /// an enum -- see PARITY-sch.md's own note on why that was deferred
    /// originally.
    #[serde(default)]
    pub mirror_y: bool,
    /// KiCad library id this instance draws from ("Device:R",
    /// "Regulator_Linear:AMS1117-3.3"), resolved by
    /// `eda_model::symbol::resolve_lib_id` — see [`crate::Part::symbol`].
    /// Empty on a `design.json` written before this field existed; the
    /// exporter treats that the same as the synthetic `"eda:<id>"` form
    /// (a generic box synthesized from the part's own pins).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lib_id: String,
    /// KiCad unit index (1-based) -- which unit of a multi-unit symbol this
    /// placed instance draws (see `SchematicSection::symbols`'s own doc on
    /// several instances sharing one `id`). Always 1 for a single-unit
    /// part, which is every part this port places on its own
    /// (`derive_schematic`'s own generator never splits a resolved
    /// multi-unit symbol across several placed instances -- a documented
    /// scope limit, not a bug: every unit it needs is still present as
    /// `ConstraintModel::Part::pins`, just all drawn on one instance) --
    /// real multi-unit placement is read from an imported `.kicad_sch`, or
    /// built up one `Cmd::AddSymbol` at a time in the studio editor.
    #[serde(default = "d_unit_one", skip_serializing_if = "is_unit_one")]
    pub unit: u32,
    /// The instance's own `Value` field — carried here (not just read from
    /// `ConstraintModel::Part::value`) so a schematic read from a foreign
    /// `.kicad_sch`, with no accompanying intent, is still self-contained.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// The instance's own `Footprint` field, same reasoning as `value`. Empty is "unset": the symbol shows and the derived `.kicad_sch` writes its
    /// part's footprint ([`crate::footprint::symbol_footprint_field`]), unless [`Self::no_footprint`] says it has none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub footprint: String,
    /// The instance's own `Datasheet` field, same reasoning as `value`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub datasheet: String,
    /// `SCH_SYMBOL::GetDNP` ("Do not populate", `eeschema.EditorControl.setDNP`): the part is drawn but not
    /// assembled. The derived `.kicad_sch` carries it as `(dnp yes)`, so kicad-cli's BOM, netlist and ERC see it.
    /// Kept in step across every placed unit of one reference (`SCH_EDIT_TOOL::SetAttribute` collects the other units).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dnp: bool,
    /// `GetExcludedFromBOM` (`setExcludeFromBOM`): left out of the bill of materials -- `(in_bom no)`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclude_from_bom: bool,
    /// `GetExcludedFromBoard` (`setExcludeFromBoard`): no footprint for it on the board -- `(on_board no)`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclude_from_board: bool,
    /// `GetExcludedFromSim` (`setExcludeFromSimulation`): left out of the SPICE netlist -- `(exclude_from_sim yes)`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclude_from_sim: bool,
    /// The Footprint field was emptied (CvPcb's Delete, `CVPCB_ASSOCIATION_TOOL::DeleteAssoc`; Symbol Properties, the Fields Table or Find and
    /// Replace leaving it blank): the symbol has no footprint, as a KiCad `SCH_SYMBOL` whose `FOOTPRINT` field is empty has none, and the derived
    /// `.kicad_sch` writes the field empty instead of the part's footprint (UI-LEFT-2 LL7 after XX4). Only meaningful with an empty `footprint`;
    /// [`Self::set_footprint`] keeps the two in step. Additive: absent in an older `design.json` reads as "unset, the part's".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_footprint: bool,
}

impl SymbolInstance {
    /// Sets the Footprint field as an edit sets it (`SCH_FIELD::SetText`): an empty text is "no footprint" ([`Self::no_footprint`]), any other
    /// text is the symbol's own.
    pub fn set_footprint(&mut self, text: &str) {
        self.footprint = text.to_string();
        self.no_footprint = text.is_empty();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wire {
    /// Stable id (`wire_xxxxxxxxxxxx`), deterministic from `pts` — same
    /// `next_item_id` scheme as `Track`/`Shape`/etc (see
    /// `SchematicSection::assign_missing_ids`). Empty on a `design.json`
    /// written before the studio editor could select/delete a wire by id;
    /// backfilled the same way those other items are.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub net: String,
    /// Pins this wire lands on, as "REF.PIN" ("U1.3") — borrowed from
    /// Circuit JSON's first-class ports: gates check connectivity exactly
    /// instead of re-inferring it from geometry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<String>,
    /// Polyline in sheet coordinates.
    pub pts: Vec<Point>,
    /// True for a bus wire (KiCad's `LAYER_BUS` vs `LAYER_WIRE` -- the same
    /// `SCH_LINE`, just a different layer; GAPS.md #20). `net` on a bus
    /// wire carries whatever name/vector/group text a touching label gave
    /// it, same mechanism as a plain wire -- this flag is what tells
    /// `crate::bus` (eda-kicad) that name needs bus *expansion* rather than
    /// being one plain net, and is also what `bus_to_net_conflict` compares
    /// across a resolved group to catch a plain wire touching a bus
    /// directly with no [`BusEntry`] between them.
    #[serde(default)]
    pub bus: bool,
}

impl Wire {
    fn id_seed(&self) -> String {
        let pts: Vec<String> = self.pts.iter().map(|p| format!("{},{}", p.x, p.y)).collect();
        pts.join(";")
    }
}

/// Local-label shape: unused (locals carry no shape), but a global/
/// hierarchical label's own signal-flow shape — KiCad's own 5-value
/// vocabulary, shared with a hierarchical sheet pin's shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelShape {
    Input,
    Output,
    Bidirectional,
    TriState,
    #[default]
    Passive,
}

/// Which of KiCad's three label kinds a [`NetLabel`] is. Local connects
/// same-named nets anywhere on *this* sheet (what `derive_schematic`
/// emits today — a single-sheet design has no need for the other two);
/// Global connects same-named nets across the whole schematic/hierarchy;
/// Hierarchical connects a sheet's own net out to a parent sheet's pin of
/// the same name. Kept as a real enum (not inferred from context) so a
/// schematic read from a real, hierarchical KiCad file round-trips which
/// kind each label actually was.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum LabelKind {
    #[default]
    Local,
    Global { shape: LabelShape },
    Hierarchical { shape: LabelShape },
}

impl LabelKind {
    pub fn is_local(&self) -> bool {
        *self == LabelKind::Local
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetLabel {
    /// Stable id (`lbl_xxxxxxxxxxxx`) — see `Wire::id`'s doc.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub net: String,
    pub at: Point,
    #[serde(default, skip_serializing_if = "LabelKind::is_local")]
    pub kind: LabelKind,
}

impl NetLabel {
    fn id_seed(&self) -> String {
        format!("{}|{},{}", self.net, self.at.x, self.at.y)
    }
}

/// `T`: free-standing text (KiCad's own `(text ...)`) — purely cosmetic,
/// unlike [`NetLabel`]: it names no net and never participates in
/// [`crate::symbol::builtin`]/`reconcile`'s connectivity pass, so adding it
/// touches none of the "one netlist" machinery `Wire`/`NetLabel`/
/// `PowerSymbol`/`NoConnect` all feed. Deliberately minimal next to KiCad's
/// own `SCH_TEXT` (no bold/italic/justify/color yet) — those are easy,
/// independent additions later if a real need shows up; starting minimal
/// keeps this first cut small and easy to review, per the IR's own
/// "extend additively" rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchematicText {
    /// Stable id (`txt_xxxxxxxxxxxx`) — see `Wire::id`'s doc.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub content: String,
    pub at: Point,
    #[serde(default)]
    pub angle: Millideg,
    #[serde(alias = "size_um", deserialize_with = "crate::units::de")]
    pub size_nm: Nm,
}

impl SchematicText {
    fn id_seed(&self) -> String {
        format!("{}|{},{}", self.content, self.at.x, self.at.y)
    }
}

/// A KiCad power symbol instance (`power:GND`, `power:VCC`, a custom
/// rail...) — what a power/ground pin gets instead of a wire to a rail.
/// Placed with its own connection pin exactly on the host pin's stub tip
/// (KiCad treats two coincident pins as joined with no wire needed), so
/// this never needs a `Wire` entry of its own.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerSymbol {
    /// Synthetic reference, KiCad's own auto-numbered convention
    /// ("#PWR01"). Unique within the sheet, but deliberately not a
    /// `ConstraintModel::Part` reference — a power symbol is not a part.
    pub id: String,
    /// "power:GND", "power:VCC", "power:+3V3", ... — see
    /// `eda_model::symbol::builtin`.
    pub lib_id: String,
    pub at: Point,
    pub rot: Millideg,
    /// The net this symbol asserts (its own `Value` field in KiCad).
    pub net: String,
    /// The real part pin this symbol is attached to, as "REF.PIN" — so
    /// ERC and any other consumer can tell which physical pin a power
    /// symbol speaks for without re-deriving it from position.
    pub pin: String,
}

/// A KiCad `no_connect` flag: an explicit "this pin is deliberately
/// unconnected" marker, required at every `nc`-kind pin or KiCad's ERC
/// reports it unconnected.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoConnect {
    /// Stable id (`nc_xxxxxxxxxxxx`) — see `Wire::id`'s doc.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub at: Point,
    /// The pin this flag marks, as "REF.PIN".
    pub pin: String,
}

impl NoConnect {
    fn id_seed(&self) -> String {
        format!("{},{}", self.at.x, self.at.y)
    }
}

/// A bus entry (`SCH_BUS_WIRE_ENTRY`, GAPS.md #20): a short diagonal stub
/// tying one specific member net into a bus. `at` and `at + size` are its
/// two endpoints in sheet coordinates (`size` carries the sign of each
/// axis, same as KiCad's own `(at)(size)` pair -- a negative component
/// picks one of the other three diagonal quadrants); which endpoint is
/// "the bus side" is never stored, only read off geometry at ERC/connectivity
/// time (`crate::bus` (eda-kicad): whichever endpoint lands on a [`Wire`]
/// with `bus: true`). KiCad's companion `SCH_BUS_BUS_ENTRY` (bus-to-bus) is
/// deliberately not ported: real KiCad's own file writer never emits one
/// any more (it silently downgrades to a plain bus line on save) and no UI
/// action in current KiCad creates one, so there is nothing to round-trip.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusEntry {
    /// Stable id (`bent_xxxxxxxxxxxx`) — see `Wire::id`'s doc.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub at: Point,
    /// Signed offset from `at` to this entry's other endpoint — real KiCad
    /// always uses a fixed ±100mil (±2.54 mm) magnitude on each axis, but
    /// nothing here enforces that; an imported file's own stored size is
    /// kept exactly.
    pub size: Point,
}

impl BusEntry {
    fn id_seed(&self) -> String {
        format!("{},{}|{},{}", self.at.x, self.at.y, self.size.x, self.size.y)
    }
}

/// An explicit junction (`SCH_JUNCTION`, the `J` tool): joins every wire that passes through or ends
/// at `at`, which is what turns two wires that merely *cross* into one net -- wires that end on each
/// other, or an end landing on another wire's middle, already join by geometry without one. It is
/// written to the `.kicad_sch` as a `(junction ...)` item and read back from one. Additive: absent
/// from every design that never placed one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Junction {
    /// Stable id (`jct_xxxxxxxxxxxx`) -- see `Wire::id`'s doc.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub at: Point,
}

impl Junction {
    fn id_seed(&self) -> String {
        format!("{},{}", self.at.x, self.at.y)
    }
}

/// A graphic polyline on the schematic's notes layer (`SCH_LINE` on `LAYER_NOTES`, drawn by the
/// `Draw Lines` tool, `I`): decoration with no electrical meaning -- never part of any net, never a
/// connection point. Written to the `.kicad_sch` as a `(polyline ...)` item and read back from one.
/// `width_nm` 0 means the default line width. Additive: absent from every design with none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchLine {
    /// Stable id (`sln_xxxxxxxxxxxx`) -- see `Wire::id`'s doc.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub pts: Vec<Point>,
    #[serde(default, skip_serializing_if = "is_zero_nm")]
    #[serde(alias = "width_um", deserialize_with = "crate::units::de")]
    pub width_nm: Nm,
}

fn is_zero_nm(v: &Nm) -> bool {
    *v == Nm::ZERO
}

fn is_zero_millideg(v: &Millideg) -> bool {
    *v == 0
}

impl SchLine {
    fn id_seed(&self) -> String {
        let pts: Vec<String> = self.pts.iter().map(|p| format!("{},{}", p.x, p.y)).collect();
        pts.join(";")
    }
}

/// A project-scoped bus alias (`BUS_ALIAS`, GAPS.md #20): a name that
/// stands in for a fixed list of member net names anywhere a bus vector/
/// group name could otherwise be written (`{MY_ALIAS}`) or, bare, as a bus
/// wire's own name directly. Real KiCad stores these in the `.kicad_pro`
/// project file (`SCHEMATIC::updateProjectBusAliases`) with a *legacy*
/// per-screen `(bus_alias ...)` `.kicad_sch` reader kept only for
/// backward compatibility (`SCH_IO_KICAD_SEXPR_PARSER::parseBusAlias`,
/// forwarding into the same project-level list) -- this project has no
/// `.kicad_pro` reader/writer at all yet, so `crate::import`/`crate::lib`
/// (eda-kicad) round-trip aliases through that same legacy per-screen
/// `(bus_alias "NAME" (members "A" "B"))` block instead, written into the
/// root screen's own file on export and collected from every screen on
/// import. Scoped at the `Design` level (not per-sheet) because that is
/// how real KiCad actually resolves them: `SCHEMATIC::GetBusAlias` searches
/// the one project-wide list regardless of which sheet is asking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusAlias {
    pub name: String,
    pub members: Vec<String>,
}

/// ERC pin-to-pin conflict matrix: `ERC_SETTINGS::m_PinMap`
/// (`erc_settings.cpp`), serialized the way KiCad's own `pin_map`
/// project-file entry is -- a 12x12 grid of `PIN_ERROR` ints (0 = OK,
/// 1 = warning, 2 = error), row/column in `ELECTRICAL_PINTYPE` order
/// (input, output, bidirectional, tri_state, passive, free, unspecified,
/// power_in, power_out, open_collector, open_emitter, no_connect).
/// `eda_kicad::custom_erc_pin_map` validates the shape and falls back to the
/// default for anything malformed, like `ERC_SETTINGS`'s own loader (a grid
/// that is not `ELECTRICAL_PINTYPES_TOTAL` square is ignored).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErcPinMap {
    pub matrix: Vec<Vec<u8>>,
}

impl ErcPinMap {
    /// KiCad's default map as the owned grid this struct stores.
    pub fn default_matrix() -> Vec<Vec<u8>> {
        DEFAULT_ERC_PIN_MAP.iter().map(|r| r.to_vec()).collect()
    }
}

const OK: u8 = 0;
const WAR: u8 = 1;
const ERR: u8 = 2;

/// KiCad's default pin-to-pin conflict matrix (`erc_settings.cpp`'s
/// `m_defaultPinMap`), transcribed verbatim: row = first pin's type,
/// column = second pin's type, in `ELECTRICAL_PINTYPE` order. `OK`/`WAR`/
/// `ERR` = no error / warning / error, exactly as KiCad ships it.
#[rustfmt::skip]
pub const DEFAULT_ERC_PIN_MAP: [[u8; 12]; 12] = [
    /*         In,  Out, Bid, 3S,  Pas, Free,Uns, PwrI,PwrO,OC,  OE,  NC  */
    /* In  */ [OK,  OK,  OK,  OK,  OK,  OK,  WAR, OK,  OK,  OK,  OK,  ERR],
    /* Out */ [OK,  ERR, OK,  WAR, OK,  OK,  WAR, OK,  ERR, ERR, ERR, ERR],
    /* Bid */ [OK,  OK,  OK,  OK,  OK,  OK,  WAR, OK,  WAR, OK,  WAR, ERR],
    /* 3S  */ [OK,  WAR, OK,  OK,  OK,  OK,  WAR, WAR, ERR, WAR, WAR, ERR],
    /* Pas */ [OK,  OK,  OK,  OK,  OK,  OK,  WAR, OK,  OK,  OK,  OK,  ERR],
    /* Free*/ [OK,  OK,  OK,  OK,  OK,  OK,  OK,  OK,  OK,  OK,  OK,  ERR],
    /* Uns */ [WAR, WAR, WAR, WAR, WAR, OK,  WAR, WAR, WAR, WAR, WAR, ERR],
    /*PwrI */ [OK,  OK,  OK,  WAR, OK,  OK,  WAR, OK,  OK,  OK,  OK,  ERR],
    /*PwrO */ [OK,  ERR, WAR, ERR, OK,  OK,  WAR, OK,  ERR, ERR, ERR, ERR],
    /* OC  */ [OK,  ERR, OK,  WAR, OK,  OK,  WAR, OK,  ERR, OK,  OK,  ERR],
    /* OE  */ [OK,  ERR, WAR, WAR, OK,  OK,  WAR, OK,  ERR, OK,  OK,  ERR],
    /* NC  */ [ERR, ERR, ERR, ERR, ERR, ERR, ERR, ERR, ERR, ERR, ERR, ERR],
];

/// An accepted ERC finding (`dialog_erc.cpp`'s own "Exclude this
/// violation" / `SCHEMATIC::RecordERCExclusions`): `(check, location)`
/// is the key the studio applies to kicad-cli's ERC report
/// (`eda_kicad_engine::ErcReport::to_json`): a finding with a listed key
/// reports as `excluded`, with no translation. No `id`
/// field -- unlike `Wire`/`NetLabel`/etc., this has nothing geometric to
/// derive one from, and the `(check, location)` pair is already a stable,
/// natural key (unlike those others, there is never more than one
/// exclusion for the same finding to disambiguate between).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErcExclusion {
    /// kicad-cli's own ERC check name ("pin_not_connected", ...).
    pub check: String,
    /// "REF", "REF.PIN", or whatever else `CheckResult::location` carried
    /// for this finding -- a finding with no location at all can never be
    /// excluded (nothing to key on), same limitation `Exclusions` itself
    /// already has.
    pub location: String,
    /// `SCH_MARKER::GetComment`: why it was waived ("Exclude with comment...", "Edit exclusion comment..."). Empty for none. Written to the
    /// derived project beside [`marker`](Self::marker), so kicad-cli's report carries it back. Additive.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// The marker of the finding as the studio worked it out from kicad-cli's report when the finding was waived (`eda_kicad::erc_exclusions`).
    /// KiCad matches a marker to its exclusion by the marker itself -- the check, the position, the items and the sheet paths -- and keeps one
    /// that matches nothing as an excluded marker of its own, so the derived project lists it only when it is known to the letter. `None`: the
    /// exclusion is the studio's alone (its marker sits somewhere kicad-cli's report cannot tell, or its check is not one the marker is known
    /// for). Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<ErcMarker>,
}

/// An ERC marker as KiCad's project keeps it in an exclusion (`SCH_MARKER`; `kiapi.schematic.ErcMarker`): what kind of finding it is, where it is,
/// which items it names and which sheets it belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErcMarker {
    /// KiCad's name for the kind of finding (`kiapi.schematic.ErcErrorType`: `ERCET_PIN_NOT_CONNECTED`, ...). It is the check, except that the pin
    /// conflict is two kinds (`ERCET_PIN_TO_PIN_WARNING`, `ERCET_PIN_TO_PIN_ERROR`).
    pub error_type: String,
    /// The marker's position in nanometres, the schematic's own unit.
    // nanometres since schema 1: an old document has them right, not scaled
    pub at_nm: [Nm; 2],
    /// The uuids of the items the finding names in the derived schematic, main item first (`RC_ITEM::GetMainItemID`, `GetAuxItemID`).
    pub items: Vec<String>,
    /// `SetSheetSpecificPath`: the sheet the marker belongs to, as the uuids from the root sheet down (`KIID_PATH`). Empty: it belongs to none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sheet: Vec<String>,
    /// `SetItemsSheetPaths`: the sheet of the main item, and of the aux item. Empty: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub main_sheet: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aux_sheet: Vec<String>,
    /// `ErcMarker.child.text_value` (`kiapi.schematic.ErcSymbolChildReference`): a generic or unresolved-variable finding on a symbol's, label's or sheet's field
    /// has no uuid of its own in the file, so the marker names its parent in `items` and the field by its text (`SCH_MARKER`'s `ToProto`). Empty: none. Additive.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub child: String,
}

/// A waived DRC violation: `BOARD_DESIGN_SETTINGS::m_DrcExclusions` with its `m_DrcExclusionComments`
/// (`dialog_drc.cpp`'s "Exclude this violation", "Exclude with comment...", Exclude Marker).
///
/// KiCad keys an exclusion by the marker (`PCB_MARKER`; `kiapi.board.DrcMarker`): the kind of check, the marker's
/// position and the uuids of the items it names. The derived project writes these as `board.design_settings.drc_exclusions`, so
/// kicad-cli reports the violation as excluded and leaves it out of a report that does not ask for exclusions. Here the identity of a
/// violation is `(check, items)` -- the uuids of the derived board's own items, which `eda_kicad::export_kicad_pcb_mapped` mints
/// deterministically, so the key survives an export and a restart -- and the report is judged against it by the studio too, since
/// kicad-cli's report carries no marker position (see [`positions_nm`](Self::positions_nm)).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrcExclusion {
    /// The check's KiCad settings key (`clearance`, `unconnected_items`, ...): `RC_ITEM::GetSettingsKey`.
    pub check: String,
    /// The uuids of the items the violation names in the derived board, main item first (`RC_ITEM::GetMainItemID` then
    /// `GetAuxItemID`); never empty.
    pub items: Vec<String>,
    /// Our ids for the same items, in the same order (`R1.2`, a track id, ...): what the studio selects. Empty when unknown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Where kicad-cli's marker for this violation may sit, in nanometres (KiCad's board unit). KiCad matches an exclusion to a marker by
    /// the marker itself, position included, and kicad-cli's report does not say where a marker is -- only where its items are. So
    /// these are the positions worth trying (the items' own, a track's middle, the middle of the first two items): the derived project
    /// lists one record for each, and the one that is the marker's is the one kicad-cli matches (the rest are dropped on load,
    /// as KiCad drops an exclusion no marker matches). Empty: the exclusion is the studio's alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    // nanometres since schema 1: an old document has them right, not scaled
    pub positions_nm: Vec<[Nm; 2]>,
    /// `PCB_MARKER::GetComment`: why it was waived. Empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
}

impl DrcExclusion {
    /// What identifies the violation: the check and the items it names, and for a marker that names no item (`copper_sliver`) where it may be.
    pub fn key(&self) -> DrcExclusionKey {
        DrcExclusionKey { check: self.check.clone(), items: self.items.clone(), positions_nm: if self.items.is_empty() { self.positions_nm.clone() } else { Vec::new() } }
    }

    /// Whether this waives the violation `(check, items)`. A violation that names no item is told apart by where its marker may be: see
    /// [`DrcExclusion::matches_at`].
    pub fn matches(&self, check: &str, items: &[String]) -> bool {
        self.check == check && self.items == items
    }

    /// [`DrcExclusion::matches`], and for a marker that names no item, one of the places it may be shared (KiCad's exclusion is the marker itself, position
    /// included: two slivers are two exclusions). No places on either side: the item-less key alone decides.
    pub fn matches_at(&self, check: &str, items: &[String], positions: &[[Nm; 2]]) -> bool {
        self.matches(check, items) && (!items.is_empty() || self.positions_nm.is_empty() || positions.is_empty() || self.positions_nm.iter().any(|p| positions.contains(p)))
    }

    /// Whether this is the exclusion `key` names ([`DrcExclusion::matches_at`] with the key's places).
    pub fn matches_key(&self, key: &DrcExclusionKey) -> bool {
        self.matches_at(&key.check, &key.items, &key.positions_nm)
    }
}

/// The identity of a [`DrcExclusion`]: what `Cmd::DeleteDrcExclusions` names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrcExclusionKey {
    pub check: String,
    pub items: Vec<String>,
    /// For a violation that names no item (`copper_sliver`): where its marker may be, which tells two of them apart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    // nanometres since schema 1: a key is a command's, never an old document's
    pub positions_nm: Vec<[Nm; 2]>,
}

/// Title block. Every field optional/empty by default; the exporter falls
/// back to its `ExportMeta` argument for `title`/`date` when this whole
/// section is absent, so existing callers are unaffected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TitleBlock {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rev: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub company: String,
    /// KiCad's `comment 1`..`comment 9`, in that order (index 0 = comment 1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<String>,
    /// The paper this sheet is drawn on ("A4", "A3", ..., KiCad's name; landscape). KiCad's Page Settings dialog edits it together
    /// with the title block, and so does this field. Empty is A4, what every sheet before this field existed was.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub paper: String,
}

/// A child hierarchical sheet, as placed on its parent sheet (GAPS.md #6).
/// `id` is this *placement*'s own stable identity -- a real file's own
/// sheet `(uuid ...)` when imported, or a deterministic id assigned the
/// same way a wire/label gets one when this project creates a sheet fresh
/// -- distinct from `file`, the name of the *content* this placement
/// shows: the same `file` can be placed more than once (KiCad's own
/// `SCH_SCREEN` sharing -- see `Design::sheet_contents`'s own doc), each
/// such placement getting its own `id` and, through it, its own
/// `SchematicSection::instance_overrides` entries for that shared
/// content's symbols. `derive_schematic` never creates one; the reader
/// descends into `file` (`sch_import::import_kicad_sch_tree`) when given a
/// directory to resolve sibling sheet files against, and only records the
/// placement without descending (as before) when given bare text with no
/// filesystem context.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SheetInstance {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    pub file: String,
    pub at: Point,
    #[serde(deserialize_with = "crate::units::de")]
    pub size: (Nm, Nm),
    /// Sheet pins on this placement's own border (`SCH_SHEET_PIN`), each
    /// tied *by name* (not by any stored link) to a hierarchical label of
    /// the same name in `file`'s own content -- kicad-cli's ERC
    /// (`hier_label_mismatch`) judges that name-only matching rule (shape
    /// is cosmetic, confirmed against
    /// `connection_graph.cpp::ercCheckHierSheets`, which never compares
    /// it).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<SheetPin>,
    /// This placement's page number (`SCH_SHEET::getPageNumber`, `(instances (project .. (path .. (page "2"))))`), set by
    /// Edit Sheet Page Number (`eeschema.EditorControl.editPageNumber`). Empty -- every sheet before this field existed -- means
    /// the sheet's place in the hierarchy (its 1-based virtual page number); Next/Previous Sheet and the plot's page order sort by it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub page: String,
}

/// One pin on a [`SheetInstance`]'s own border. `shape` is the same
/// 5-value vocabulary a hierarchical label carries (`LabelShape`) --
/// KiCad's own `SCH_SHEET_PIN : public SCH_HIERLABEL` inheritance, which is
/// why the two share a shape type here too.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SheetPin {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub shape: LabelShape,
    /// Sheet coordinates (not sheet-local) -- always on the placement's
    /// own border rectangle, same as a real `SCH_SHEET_PIN` is always
    /// `ConstrainOnEdge`-clamped there.
    pub at: Point,
}

impl SheetPin {
    fn id_seed(&self) -> String {
        format!("{}|{},{}", self.name, self.at.x, self.at.y)
    }
}

/// One placed symbol's Reference and unit *as seen through one placement* of a screen ([`Design::sheet_contents`] entry) that is shown more
/// than once -- KiCad's `SCH_SYMBOL_INSTANCE` (`sch_sheet_path.h`), which `SCH_SYMBOL::GetRef( const SCH_SHEET_PATH* )` / `SetRef` look up by the
/// whole sheet path (`SCH_SHEET_PATH::Path()`, the root sheet's uuid first). Keyed here the same way: `sheet_path` is the root-relative chain of
/// [`SheetInstance::id`]s down to the placement that shows this screen (a [`crate::sheet_list::SheetEntry::path`]), the root screen's own uuid left
/// out (the model does not keep it; the reader drops it, the writer puts it back). A screen's content is stored once, so the sheets *inside* a
/// screen shown twice have the same ids under both placements: only the whole chain tells the two placements of a screen nested in it apart
/// (KiCad QA `issue10926_1`). `at` identifies *which* symbol of the screen the reference is for (a screen's drawn content is the same under
/// every placement, so a symbol's place is a stable key within it). Absent for the common case, a screen shown once, where
/// [`SymbolInstance::id`] is the only answer.
///
/// A design file written before the whole path was kept says `parent_sheet_instance_id` (the *immediate* placement's id) instead: it is read
/// as the path of that one id, and [`crate::sheet_list::migrate_override_paths`] (run by [`Design`]'s reader) turns such a key into the whole
/// path of every placement it stood for, so an old file reads as it always did. It is written as `sheet_path` only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "SymbolPathOverrideFile")]
pub struct SymbolPathOverride {
    pub at: Point,
    /// The placement's path from the root: [`SheetInstance::id`]s, the root's own uuid left out.
    pub sheet_path: Vec<String>,
    pub reference: String,
    pub unit: u32,
}

/// [`SymbolPathOverride`] as a file has it: the whole `sheet_path`, or (a file written before it) the immediate placement's id alone.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SymbolPathOverrideFile {
    at: Point,
    #[serde(default)]
    sheet_path: Vec<String>,
    #[serde(default)]
    parent_sheet_instance_id: String,
    reference: String,
    #[serde(default = "d_unit_one")]
    unit: u32,
}

impl From<SymbolPathOverrideFile> for SymbolPathOverride {
    fn from(f: SymbolPathOverrideFile) -> Self {
        let sheet_path = if f.sheet_path.is_empty() && !f.parent_sheet_instance_id.is_empty() { vec![f.parent_sheet_instance_id] } else { f.sheet_path };
        SymbolPathOverride { at: f.at, sheet_path, reference: f.reference, unit: f.unit }
    }
}

impl SchematicSection {
    /// The body style `sym` is drawn in (`SCH_SYMBOL::GetBodyStyle`): 1, the normal one, unless `SchExtras::body_styles` says 2, the alternate ("De Morgan")
    /// one. The style of a symbol whose library symbol has no alternate is whatever is stored; [`crate::symbol::LibSymbol::in_style`] draws the normal body
    /// for it, as `SCH_SYMBOL::GetLibSymbolRef` draws a one-style symbol in any style.
    pub fn body_style_of(&self, sym: &SymbolInstance) -> u32 {
        self.extras.body_styles.get(&field_key(&sym.id, sym.unit)).copied().unwrap_or(1).max(1)
    }

    /// Assign a deterministic id to every wire/label/no-connect whose `id`
    /// is still empty — same contract as `RoutingSection::assign_missing_ids`/
    /// `DrawingsSection::assign_missing_ids` (stable per-kind processing
    /// order, so a tie only ever breaks the same way twice).
    pub fn assign_missing_ids(&mut self) {
        let mut existing: std::collections::BTreeSet<String> = self
            .wires
            .iter()
            .map(|w| &w.id)
            .chain(self.labels.iter().map(|l| &l.id))
            .chain(self.texts.iter().map(|t| &t.id))
            .chain(self.no_connects.iter().map(|nc| &nc.id))
            .chain(self.bus_entries.iter().map(|be| &be.id))
            .chain(self.junctions.iter().map(|j| &j.id))
            .chain(self.lines.iter().map(|l| &l.id))
            .filter(|s| !s.is_empty())
            .cloned()
            .collect();

        let mut order: Vec<usize> = (0..self.wires.len()).collect();
        order.sort_by(|&a, &b| self.wires[a].pts.first().cmp(&self.wires[b].pts.first()));
        for i in order {
            if self.wires[i].id.is_empty() {
                let id = next_item_id("wire", &self.wires[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.wires[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.labels.len()).collect();
        order.sort_by(|&a, &b| (&self.labels[a].net, self.labels[a].at).cmp(&(&self.labels[b].net, self.labels[b].at)));
        for i in order {
            if self.labels[i].id.is_empty() {
                let id = next_item_id("lbl", &self.labels[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.labels[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.texts.len()).collect();
        order.sort_by(|&a, &b| (&self.texts[a].content, self.texts[a].at).cmp(&(&self.texts[b].content, self.texts[b].at)));
        for i in order {
            if self.texts[i].id.is_empty() {
                let id = next_item_id("txt", &self.texts[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.texts[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.no_connects.len()).collect();
        order.sort_by(|&a, &b| self.no_connects[a].at.cmp(&self.no_connects[b].at));
        for i in order {
            if self.no_connects[i].id.is_empty() {
                let id = next_item_id("nc", &self.no_connects[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.no_connects[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.bus_entries.len()).collect();
        order.sort_by(|&a, &b| self.bus_entries[a].at.cmp(&self.bus_entries[b].at));
        for i in order {
            if self.bus_entries[i].id.is_empty() {
                let id = next_item_id("bent", &self.bus_entries[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.bus_entries[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.junctions.len()).collect();
        order.sort_by(|&a, &b| self.junctions[a].at.cmp(&self.junctions[b].at));
        for i in order {
            if self.junctions[i].id.is_empty() {
                let id = next_item_id("jct", &self.junctions[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.junctions[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.lines.len()).collect();
        order.sort_by(|&a, &b| self.lines[a].pts.first().cmp(&self.lines[b].pts.first()));
        for i in order {
            if self.lines[i].id.is_empty() {
                let id = next_item_id("sln", &self.lines[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.lines[i].id = id;
            }
        }

        self.extras.assign_missing_ids(&mut existing);

        // Sheets and their own pins: imported from a real file carries
        // real uuids already (see `sch_import`'s own sheet-parsing loop),
        // so this only ever fires for a sheet this project placed itself
        // (the `S` tool, once it exists) with no id yet.
        existing.extend(self.sheets.iter().map(|s| s.id.clone()).filter(|s| !s.is_empty()));
        existing.extend(self.sheets.iter().flat_map(|s| s.pins.iter()).map(|p| p.id.clone()).filter(|s| !s.is_empty()));
        let mut order: Vec<usize> = (0..self.sheets.len()).collect();
        order.sort_by(|&a, &b| (&self.sheets[a].file, self.sheets[a].at).cmp(&(&self.sheets[b].file, self.sheets[b].at)));
        for i in order {
            if self.sheets[i].id.is_empty() {
                let id = next_item_id("sheet", &format!("{}|{},{}", self.sheets[i].file, self.sheets[i].at.x, self.sheets[i].at.y), &existing);
                existing.insert(id.clone());
                self.sheets[i].id = id;
            }
            let mut pin_order: Vec<usize> = (0..self.sheets[i].pins.len()).collect();
            pin_order.sort_by(|&a, &b| (&self.sheets[i].pins[a].name, self.sheets[i].pins[a].at).cmp(&(&self.sheets[i].pins[b].name, self.sheets[i].pins[b].at)));
            for j in pin_order {
                if self.sheets[i].pins[j].id.is_empty() {
                    let id = next_item_id("shpin", &self.sheets[i].pins[j].id_seed(), &existing);
                    existing.insert(id.clone());
                    self.sheets[i].pins[j].id = id;
                }
            }
        }

        // Groups last: a group is named after its members, so every item has its id by now.
        self.extras.assign_missing_group_ids();
    }
}

// ---------- stage 2: placement ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementSection {
    pub outline: Vec<Point>,
    /// Sorted by `id`.
    pub footprints: Vec<FootprintInstance>,
    /// The floorplan this placement was built under, when one was used.
    /// Carried in the design so the gate can judge the placement against
    /// the plan it was given, and so a reader can see the blocks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<ModuleRegion>,
}

/// One floorplan block as recorded in a placement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleRegion {
    pub name: String,
    pub refs: Vec<String>,
    /// (x0, y0, x1, y1) nm.
    #[serde(deserialize_with = "crate::units::de")]
    pub rect: (Nm, Nm, Nm, Nm),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintInstance {
    /// Same stable ID as the schematic symbol ("U1").
    pub id: String,
    pub at: Point,
    pub rot: Millideg,
    pub side: Side,
    /// Which side of the courtyard the refdes label sits on. The placer
    /// chooses it (a label between two rule partners makes their
    /// proximity rule infeasible); every consumer reads it from here.
    #[serde(default, skip_serializing_if = "LabelSide::is_above")]
    pub label: LabelSide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelSide {
    #[default]
    Above,
    Below,
    Left,
    Right,
}

impl LabelSide {
    pub fn is_above(&self) -> bool {
        *self == LabelSide::Above
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Top,
    Bottom,
}

// ---------- stage 3: routing ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingSection {
    /// Sorted by (net, layer, first point).
    pub tracks: Vec<Track>,
    /// Sorted by (net, at).
    pub vias: Vec<Via>,
    #[serde(default)]
    pub zones: Vec<Zone>,
    /// `BOARD_DESIGN_SETTINGS::m_TrackWidthList` -- extra track widths the
    /// W/Shift+W cycling hotkeys offer, beyond the board's own default
    /// (`BoardRules::track_width`, which a consumer should always treat as
    /// the implicit first entry, same as KiCad's own "use netclass width"
    /// list head). Lives here (the editable `Design` IR), not on the
    /// immutable `ConstraintModel`, so the studio's Board Setup dialog can
    /// actually write it through a `Cmd`. Additive: absent in an older
    /// `design.json` reads as "no custom widths saved yet", same as a
    /// freshly created KiCad board.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde(deserialize_with = "crate::units::de")]
    pub track_width_presets: Vec<Nm>,
    /// `BOARD_DESIGN_SETTINGS::m_ViaSizeList` -- same idea as
    /// `track_width_presets`, for the via-size cycling hotkey.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub via_presets: Vec<ViaPreset>,
    /// `BOARD_DESIGN_SETTINGS::m_DiffPairDimensionsList` -- Board Setup >
    /// Pre-defined Sizes' Differential Pairs grid (width, gap, via gap;
    /// `.kicad_pro`'s `diff_pair_dimensions`). The index-0 "use net class"
    /// dummy row KiCad keeps in the list is not stored: [`Self::via_presets`]
    /// and [`Self::track_width_presets`] leave their dummies out the same
    /// way. Additive: absent in an older `design.json` reads as no pairs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diff_pair_presets: Vec<DiffPairPreset>,
    /// Task item 4: `TEARDROP_PARAMETERS` -- Board Setup > Teardrops.
    /// Lives here (not `BoardRules`) for the same reason `track_width_presets`
    /// does: the studio needs to *write* it through a `Cmd`, and `BoardRules`
    /// is the read-only intent-derived model. Additive: absent in an older
    /// `design.json` reads as KiCad's own real factory defaults (disabled).
    #[serde(default)]
    pub teardrop_settings: TeardropSettings,
}

/// `TEARDROP_PARAMETERS` + the subset of `TEARDROP_PARAMETERS_LIST` this
/// port models (`pcbnew/teardrop/teardrop_parameters.h`). KiCad keeps three
/// separate `TEARDROP_PARAMETERS` (round/rect/track targets) plus a
/// `TEARDROP_PARAMETERS_LIST`'s own per-target-kind enable flags; this port
/// collapses that into one settings block (round shapes only -- see
/// `eda_connectivity::teardrop`'s own doc for why) with one set of size
/// ratios shared by every target kind, since this model has no per-target-
/// kind size tuning need yet. `m_CurvedEdges`, `m_AllowUseTwoTracks` and
/// `m_TdOnPadsInZones` are not modeled at all (no curved/Bezier edges, no
/// multi-segment-track extension, no in-zone pad filter -- see that
/// module's doc for the full scope).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeardropSettings {
    /// `TEARDROP_PARAMETERS::m_Enabled` -- collapsed from upstream's three
    /// per-target-kind (round/rect/track) enables into one, since this
    /// port shares one `TEARDROP_PARAMETERS` block across every kind (see
    /// this struct's own doc).
    #[serde(default)]
    pub enabled: bool,
    /// `TEARDROP_PARAMETERS_LIST::m_TargetVias`.
    #[serde(default = "default_td_target")]
    pub target_vias: bool,
    /// `TEARDROP_PARAMETERS_LIST::m_TargetPTHPads`.
    #[serde(default = "default_td_target")]
    pub target_pth_pads: bool,
    /// `TEARDROP_PARAMETERS_LIST::m_TargetSMDPads`: SMD and edge connector
    /// pads of every shape but a custom one (`m_UseRoundShapesOnly` is off,
    /// KiCad's default; see `eda_connectivity::teardrop`'s doc).
    #[serde(default = "default_td_target")]
    pub target_smd_pads: bool,
    /// `TEARDROP_PARAMETERS::m_BestLengthRatio`.
    #[serde(default = "default_td_length_ratio")]
    pub best_length_ratio: f64,
    /// `TEARDROP_PARAMETERS::m_BestWidthRatio`.
    #[serde(default = "default_td_width_ratio")]
    pub best_width_ratio: f64,
    /// `m_TdMaxLen`, nm. <= 0 disables the constraint.
    #[serde(default = "default_td_max_len")]
    #[serde(alias = "max_len_um", deserialize_with = "crate::units::de")]
    pub max_len_nm: Nm,
    /// `m_TdMaxWidth`, nm. <= 0 disables the constraint.
    #[serde(default = "default_td_max_width")]
    #[serde(alias = "max_width_um", deserialize_with = "crate::units::de")]
    pub max_width_nm: Nm,
    /// `m_WidthtoSizeFilterRatio`: a track narrower than
    /// `anchor_diameter * this` gets a teardrop; 1.0 = always, 0.0 = never.
    #[serde(default = "default_td_width_to_size_ratio")]
    pub width_to_size_filter_ratio: f64,
    /// `m_CurvedEdges` (Board Setup's "Curved edges"): the teardrop's sides two Bezier curves (UI-LEFT-2 PP7). Additive: absent reads as KiCad's default, off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub curved_edges: bool,
    /// `m_AllowUseTwoTracks` ("Allow teardrops to span 2 track segments"): a track too short for the teardrop lends it the length of the track it joins
    /// (UI-LEFT-2 PP7). Additive: absent reads as KiCad's default, on (`TEARDROP_PARAMETERS()`).
    #[serde(default = "default_td_target", skip_serializing_if = "is_true")]
    pub allow_two_segments: bool,
    /// `!m_TdOnPadsInZones` ("Prefer zone connections"). Kept and written; the generator does not ask it (`areItemsInSameZone` needs the fills, see
    /// `eda_connectivity::teardrop`). Additive: absent reads as KiCad's default, on.
    #[serde(default = "default_td_target", skip_serializing_if = "is_true")]
    pub prefer_zone_connections: bool,
    /// `TARGET_TRACK`'s block (Board Setup's "Teardrops for tracks of different widths" and the Edit Teardrops dialog's "Track to track"): its `enabled` is that
    /// block's `m_Enabled` and `m_TargetTrack2Track` both (UI-LEFT-2 PP7). Additive: absent reads as `TEARDROP_PARAMETERS()`, off.
    #[serde(default, skip_serializing_if = "crate::teardrop_params::TeardropParams::is_default")]
    pub track_end: crate::teardrop_params::TeardropParams,
    /// `TARGET_RECT`'s block (Board Setup's "Default Properties for Rectangular Shapes"): what a pad that is not uniformly round gets
    /// (`DIALOG_GLOBAL_EDIT_TEARDROPS::processItem`: `IsUniformlyRound( aItem ) ? TARGET_ROUND : TARGET_RECT`; UI-LEFT-2 BB8). Its `enabled` is not its own: the
    /// round block's `enabled` (the studio's stand-in for Edit Teardrops' "Add teardrops") turns both on. `None` (a design from before the block was read): the
    /// round block's sizes, as this port served every pad then. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect_shape: Option<crate::teardrop_params::TeardropParams>,
    /// `TEARDROP_PARAMETERS_LIST::m_UseRoundShapesOnly` (Edit Teardrops' "Round pads only", the project's `td_onroundshapesonly`): a pad that is not uniformly
    /// round gets no teardrop from the board's blocks (`DIALOG_GLOBAL_EDIT_TEARDROPS::visitItem`: `if( !IsUniformlyRound( aItem ) ) return`), so the rectangular
    /// block is off. It is how KiCad turns that block off: Board Setup has no enable of a block's own (UI-LEFT-3 B3-4). Additive: absent reads as KiCad's default,
    /// off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub round_shapes_only: bool,
}

impl TeardropSettings {
    /// The `TARGET_RECT` block in force ([`Self::rect_shape`], else the round block's), with the round block's enable.
    pub fn rect_params(&self) -> crate::teardrop_params::TeardropParams {
        let mut p = self.rect_shape.unwrap_or_else(|| crate::teardrop_params::TeardropParams::of_settings(self));
        p.enabled = self.enabled;
        p
    }
}

fn is_true(v: &bool) -> bool {
    *v
}
fn default_td_target() -> bool {
    true // TEARDROP_PARAMETERS_LIST() ctor: every target kind on by default
}
fn default_td_length_ratio() -> f64 {
    0.5
}
fn default_td_width_ratio() -> f64 {
    1.0
}
fn default_td_max_len() -> Nm {
    Nm::new(1_000_000) // TEARDROP_PARAMETERS() ctor: pcbIUScale.mmToIU(1.0)
}
fn default_td_max_width() -> Nm {
    Nm::new(2_000_000) // ctor: pcbIUScale.mmToIU(2.0)
}
fn default_td_width_to_size_ratio() -> f64 {
    0.9
}

impl Default for TeardropSettings {
    /// `TEARDROP_PARAMETERS()`/`TEARDROP_PARAMETERS_LIST()`'s own ctor
    /// defaults: every target kind enabled, but globally disabled until
    /// the user turns Teardrops on (`m_Enabled` starts `false` upstream
    /// too).
    fn default() -> Self {
        TeardropSettings {
            enabled: false,
            target_vias: default_td_target(),
            target_pth_pads: default_td_target(),
            target_smd_pads: default_td_target(),
            best_length_ratio: default_td_length_ratio(),
            best_width_ratio: default_td_width_ratio(),
            max_len_nm: default_td_max_len(),
            max_width_nm: default_td_max_width(),
            width_to_size_filter_ratio: default_td_width_to_size_ratio(),
            curved_edges: false,
            allow_two_segments: true,
            prefer_zone_connections: true,
            track_end: crate::teardrop_params::TeardropParams::default(),
            rect_shape: None,
            round_shapes_only: false,
        }
    }
}

/// One entry of `RoutingSection::via_presets`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViaPreset {
    #[serde(deserialize_with = "crate::units::de")]
    pub diameter: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub drill: Nm,
}

/// One entry of `RoutingSection::diff_pair_presets` (`BOARD_DESIGN_SETTINGS::DIFF_PAIR_DIMENSION`, `pcbnew/board_design_settings.h`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiffPairPreset {
    #[serde(deserialize_with = "crate::units::de")]
    pub width: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub gap: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub via_gap: Nm,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track {
    /// Stable id (`trk_xxxxxxxxxxxx`). Deterministic from `net`, `layer`
    /// and `pts` -- not `width`, so `SetTrackWidth` can change the width
    /// without the id moving out from under a caller holding it. Empty in
    /// a `design.json` written before ids existed; back-filled the same
    /// deterministic way by [`Design::assign_missing_ids`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub net: String,
    /// Pad endpoints as "REF.PIN", when the track terminates on pads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<String>,
    /// Stackup layer name ("F.Cu").
    pub layer: String,
    #[serde(deserialize_with = "crate::units::de")]
    pub width: Nm,
    pub pts: Vec<Point>,
    /// Set when this track is a KiCad arc (`PCB_ARC`, `(arc (start)(mid)
    /// (end))`): its `mid` point, stored as an offset from `pts[0]` so a
    /// plain translation (move, array) keeps it valid. `pts` always holds
    /// the arc's tessellation ([`tessellate_arc`]), so every consumer that
    /// only knows polylines keeps working; consumers that need the true
    /// primitive (DRC, the `.kicad_pcb` exporter) go through
    /// [`Track::arc`], which only reports the arc while `pts` still *is*
    /// its tessellation -- any edit that reshapes the track silently turns
    /// it back into a plain polyline instead of leaving a stale arc behind.
    /// Additive: absent everywhere a track was never an arc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arc_mid_offset: Option<Point>,
}

/// Segment count [`tessellate_arc`] uses for a track arc's `pts`.
pub const TRACK_ARC_SEGMENTS: usize = 32;

/// Approximate an arc given as three points on its circumference (start,
/// mid, end -- KiCad's `PCB_ARC`/`SHAPE_ARC` convention: the circle
/// through all three, swept from start *through mid* to end, exactly
/// `SHAPE_ARC::GetCentralAngle`'s choice) as a polyline of `segments`
/// chords. Endpoints are kept bit-exact. Collinear points (no circle)
/// give the straight chord.
pub fn tessellate_arc(start: Point, mid: Point, end: Point, segments: usize) -> Vec<Point> {
    let (sx, sy) = (start.x.as_f64(), start.y.as_f64());
    let (mx, my) = (mid.x.as_f64(), mid.y.as_f64());
    let (ex, ey) = (end.x.as_f64(), end.y.as_f64());

    // Circumcenter of the three points (`CalcArcCenter`).
    let d = 2.0 * (sx * (my - ey) + mx * (ey - sy) + ex * (sy - my));
    if d.abs() < 1e-6 {
        return vec![start, end];
    }
    let ux = ((sx * sx + sy * sy) * (my - ey) + (mx * mx + my * my) * (ey - sy) + (ex * ex + ey * ey) * (sy - my)) / d;
    let uy = ((sx * sx + sy * sy) * (ex - mx) + (mx * mx + my * my) * (sx - ex) + (ex * ex + ey * ey) * (mx - sx)) / d;
    let r = ((sx - ux).powi(2) + (sy - uy).powi(2)).sqrt();

    let ang = |x: f64, y: f64| (y - uy).atan2(x - ux);
    let two_pi = std::f64::consts::TAU;
    let norm = |a: f64| a.rem_euclid(two_pi);
    let (a0, a1, a2) = (ang(sx, sy), ang(mx, my), ang(ex, ey));
    let mut sweep = norm(a2 - a0);
    if norm(a1 - a0) > sweep {
        // The short way around does not pass through mid: sweep the other way.
        sweep -= two_pi;
    }

    let n = segments.max(1);
    let mut pts = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let a = a0 + sweep * (i as f64 / n as f64);
        pts.push(Point { x: Nm::kiround(ux + r * a.cos()), y: Nm::kiround(uy + r * a.sin()) });
    }
    pts[0] = start;
    *pts.last_mut().expect("n + 1 >= 1") = end;
    pts
}

impl Track {
    /// A KiCad-arc track, from its start, mid and end points.
    pub fn new_arc(net: String, layer: String, width: Nm, start: Point, mid: Point, end: Point) -> Track {
        Track {
            id: String::new(),
            net,
            pins: vec![],
            layer,
            width,
            pts: tessellate_arc(start, mid, end, TRACK_ARC_SEGMENTS),
            arc_mid_offset: Some(Point { x: mid.x - start.x, y: mid.y - start.y }),
        }
    }

    /// `(start, mid, end)` when this track is still exactly the arc
    /// `arc_mid_offset` describes (see that field's doc), else `None`.
    pub fn arc(&self) -> Option<(Point, Point, Point)> {
        let off = self.arc_mid_offset?;
        let (start, end) = (*self.pts.first()?, *self.pts.last()?);
        let mid = Point { x: start.x + off.x, y: start.y + off.y };
        let expect = tessellate_arc(start, mid, end, TRACK_ARC_SEGMENTS);
        // 1 nm slack: a translated arc re-tessellates through float
        // round-off that can land a sample one unit over.
        let same = expect.len() == self.pts.len() && expect.iter().zip(&self.pts).all(|(a, b)| (a.x - b.x).abs() <= Nm::new(1) && (a.y - b.y).abs() <= Nm::new(1));
        same.then_some((start, mid, end))
    }

    fn id_seed(&self) -> String {
        let pts: Vec<String> = self.pts.iter().map(|p| format!("{},{}", p.x, p.y)).collect();
        format!("{}|{}|{}", self.net, self.layer, pts.join(";"))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Via {
    /// Stable id (`via_xxxxxxxxxxxx`). Deterministic from every field
    /// *at creation time* (including `at`), so two vias the router or a
    /// person adds in the same spot with the same net never collide.
    /// `MoveVia` afterward changes `at` without touching `id` -- ids are
    /// assigned once, never recomputed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub net: String,
    pub at: Point,
    #[serde(deserialize_with = "crate::units::de")]
    pub drill: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub diameter: Nm,
    pub from_layer: String,
    pub to_layer: String,
}

impl Via {
    fn id_seed(&self) -> String {
        format!("{}|{},{}|{}|{}|{}|{}", self.net, self.at.x, self.at.y, self.drill, self.diameter, self.from_layer, self.to_layer)
    }
}

/// `ZONE_CONNECTION` (`pcbnew/zones.h`), minus `INHERITED`: that value only
/// matters with per-netclass connection overrides, which this model doesn't
/// have -- a zone's own `pad_connection` is the only source consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PadConnection {
    None,
    /// `ZONE_SETTINGS::ZONE_SETTINGS()`: `m_padConnection = ZONE_CONNECTION::THERMAL`.
    #[default]
    Thermal,
    Full,
    ThtThermal,
}

/// `ISLAND_REMOVAL_MODE` (`pcbnew/zone_settings.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum IslandRemovalMode {
    /// `m_removeIslands = ISLAND_REMOVAL_MODE::ALWAYS`.
    #[default]
    Always,
    Never,
    Area,
}

/// `ZONE_FILL_MODE` (`pcbnew/zone_settings.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FillMode {
    #[default]
    Polygons,
    HatchPattern,
}

// `ZONE_SETTINGS::ZONE_SETTINGS()`'s hardcoded defaults (`pcbnew/zone_settings.cpp`),
// converted from KiCad's mm literals to this model's Nm.
fn default_zone_clearance() -> Nm {
    Nm::new(500_000) // ZONE_CLEARANCE_MM = 0.5
}
fn default_zone_min_thickness() -> Nm {
    Nm::new(250_000) // ZONE_THICKNESS_MM = 0.25
}
fn default_thermal_gap() -> Nm {
    Nm::new(500_000) // ZONE_THERMAL_RELIEF_GAP_MM = 0.5
}
fn default_thermal_spoke_width() -> Nm {
    Nm::new(500_000) // ZONE_THERMAL_RELIEF_COPPER_WIDTH_MM = 0.5
}
fn default_min_island_area() -> i64 {
    10_000_000_000_000 // 10 * IU_PER_MM^2, i.e. 10 mm^2, in nm^2
}
fn default_hatch_thickness() -> Nm {
    Nm::new(1_000_000) // max(min_thickness(0.25 mm)*4, 1 mm)
}
fn default_hatch_gap() -> Nm {
    Nm::new(1_500_000) // max(min_thickness(0.25 mm)*6, 1.5 mm)
}
fn default_hatch_smoothing_value() -> f64 {
    0.1
}
fn default_hatch_hole_min_area() -> f64 {
    0.15
}
fn default_hatch_border_algorithm() -> i32 {
    1
}

/// `ZONE_BORDER_DISPLAY_STYLE` as the file stores it: `(hatch none|edge|full <pitch>)`
/// (`pcb_io_kicad_sexpr.cpp` `format( const ZONE* )`). How the zone's outline is
/// drawn on screen; it never changes the copper. `Edge` is KiCad's own default for a
/// new zone (and what every zone this exporter wrote before this field existed said).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ZoneBorderStyle {
    None,
    #[default]
    Edge,
    Full,
}

impl ZoneBorderStyle {
    pub fn is_default(&self) -> bool {
        *self == ZoneBorderStyle::Edge
    }
}

/// `ZONE::GetDefaultHatchPitch()` (`ZONE_BORDER_HATCH_DIST_MM`, 0.5 mm): the pitch of a new zone's border hatch, the second number of `(hatch edge 0.5)`.
pub const DEFAULT_ZONE_BORDER_HATCH_PITCH: Nm = Nm::new(500_000);
/// `ZONE_BORDER_HATCH_MINDIST_MM` (0.1 mm): the smallest border hatch pitch (`ZONE::SetBorderDisplayStyle` clamps to it, the zone dialogs refuse less).
pub const ZONE_BORDER_HATCH_MIN_PITCH: Nm = Nm::new(100_000);
/// `ZONE_BORDER_HATCH_MAXDIST_MM` (2 mm): the largest border hatch pitch.
pub const ZONE_BORDER_HATCH_MAX_PITCH: Nm = Nm::new(2_000_000);

fn default_zone_border_hatch_pitch() -> Nm {
    DEFAULT_ZONE_BORDER_HATCH_PITCH
}

fn is_default_zone_border_hatch_pitch(v: &Nm) -> bool {
    *v == DEFAULT_ZONE_BORDER_HATCH_PITCH
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// `ZONE_SETTINGS::SMOOTHING_*` (`(fill (smoothing chamfer|fillet) (radius r))`): how the
/// zone outline's corners are rounded or cut before the fill is made. The studio's own
/// filler does not smooth yet (`docs/parity/GAPS.md` item 13); the setting is carried so
/// kicad-cli, which does, gets the zone as the user drew it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ZoneSmoothing {
    #[default]
    None,
    Chamfer,
    Fillet,
}

impl ZoneSmoothing {
    pub fn is_none(&self) -> bool {
        *self == ZoneSmoothing::None
    }
}

/// A generator nothing here reads: see `DrawingsSection::raw_generators`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawGenerator {
    /// The `(generated ..)` item as the file wrote it, on one line, without its `(members ..)`.
    pub text: String,
    /// The ids of its members, in the file's order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub member_ids: Vec<String>,
}

/// A zone outline drawn with arcs: see `DrawingsSection::zone_arcs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneArcs {
    /// The zone's id (`Zone::id`).
    pub id: String,
    /// Each ring's `(pts ..)` as the file wrote it, on one line: the outline, then the holes.
    pub rings: Vec<String>,
    /// [`ZoneArcs::shape_of`] of the zone as read: the rings stand while the zone still has this outline and these holes.
    pub shape: u64,
}

impl ZoneArcs {
    /// A hash of the zone's outline and holes (FNV-1a over the points), to tell whether they are the ones the rings were read with.
    pub fn shape_of(zone: &Zone) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut eat = |v: i64| {
            for b in v.to_le_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        for ring in std::iter::once(&zone.outline).chain(zone.holes.iter()) {
            eat(ring.len() as i64);
            for p in ring {
                eat(p.x.get());
                eat(p.y.get());
            }
        }
        h
    }
}

/// One copper thieving zone: see `DrawingsSection::zone_thieving`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneThieving {
    /// The zone's id (`Zone::id`).
    pub id: String,
    /// The `(thieving ..)` list as the file wrote it, on one line.
    pub settings: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Zone {
    /// Stable id (`zone_xxxxxxxxxxxx`). Deterministic from `net`, `layer`
    /// and `outline`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub net: String,
    pub layer: String,
    pub outline: Vec<Point>,
    /// The holes of the outline: KiCad's zone outline is one polygon with holes (`ZONE::m_Poly`, `Outline()->Polygon( 0 )`), read from the file's second and later
    /// `(polygon ...)`s (`PCB_IO_KICAD_SEXPR_PARSER::parseZONE`, `case T_polygon`, then `ZONE::AddPolygon`: `if( m_Poly->OutlineCount() == 0 ) m_Poly->AddOutline(
    /// aPolygon ); else m_Poly->AddHole( aPolygon );`) and written back after the outline (`PCB_IO_KICAD_SEXPR::format( const ZONE* )`: `for( const SHAPE_LINE_CHAIN&
    /// chain : poly )`). Nothing of the zone is inside a hole: no copper is poured there and a rule area keeps nothing out of it. Empty for a zone without holes
    /// (every zone drawn here, and every `design.json` written before holes were kept).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<Vec<Point>>,
    /// The uuid the zone had in the KiCad file it was imported from (`ZONE::m_Uuid`), empty for a zone drawn here. KiCad breaks the tie between zones of equal priority by
    /// comparing uuids (`ZONE::HigherPriority`), so the derived board is written with it: kicad-cli's fill of the board then has the zones yielding to each other as it
    /// did in the file the board came from.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub uuid: String,
    /// `ZONE::GetLayerSet()` of a zone on more than one layer (`(layers "F.Cu" "B.Cu")`): the whole set in the UI order (`LSET::UIOrder`: the copper
    /// stack from the front, then the technical layers), `layer` being its first (`ZONE::GetFirstLayer`). Empty for a zone on one layer, which `layer` names
    /// alone: a design written before zones had layer sets reads as it was. A zone whose set has no copper layer is a non-copper zone
    /// (`fillNonCopperZone`: silkscreen, mask, paste and user layers; no net). The fill is one per layer, derived. Read the set with
    /// [`Zone::layer_set`], change it with [`Zone::set_layer_set`] so `layer` stays its first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<String>,

    // ---- fill settings (ZONE_SETTINGS), added additively with KiCad's own
    // defaults so existing design.json files without these fields keep
    // behaving exactly as before. Fills are always *derived* from these
    // (plus the outline/net/layer above) -- never stored as a second master.
    /// `m_ZoneClearance`.
    #[serde(default = "default_zone_clearance")]
    #[serde(deserialize_with = "crate::units::de")]
    pub clearance: Nm,
    /// `m_ZoneMinThickness`.
    #[serde(default = "default_zone_min_thickness")]
    #[serde(deserialize_with = "crate::units::de")]
    pub min_thickness: Nm,
    /// `m_ThermalReliefGap`.
    #[serde(default = "default_thermal_gap")]
    #[serde(deserialize_with = "crate::units::de")]
    pub thermal_gap: Nm,
    /// `m_ThermalReliefSpokeWidth`.
    #[serde(default = "default_thermal_spoke_width")]
    #[serde(deserialize_with = "crate::units::de")]
    pub thermal_spoke_width: Nm,
    /// `ZONE_SETTINGS::GetPadConnection()`.
    #[serde(default)]
    pub pad_connection: PadConnection,
    /// `m_ZonePriority`.
    #[serde(default)]
    pub priority: u32,
    /// `ZONE_SETTINGS::GetIslandRemovalMode()`.
    #[serde(default)]
    pub island_removal_mode: IslandRemovalMode,
    /// `ZONE_SETTINGS::GetMinIslandArea()`, in nm^2 (an area: a micrometre document's is read x1e6).
    #[serde(default = "default_min_island_area", deserialize_with = "crate::units::de_area")]
    pub min_island_area: i64,
    /// `m_FillMode`.
    #[serde(default)]
    pub fill_mode: FillMode,
    /// `m_HatchThickness` (only meaningful when `fill_mode == HatchPattern`).
    #[serde(default = "default_hatch_thickness")]
    #[serde(deserialize_with = "crate::units::de")]
    pub hatch_thickness: Nm,
    /// `m_HatchGap`.
    #[serde(default = "default_hatch_gap")]
    #[serde(deserialize_with = "crate::units::de")]
    pub hatch_gap: Nm,
    /// `m_HatchOrientation`, in millidegrees.
    #[serde(default)]
    pub hatch_orientation_mdeg: Millideg,
    /// `m_HatchSmoothingLevel`.
    #[serde(default)]
    pub hatch_smoothing_level: i32,
    /// `m_HatchSmoothingValue`.
    #[serde(default = "default_hatch_smoothing_value")]
    pub hatch_smoothing_value: f64,
    /// `m_HatchHoleMinArea`.
    #[serde(default = "default_hatch_hole_min_area")]
    pub hatch_hole_min_area: f64,
    /// `m_HatchBorderAlgorithm`.
    #[serde(default = "default_hatch_border_algorithm")]
    pub hatch_border_algorithm: i32,

    // ---- rule area / keepout (`ZONE::GetIsRuleArea`, task item 3). A
    // zone's `net`/outline/layer are shared with a copper-pour zone (same
    // dialog, same "draw a filled zone" tool -- see `tools/drawing_tool.cpp`
    // and `dialog_copper_zones.cpp`'s own single dialog that swaps panels on
    // `IsRuleArea()`); only these six fields distinguish a rule area, and
    // every `ZONE_SETTINGS` fill field above is simply unused for one
    // (matching source, which still stores them unread rather than making
    // them a separate type). Additive: absent in an older `design.json`
    // reads as "an ordinary copper-pour zone", exactly as before this field
    // existed.
    /// `ZONE::GetIsRuleArea()`.
    #[serde(default)]
    pub is_rule_area: bool,
    /// `GetDoNotAllowTracks()`.
    #[serde(default)]
    pub keepout_tracks: bool,
    /// `GetDoNotAllowVias()`.
    #[serde(default)]
    pub keepout_vias: bool,
    /// `GetDoNotAllowPads()`.
    #[serde(default)]
    pub keepout_pads: bool,
    /// `GetDoNotAllowZoneFills()` -- disallow copper pours (zone fills)
    /// under this area, not "fill this zone with copper" (that is
    /// `fill_mode`/`FillMode`, meaningless for a rule area anyway).
    #[serde(default)]
    pub keepout_copper_pour: bool,
    /// `GetDoNotAllowFootprints()`.
    #[serde(default)]
    pub keepout_footprints: bool,

    /// Task item 4: true for a teardrop this app generated
    /// (`eda_connectivity::teardrop::generate_teardrops`), false for an
    /// ordinary user-drawn zone. KiCad stores a teardrop as a real `ZONE`
    /// too (`TEARDROP_MANAGER::createTeardrop`) -- this is the one bit this
    /// port needs beyond that to find and replace its own generated set on
    /// demand (`Cmd::AddAllTeardrops`/`RemoveAllTeardrops`) without
    /// disturbing a zone the user drew by hand. A teardrop's `outline` is
    /// its own final shape already (an exact-tangent pentagon against its
    /// round anchor) -- it is rendered and exported as solid copper
    /// directly, never run through the knockout/thermal-relief fill
    /// pipeline the way a drawn zone's settings fields describe.
    #[serde(default)]
    pub teardrop: bool,
    /// A teardrop at the end of a track on a wider one (`TEARDROP_TYPE::TD_TRACKEND`, the file's `(attr (teardrop (type track_end)))`), not on a via or pad
    /// (`TD_VIAPAD`, `padvia`). UI-LEFT-2 PP7. Additive.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub teardrop_track_end: bool,

    /// The footprint this zone belongs to (`ZONE::GetParentFootprint()`),
    /// for a zone imported from inside a `(footprint ...)`; `None` for a
    /// board-level zone. A footprint's own rule area never tests the
    /// footprint itself (`intersectsArea`'s `aArea->GetParent() == item`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_footprint: Option<String>,

    /// `ZONE::GetZoneName()`: the label the Zone Manager shows (`(name "..")`).
    /// Empty = unnamed, KiCad's own default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// `ZONE::GetHatchStyle()`: `(hatch none|edge|full ..)`. Display only.
    #[serde(default, skip_serializing_if = "ZoneBorderStyle::is_default")]
    pub border_style: ZoneBorderStyle,
    /// `ZONE::GetBorderHatchPitch()`: the second number of `(hatch edge 0.5)`, the distance between the lines of the border hatch (`ZONE::HatchBorder`; twice
    /// it between the full diagonals of `DIAGONAL_FULL`). Display only. Within [`ZONE_BORDER_HATCH_MIN_PITCH`]..=[`ZONE_BORDER_HATCH_MAX_PITCH`]
    /// (`ZONE::SetBorderDisplayStyle` clamps a file's; the zone dialogs refuse a pitch outside). Additive: absent reads as KiCad's default, 0.5 mm.
    #[serde(default = "default_zone_border_hatch_pitch", skip_serializing_if = "is_default_zone_border_hatch_pitch")]
    #[serde(deserialize_with = "crate::units::de")]
    pub border_hatch_pitch: Nm,
    /// `ZONE::LayerProperties()`: the zone's own hatch offset per copper layer (`ZONE_LAYER_PROPERTIES::hatching_offset`, the Hatched Fill tab's "Hatch offset
    /// overrides" of Zone Properties), over the board's (Board Setup > Zone Hatch Offsets). Read from and written as `(property (layer "F.Cu") (hatch_position
    /// (xy x y)))` (`parseZoneLayerProperty`, `format( const ZONE_LAYER_PROPERTIES& )`): an offset of 0, 0 is an override too. Only the layers the zone is on
    /// count (`ZONE::SetLayerSet` erases the others, `ZONE::Flip` moves them to the other side). Empty for a zone with none; a design imported before this was
    /// kept holds the file's text in [`DrawingsSection::zone_layer_props`] instead, which the writer falls back to.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub hatch_offsets: std::collections::BTreeMap<String, crate::setup_pages::HatchOffset>,
    /// How many edits since the zone was made emptied its fill, as KiCad's `ZONE::UnFill()` does (the point editor's reshape) and `ZONE::SetLayerSet` to another
    /// set does (`unFillLocked()`, then `m_FilledPolysList.clear()`): an outline that is not a rigid motion of the one before, a layer set changed other than by
    /// a flip. A fill (derived data beside `design.json`, `eda_kicad::zone_fills`) is the zone's only while this is the count it was made at, so an edit that
    /// brings the zone back to the shape it was filled with does not bring the fill back (round 7 R7-Z1), and an undo, whose snapshot holds the count from
    /// before, does (KiCad's undo copy holds the fill). Bumped by `eda_ops` after every command; never sent to the studio.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub fill_epoch: u32,
    /// How many flips since the zone was made put it on the other side's layers: `ZONE::Flip` calls `SetLayerSet( flipped )`, which clears `m_isFilled`, then
    /// puts the mirrored copper back with `SetFilledPolysList`. A fill made at another count is kept, moved, but the zone is not filled (`(fill yes)` is not
    /// written), even after a second flip brings it back (R7-Z1). Bumped by `eda_ops`; never sent to the studio.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub flip_epoch: u32,
    /// Whether the zone has been flipped an odd number of times since it was made (`ZONE::Flip`), so that a zone on both sides -- whose layer set a flip leaves as
    /// it was -- has its fills on the other side's layers (`SetFilledPolysList( GetBoard()->FlipLayer( oldLayer ), shape )`) and stays filled (`SetLayerSet` of
    /// the same set unfills nothing), where a mirror leaves each fill on its layer (UI-LEFT-2 PP10). Toggled by `eda_ops`' flip; never sent to the studio. Additive.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flip_parity: bool,
    /// `ZONE::GetCornerSmoothingType()`.
    #[serde(default, skip_serializing_if = "ZoneSmoothing::is_none")]
    pub smoothing: ZoneSmoothing,
    /// `ZONE::GetCornerRadius()`, nm; only meaningful with `smoothing`.
    #[serde(default, skip_serializing_if = "is_zero_nm")]
    #[serde(deserialize_with = "crate::units::de")]
    pub corner_radius: Nm,
    /// The placement settings of a rule area (`ZONE::GetPlacementAreaEnabled`, `GetPlacementAreaSourceType`, `GetPlacementAreaSource`): the sheet, component class or group whose
    /// footprints the area stands for, which Repeat Layout reads (`pcbnew/tools/multichannel_tool.cpp`). Written as `(placement (enabled yes) (sheetname ".."))`. See
    /// [`crate::multichannel`]. Additive: absent in an older `design.json` reads as "no placement".
    #[serde(default, skip_serializing_if = "crate::multichannel::PlacementArea::is_default")]
    pub placement: crate::multichannel::PlacementArea,
}

impl Zone {
    pub(crate) fn id_seed(&self) -> String {
        let pts: Vec<String> = self.outline.iter().map(|p| format!("{},{}", p.x, p.y)).collect();
        format!("{}|{}|{}", self.net, self.layer, pts.join(";"))
    }

    /// `ZONE::GetLayerSet()`: the layers the zone is on, in the UI order, `layer` first. A zone on one layer is `[layer]`.
    pub fn layer_set(&self) -> Vec<&str> {
        if self.layers.len() > 1 {
            self.layers.iter().map(String::as_str).collect()
        } else {
            vec![self.layer.as_str()]
        }
    }

    /// `ZONE::IsOnLayer` (`GetLayerSet().test( aLayer )`).
    pub fn is_on_layer(&self, layer: &str) -> bool {
        if self.layers.len() > 1 {
            self.layers.iter().any(|l| l == layer)
        } else {
            self.layer == layer
        }
    }

    /// `ZONE::IsOnCopperLayer`: some layer of the set is copper. A zone with none is a non-copper zone.
    pub fn is_on_copper_layer(&self) -> bool {
        self.layer_set().into_iter().any(crate::layers::is_copper_layer_name)
    }

    /// The copper layers of the set, in the UI order.
    pub fn copper_layers(&self) -> Vec<&str> {
        self.layer_set().into_iter().filter(|l| crate::layers::is_copper_layer_name(l)).collect()
    }

    /// `ZONE::SetLayerSet`: the zone is on exactly these layers (nothing changes for an empty list). They are kept once each in the UI order and
    /// `layer` is the first of them (`GetFirstLayer`); a set of one layer is the plain `layer`. Another set than the zone's drops the hatch offsets of the
    /// layers it leaves out (`std::erase_if( m_layerProperties, .. !aLayerSet.Contains( item.first ) )`).
    pub fn set_layer_set<S: AsRef<str>>(&mut self, layers: &[S]) {
        let mut set: Vec<String> = layers.iter().map(|l| l.as_ref().to_string()).collect();
        set.sort_by_key(|l| (crate::layers::ui_order_rank(l), l.clone()));
        set.dedup();
        let Some(first) = set.first() else { return };
        if self.layer_set().into_iter().ne(set.iter().map(String::as_str)) {
            self.hatch_offsets.retain(|l, _| set.contains(l));
        }
        self.layer = first.clone();
        self.layers = if set.len() > 1 { set } else { Vec::new() };
    }

    /// `ZONE::Flip`'s layer half: every layer of the set goes to the one `map` names, and so does each layer's hatch offset (`layerPropertiesCopy`, then
    /// `m_layerProperties[ FlipLayer( oldLayer ) ] = properties` after `SetLayerSet( flipped )`; a set the flip leaves as it was keeps its old entries too).
    pub fn map_layers(&mut self, map: impl Fn(&str) -> String) {
        let set: Vec<String> = self.layer_set().into_iter().map(|l| map(l)).collect();
        let offsets = self.hatch_offsets.clone();
        self.set_layer_set(&set);
        for (layer, offset) in offsets {
            self.hatch_offsets.insert(map(&layer), offset);
        }
    }
}

impl Default for Zone {
    /// KiCad's own `ZONE_SETTINGS` defaults for every setting field (see
    /// each field's `default_*` function above); `id`/`net`/`layer`/`outline`
    /// are empty, matching a zone that's about to be filled in.
    fn default() -> Self {
        Zone {
            id: String::new(),
            net: String::new(),
            layer: String::new(),
            outline: Vec::new(),
            holes: Vec::new(),
            uuid: String::new(),
            layers: Vec::new(),
            clearance: default_zone_clearance(),
            min_thickness: default_zone_min_thickness(),
            thermal_gap: default_thermal_gap(),
            thermal_spoke_width: default_thermal_spoke_width(),
            pad_connection: PadConnection::default(),
            priority: 0,
            island_removal_mode: IslandRemovalMode::default(),
            min_island_area: default_min_island_area(),
            fill_mode: FillMode::default(),
            hatch_thickness: default_hatch_thickness(),
            hatch_gap: default_hatch_gap(),
            hatch_orientation_mdeg: 0,
            hatch_smoothing_level: 0,
            hatch_smoothing_value: default_hatch_smoothing_value(),
            hatch_hole_min_area: default_hatch_hole_min_area(),
            hatch_border_algorithm: default_hatch_border_algorithm(),
            is_rule_area: false,
            keepout_tracks: false,
            keepout_vias: false,
            keepout_pads: false,
            keepout_copper_pour: false,
            keepout_footprints: false,
            teardrop: false,
            teardrop_track_end: false,
            parent_footprint: None,
            name: String::new(),
            border_style: ZoneBorderStyle::default(),
            border_hatch_pitch: DEFAULT_ZONE_BORDER_HATCH_PITCH,
            hatch_offsets: std::collections::BTreeMap::new(),
            fill_epoch: 0,
            flip_epoch: 0,
            flip_parity: false,
            smoothing: ZoneSmoothing::default(),
            corner_radius: Nm::ZERO,
            placement: Default::default(),
        }
    }
}

impl RoutingSection {
    /// Assign a deterministic id to every track/via/zone whose `id` is
    /// still empty (see the field docs on [`Track`]/[`Via`]/[`Zone`]).
    /// Processes each kind in its own canonical sort order so that, given
    /// the same routing, several items needing a fresh id in one call
    /// always get them in the same order -- which only matters when two
    /// items hash the same (an exact duplicate) and have to be told apart
    /// by a `_2`, `_3`, ... suffix.
    pub fn assign_missing_ids(&mut self) {
        let mut existing: std::collections::BTreeSet<String> =
            self.tracks.iter().map(|t| &t.id).chain(self.vias.iter().map(|v| &v.id)).chain(self.zones.iter().map(|z| &z.id)).filter(|s| !s.is_empty()).cloned().collect();

        let mut order: Vec<usize> = (0..self.tracks.len()).collect();
        order.sort_by(|&a, &b| {
            let (ta, tb) = (&self.tracks[a], &self.tracks[b]);
            (&ta.net, &ta.layer, ta.pts.first()).cmp(&(&tb.net, &tb.layer, tb.pts.first()))
        });
        for i in order {
            if self.tracks[i].id.is_empty() {
                let id = next_item_id("trk", &self.tracks[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.tracks[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.vias.len()).collect();
        order.sort_by(|&a, &b| (&self.vias[a].net, self.vias[a].at).cmp(&(&self.vias[b].net, self.vias[b].at)));
        for i in order {
            if self.vias[i].id.is_empty() {
                let id = next_item_id("via", &self.vias[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.vias[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.zones.len()).collect();
        order.sort_by(|&a, &b| (&self.zones[a].net, &self.zones[a].layer).cmp(&(&self.zones[b].net, &self.zones[b].layer)));
        for i in order {
            if self.zones[i].id.is_empty() {
                let id = next_item_id("zone", &self.zones[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.zones[i].id = id;
            }
        }
    }
}

// ---------- free-standing board graphics & text ----------

/// A KiCad-style graphic primitive drawn directly on the board (its
/// `PCB_SHAPE`): silkscreen art, fab-layer outlines, courtyard-adjacent
/// decoration -- anything that is not copper and not a footprint. Modelled
/// as one enum (tagged `kind`, like [`crate::PlacementRule`]) rather than a
/// struct wrapping a geometry enum, so every field a caller needs is at the
/// top level of the JSON object with no nested "geometry" key to unwrap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Shape {
    Segment {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        /// KiCad layer name ("F.SilkS", "Edge.Cuts", "F.Cu", ...).
        layer: String,
        #[serde(deserialize_with = "crate::units::de")]
        stroke_width: Nm,
        /// Meaningless for a segment (KiCad never fills a line); carried
        /// for schema uniformity across every `Shape` variant and ignored
        /// by the exporter for this one, same as `Arc`.
        #[serde(default)]
        filled: bool,
        start: Point,
        end: Point,
    },
    Arc {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        layer: String,
        #[serde(deserialize_with = "crate::units::de")]
        stroke_width: Nm,
        #[serde(default)]
        filled: bool,
        start: Point,
        mid: Point,
        end: Point,
    },
    Rect {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        layer: String,
        #[serde(deserialize_with = "crate::units::de")]
        stroke_width: Nm,
        #[serde(default)]
        filled: bool,
        start: Point,
        end: Point,
    },
    Circle {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        layer: String,
        #[serde(deserialize_with = "crate::units::de")]
        stroke_width: Nm,
        #[serde(default)]
        filled: bool,
        /// A point on the circumference, KiCad's own way of storing the
        /// radius (`(circle (center ..) (end ..))`) -- so the file's
        /// radius survives byte-for-byte instead of round-tripping through
        /// a computed float.
        center: Point,
        end: Point,
    },
    Polygon {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        layer: String,
        #[serde(deserialize_with = "crate::units::de")]
        stroke_width: Nm,
        #[serde(default)]
        filled: bool,
        pts: Vec<Point>,
    },
    /// `PCB_SHAPE` of type `BEZIER` (`gr_curve`): a cubic Bezier curve from
    /// `start` to `end` with control points `c1` (near the start) and `c2`
    /// (near the end), exactly KiCad's `(gr_curve (pts (xy start) (xy c1)
    /// (xy c2) (xy end)))` order. Everything downstream that needs a polyline
    /// (DRC, plot, board edge, export to a plain-geometry consumer) uses
    /// [`Shape::bezier_points`] -- `BEZIER_POLY::GetPoly` at the board's
    /// `m_MaxError`, the same flattening KiCad itself does
    /// (`RebuildBezierToSegmentsPointsList`). Added after the other five
    /// kinds existed, so nothing already on disk carries it.
    Bezier {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        layer: String,
        #[serde(deserialize_with = "crate::units::de")]
        stroke_width: Nm,
        /// Meaningless for an open curve (KiCad never fills one); carried for schema uniformity, same as `Segment`/`Arc`.
        #[serde(default)]
        filled: bool,
        start: Point,
        c1: Point,
        c2: Point,
        end: Point,
    },
}

impl Shape {
    pub fn id(&self) -> &str {
        match self {
            Shape::Segment { id, .. } | Shape::Arc { id, .. } | Shape::Rect { id, .. } | Shape::Circle { id, .. } | Shape::Polygon { id, .. } | Shape::Bezier { id, .. } => id,
        }
    }
    pub fn set_id(&mut self, new_id: String) {
        match self {
            Shape::Segment { id, .. } | Shape::Arc { id, .. } | Shape::Rect { id, .. } | Shape::Circle { id, .. } | Shape::Polygon { id, .. } | Shape::Bezier { id, .. } => *id = new_id,
        }
    }
    pub fn layer(&self) -> &str {
        match self {
            Shape::Segment { layer, .. } | Shape::Arc { layer, .. } | Shape::Rect { layer, .. } | Shape::Circle { layer, .. } | Shape::Polygon { layer, .. } | Shape::Bezier { layer, .. } => layer,
        }
    }
    /// `PCB_SHAPE::SetLayer` -- part of `dialog_pcb_shape_properties`'s own
    /// editable field set (GAPS.md #11), via `eda_ops::Cmd::EditShape`.
    pub fn set_layer(&mut self, new_layer: String) {
        match self {
            Shape::Segment { layer, .. } | Shape::Arc { layer, .. } | Shape::Rect { layer, .. } | Shape::Circle { layer, .. } | Shape::Polygon { layer, .. } | Shape::Bezier { layer, .. } => *layer = new_layer,
        }
    }
    /// `PCB_SHAPE::SetWidth` (`STROKE_PARAMS`'s width -- see `set_layer`'s doc).
    pub fn set_stroke_width(&mut self, width: Nm) {
        match self {
            Shape::Segment { stroke_width, .. } | Shape::Arc { stroke_width, .. } | Shape::Rect { stroke_width, .. } | Shape::Circle { stroke_width, .. } | Shape::Polygon { stroke_width, .. } | Shape::Bezier { stroke_width, .. } => {
                *stroke_width = width
            }
        }
    }
    pub fn stroke_width(&self) -> Nm {
        match self {
            Shape::Segment { stroke_width, .. } | Shape::Arc { stroke_width, .. } | Shape::Rect { stroke_width, .. } | Shape::Circle { stroke_width, .. } | Shape::Polygon { stroke_width, .. } | Shape::Bezier { stroke_width, .. } => *stroke_width,
        }
    }
    pub fn is_filled(&self) -> bool {
        match self {
            Shape::Segment { filled, .. } | Shape::Arc { filled, .. } | Shape::Rect { filled, .. } | Shape::Circle { filled, .. } | Shape::Polygon { filled, .. } | Shape::Bezier { filled, .. } => *filled,
        }
    }
    /// `PCB_SHAPE::SetFilled` (see `set_layer`'s doc).
    pub fn set_filled(&mut self, filled_value: bool) {
        match self {
            Shape::Segment { filled, .. } | Shape::Arc { filled, .. } | Shape::Rect { filled, .. } | Shape::Circle { filled, .. } | Shape::Polygon { filled, .. } | Shape::Bezier { filled, .. } => *filled = filled_value,
        }
    }
    /// Every point the geometry is made of, in a stable order -- used both
    /// to seed the id hash and, in `eda-ops`, to validate the shape has
    /// enough of them (a polygon needs 3+).
    pub fn points(&self) -> Vec<Point> {
        match self {
            Shape::Segment { start, end, .. } => vec![*start, *end],
            Shape::Arc { start, mid, end, .. } => vec![*start, *mid, *end],
            Shape::Rect { start, end, .. } => vec![*start, *end],
            Shape::Circle { center, end, .. } => vec![*center, *end],
            Shape::Polygon { pts, .. } => pts.clone(),
            Shape::Bezier { start, c1, c2, end, .. } => vec![*start, *c1, *c2, *end],
        }
    }
    /// A `Bezier`'s flattened polyline (`EDA_SHAPE::RebuildBezierToSegmentsPointsList`:
    /// `BEZIER_POLY::GetPoly` at the board's `m_MaxError`, [`crate::bezier::BEZIER_MAX_ERROR_NM`]);
    /// `None` for every other kind.
    pub fn bezier_points(&self) -> Option<Vec<Point>> {
        match self {
            Shape::Bezier { start, c1, c2, end, .. } => Some(crate::bezier::bezier_polyline(*start, *c1, *c2, *end, crate::bezier::BEZIER_MAX_ERROR_NM)),
            _ => None,
        }
    }
    /// Shift every point of the geometry by `(dx, dy)` -- what dragging a
    /// hand-drawn shape does; there is no single "position" field to set
    /// the way there is for a via or a text, since a shape's geometry is
    /// two or more points.
    pub fn translate(&mut self, dx: Nm, dy: Nm) {
        let shift = |p: &mut Point| {
            p.x += dx;
            p.y += dy;
        };
        match self {
            Shape::Segment { start, end, .. } | Shape::Rect { start, end, .. } => {
                shift(start);
                shift(end);
            }
            Shape::Arc { start, mid, end, .. } => {
                shift(start);
                shift(mid);
                shift(end);
            }
            Shape::Circle { center, end, .. } => {
                shift(center);
                shift(end);
            }
            Shape::Polygon { pts, .. } => pts.iter_mut().for_each(shift),
            Shape::Bezier { start, c1, c2, end, .. } => {
                shift(start);
                shift(c1);
                shift(c2);
                shift(end);
            }
        }
    }
    fn id_seed(&self) -> String {
        let kind = match self {
            Shape::Segment { .. } => "segment",
            Shape::Arc { .. } => "arc",
            Shape::Rect { .. } => "rect",
            Shape::Circle { .. } => "circle",
            Shape::Polygon { .. } => "polygon",
            Shape::Bezier { .. } => "bezier",
        };
        let pts: Vec<String> = self.points().iter().map(|p| format!("{},{}", p.x, p.y)).collect();
        format!("{kind}|{}|{}", self.layer(), pts.join(";"))
    }
}

/// Horizontal text justification, KiCad's `justify left|right` (absent =
/// centred).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextJustify {
    Left,
    #[default]
    Center,
    Right,
}

/// Vertical text justification, KiCad's `justify top|bottom` (absent = centred).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextVAlign {
    Top,
    #[default]
    Center,
    Bottom,
}

/// Where one field of a symbol, a power symbol or a sheet is drawn: KiCad's `SCH_FIELD` position, angle, justification and
/// visibility (`eeschema/sch_field.cpp`), kept per instance because the library only knows where a field goes on an unplaced
/// symbol, and Autoplace Fields moves them.
///
/// The placement is in the frame of the *unturned, unmirrored* item, measured from its origin (a symbol's box corner, a power symbol's
/// pin, a sheet's top-left corner), the way a pin is: a move, a turn or a mirror carries the field along with no edit of its own.
/// `SymbolInstance::rot`/`mirrored` take it to the sheet, as KiCad's `TRANSFORM` does for `SCH_FIELD::GetPosition`
/// (`eda_engine::fields::page_field`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldPlacement {
    /// `Reference`, `Value`, `Footprint`, `Datasheet`; a sheet's `Sheetname`, `Sheetfile`; a user field's own name.
    pub name: String,
    /// The text's anchor, nanometres from the item's origin.
    #[serde(deserialize_with = "crate::units::de")]
    pub dx: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub dy: Nm,
    /// The text's own angle before the item turns it: 0 (horizontal) or 90_000 (vertical).
    #[serde(default, skip_serializing_if = "is_zero_angle")]
    pub angle: Millideg,
    #[serde(default, skip_serializing_if = "is_default")]
    pub h: TextJustify,
    #[serde(default, skip_serializing_if = "is_default")]
    pub v: TextVAlign,
    /// Drawn on the sheet (a hidden field keeps its place for when it is shown).
    #[serde(default = "d_true_field", skip_serializing_if = "is_true_field")]
    pub visible: bool,
    /// The text's size (its height and its width), nanometres: `EDA_TEXT::GetTextWidth`. 0 is KiCad's default for a field, 50 mil
    /// (`DEFAULT_SIZE_TEXT`, 1.27 mm), which is what every field has until Field Properties sets another.
    #[serde(default, skip_serializing_if = "is_zero_nm")]
    #[serde(alias = "size_um", deserialize_with = "crate::units::de")]
    pub size_nm: Nm,
    /// `EDA_TEXT::IsBold` / `IsItalic`: the pen is a fifth of the size instead of an eighth, the strokes lean.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    /// `SCH_FIELD::IsNameShown` (`(show_name yes)`): the text is drawn as `Name: value`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub name_shown: bool,
    /// `!SCH_FIELD::CanAutoplace` (`(do_not_autoplace yes)`): Autoplace Fields leaves this field where it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_autoplace: bool,
}

impl FieldPlacement {
    /// A visible field named `name` at its owner's origin, horizontal, centred, in the default size.
    pub fn at_origin(name: &str) -> FieldPlacement {
        FieldPlacement { name: name.to_string(), dx: Nm::ZERO, dy: Nm::ZERO, angle: 0, h: TextJustify::Center, v: TextVAlign::Center, visible: true, size_nm: Nm::ZERO, bold: false, italic: false, name_shown: false, no_autoplace: false }
    }

    /// The size the text is set in, nanometres (the default when none was set).
    pub fn text_size_nm(&self) -> Nm {
        if self.size_nm > Nm::ZERO {
            self.size_nm
        } else {
            DEFAULT_FIELD_SIZE_NM
        }
    }
}

/// `DEFAULT_SIZE_TEXT` (50 mils): the size of a field, a label and a text until another is set.
pub const DEFAULT_FIELD_SIZE_NM: Nm = Nm::new(1_270_000);

fn d_true_field() -> bool {
    true
}
fn is_true_field(b: &bool) -> bool {
    *b
}
fn is_zero_angle(a: &Millideg) -> bool {
    *a == 0
}
fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

/// The key of a placed symbol's fields in [`SchematicSection::field_layout`]: its reference, with the unit after a `#` for any
/// unit but the first (each placed unit draws its own).
pub fn field_key(id: &str, unit: u32) -> String {
    if unit <= 1 {
        id.to_string()
    } else {
        format!("{id}#{unit}")
    }
}

/// The id of one pin of a placed symbol as an item of the sheet (`SCH_PIN_T`): `pin:<field_key>:<pin number>`. A pin has no id of its own in KiCad
/// (it belongs to its symbol, which a file names by reference and unit), so the studio selects it by this.
pub fn pin_item_id(key: &str, number: &str) -> String {
    format!("pin:{key}:{number}")
}

/// The [`field_key`] and the pin number of a [`pin_item_id`]; `None` for any other id. The key ends at the first `:` after the prefix (a reference
/// holds none), so a pin number may hold colons.
pub fn parse_pin_item_id(id: &str) -> Option<(&str, &str)> {
    let rest = id.strip_prefix("pin:")?;
    let (key, number) = rest.split_once(':')?;
    (!key.is_empty() && !number.is_empty()).then_some((key, number))
}

/// Free-standing board text (KiCad's `PCB_TEXT` / `gr_text`): silkscreen
/// labels, fab notes -- anything that is not a footprint's own reference or
/// value field (those stay on `FootprintInstance`/`Part`, exactly as
/// today).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub content: String,
    pub at: Point,
    #[serde(default)]
    pub angle: Millideg,
    /// KiCad layer name ("F.SilkS", "F.Fab", ...).
    pub layer: String,
    /// Font size, nm, applied equally to height and width (every text this
    /// model produces is drawn at a square aspect, like the schematic
    /// exporter's ref/value labels).
    #[serde(alias = "size_um", deserialize_with = "crate::units::de")]
    pub size_nm: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub stroke_width: Nm,
    #[serde(default)]
    pub justify: TextJustify,
    /// Read from the back of the board, KiCad's `justify mirror`.
    #[serde(default)]
    pub mirror: bool,
}

impl Text {
    fn id_seed(&self) -> String {
        format!("{}|{},{}|{}|{}", self.content, self.at.x, self.at.y, self.angle, self.layer)
    }
}

/// Task item 5: `common/tool/group_tool.cpp` / `pcbnew/pcb_group.cpp`'s
/// `PCB_GROUP` -- a named set of member item ids, no geometry of its own
/// (its on-screen box is always derived from its members). Lives on
/// `DrawingsSection` rather than a new top-level `Design` field purely
/// for the lowest construction-site ripple (`DrawingsSection` already
/// derives `Default` and every existing literal already spreads it); a
/// group can reference a footprint/track/via/zone/shape/text id, not
/// just a drawing, so this is a storage-convenience choice, not a claim
/// that a group *is* a drawing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    /// Stable id (`grp_xxxxxxxxxxxx`). Deterministic from the member id
    /// set (sorted, so member order never matters) -- see `Track`/`Zone`'s
    /// own docs for why every id here is content-derived, never random.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// `PCB_GROUP::GetName()`. Empty = unnamed (KiCad's own default).
    #[serde(default)]
    pub name: String,
    /// Ids of every direct member -- a part reference, a track/via/zone/
    /// shape/text/dimension id, or another group's id (`EDA_GROUP::m_items`
    /// holds any item, so groups nest). An id is a member of one group at
    /// most and the nesting never loops; `DrawingsSection::group_leaves`
    /// and friends (`groups.rs`) read the tree.
    pub member_ids: Vec<String>,
    /// `EDA_GROUP::m_designBlockLibId`: the `Lib:Name` of the design block this group was placed from or saved to (`(lib_id "Lib:Name")` in the group's form), empty for a
    /// group with no such link. The link is what Place Linked Design Block, Save to Linked Design Block and Apply Design Block Layout read.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub design_block: String,
}

impl Group {
    /// What the id of a group is derived from: its members, sorted (`next_item_id( "grp", .. )`). Public for the importer, which
    /// names inner groups before the groups that hold them.
    pub fn id_seed(&self) -> String {
        let mut members = self.member_ids.clone();
        members.sort();
        members.join(",")
    }
}

/// Task item 7: `pcbnew/pcb_dimension.h`'s `PCB_DIMENSION_BASE` hierarchy
/// (`PCB_DIM_ALIGNED`/`PCB_DIM_ORTHOGONAL`/`PCB_DIM_RADIAL`/`PCB_DIM_LEADER`/
/// `PCB_DIM_CENTER`), collapsed into one struct with a kind-specific tag
/// instead of five item types, matching this model's existing `Shape`
/// enum's own shape (one struct per real KiCad class would ripple the
/// same way `Shape` avoids). `start`/`end` are the two "feature points"
/// every kind has (source's own term) -- what they mean depends on
/// `kind`, documented on each variant.
///
/// The measured value and the dimension's own displayed text are never
/// stored: both are recomputed fresh from `start`/`end` plus these
/// formatting fields, the same way source's own `Update()`/`GetValueText()`
/// do (`override_text`, when set, replaces the computed number but still
/// goes through prefix/suffix/units-suffix formatting same as source's
/// `m_overrideTextEnabled`). `crates/connectivity::dimension` computes
/// the geometry (crossbar/extension lines/arrows/leader/text position)
/// and formatted text fresh from this struct on every read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dimension {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub layer: String,
    pub kind: DimensionKind,
    /// The first feature point. An `Aligned`/`Orthogonal` dimension's own
    /// first measured point; a `Radial`/`Center`'s circle/arc centre; a
    /// `Leader`'s arrow tip.
    pub start: Point,
    /// The second feature point. An `Aligned`/`Orthogonal`'s second
    /// measured point; a `Radial`'s point on the circle/arc (defines the
    /// radius); a `Leader`'s knee (where the line bends toward the text);
    /// a `Center`'s own arm endpoint (defines the cross's size and angle).
    pub end: Point,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub suffix: String,
    /// `PCB_DIMENSION_BASE::m_overrideTextEnabled`/`m_valueString`
    /// collapsed into one option, rather than a bool plus a string that's
    /// only meaningful when the bool is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_text: Option<String>,
    pub units: DimensionUnits,
    pub units_format: DimensionUnitsFormat,
    /// KiCad's `DIM_PRECISION`: 0-5 (`X` .. `X_XXXXX`) are that many
    /// decimals; 6-9 (`V_VV` .. `V_VVVVV`) are unit-dependent levels whose
    /// decimals `PCB_DIMENSION_BASE::GetValueText` works out from the units
    /// (inch `p - 4`, mils `max(0, p - 7)`, mm `p - 5`), see
    /// `eda_connectivity::dimension::decimals`.
    pub precision: u8,
    pub suppress_trailing_zeros: bool,
    pub text_position: DimensionTextPosition,
    pub keep_text_aligned: bool,
    /// Only meaningful when `keep_text_aligned` is false -- otherwise the
    /// geometry pass overwrites this every time, same as source recomputing
    /// `GetTextAngle()` from the crossbar/knee angle on every `Update()`.
    #[serde(default)]
    pub text_angle: Millideg,
    #[serde(alias = "text_size_um", deserialize_with = "crate::units::de")]
    pub text_size_nm: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub stroke_width: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub arrow_length: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub extension_offset: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub extension_height: Nm,
    pub arrow_direction: ArrowDirection,
    /// `EDA_TEXT::GetTextThickness()` of the dimension's text, nm. `None` (or 0) is the automatic pen (`GetAutoThickness`: a thickness of 0, a file's
    /// `(font ..)` with no `(thickness ..)`), which the label is drawn with as [`Dimension::text_pen_nm`] says (`GetEffectiveTextPenWidth`: an eighth of
    /// the text width, a fifth when bold; UI-LEFT-3 P3-11 -- it was 15 % of the height before). Additive: absent in an older `design.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "text_thickness_um", deserialize_with = "crate::units::de")]
    pub text_thickness_nm: Option<Nm>,
    /// The text anchor as the file has it (`gr_text`'s own `(at x y)`), kept for a `Radial`
    /// and a `Leader`: KiCad's `PCB_DIM_RADIAL::updateGeometry` and
    /// `PCB_DIM_LEADER::updateGeometry` draw the leader line *to* `GetTextPos()` and never move
    /// the text, and `PCB_DIM_RADIAL::updateText` only turns it toward that position. An
    /// aligned or orthogonal dimension's text is recomputed (`text_position`) unless the text was
    /// placed by hand (`DimensionTextPosition::Manual`), which keeps it here; otherwise it is
    /// `None`. Additive: absent in an older `design.json`, where the geometry pass places it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_pos: Option<Point>,
    /// `DIM_TEXT_BORDER` (`pcb_dimension.h`): the frame around a `Leader`'s text, its own
    /// `(text_frame N)`. The other kinds have none, and only a leader writes the token.
    #[serde(default, skip_serializing_if = "DimensionTextBorder::is_none")]
    pub text_frame: DimensionTextBorder,
    /// The rest of the label's `EDA_TEXT` attributes (UI-LEFT-2 PP11): its width apart from its height, face, bold, italic, mirror, horizontal
    /// justification and keep-upright, as `PCB_DIMENSION_BASE` (a `PCB_TEXT`) holds them. Additive: absent in an older `design.json` and for a
    /// dimension that has none of them (a square, centred stroke-font label mirrored as its layer's side says) -- a branch's `Dimension { .. }`
    /// literal takes `text_effects: Default::default()`.
    #[serde(default, skip_serializing_if = "DimensionTextEffects::is_default")]
    pub text_effects: DimensionTextEffects,
}

impl Dimension {
    pub(crate) fn id_seed(&self) -> String {
        format!("{:?}|{},{}|{},{}", self.kind, self.start.x, self.start.y, self.end.x, self.end.y)
    }

    /// `GetTextWidth()`: the label's own width, else its height (a square label).
    pub fn text_width_nm(&self) -> Nm {
        self.text_effects.width_nm.unwrap_or(self.text_size_nm)
    }

    /// `GetAutoThickness()`: the label has no pen of its own (a thickness of 0).
    pub fn text_auto_thickness(&self) -> bool {
        self.text_thickness_nm.is_none_or(|t| t == Nm::ZERO)
    }

    /// `EDA_TEXT::GetEffectiveTextPenWidth()` of the label: its own thickness, or, at 1 nm or less, `GetPenSizeForBold( GetTextWidth() )` (a fifth) when bold and
    /// `GetPenSizeForNormal( GetTextWidth() )` (an eighth) when not; then `ClampTextPenSize( pen, GetTextSize() )`, at most a quarter of the smaller of the width and height.
    pub fn text_pen_nm(&self) -> Nm {
        let width = self.text_width_nm();
        let mut pen = self.text_thickness_nm.unwrap_or(Nm::ZERO);
        if pen <= Nm::new(1) {
            pen = if self.text_effects.bold { Nm::kiround(width.as_f64() / 5.0) } else { Nm::kiround(width.as_f64() / 8.0) };
        }
        let size = width.abs().min(self.text_size_nm.abs());
        pen.min(Nm::kiround(size.as_f64() * 0.25))
    }

    /// `IsMirrored()`: the label's own mirror, else what `DRAWING_TOOL::DrawDimension` gives a new one (`SetMirrored( m_board->IsBackLayer( layer ) )`),
    /// which is what the writer always wrote before the flag was kept.
    pub fn text_mirrored(&self) -> bool {
        self.text_effects.mirrored.unwrap_or_else(|| self.layer.starts_with("B."))
    }

    /// `PCB_DIMENSION_BASE::Mirror`'s `if( IsSideSpecific() ) SetMirrored( !IsMirrored() )`, called by a flip before the layer changes: a label with a mirror
    /// of its own on a front or back layer turns it over. One without follows its layer's side, which the flip changes along with it.
    pub fn flip_text_mirror(&mut self) {
        let side_specific = self.layer.starts_with("F.") || self.layer.starts_with("B.");
        if let (Some(m), true) = (&mut self.text_effects.mirrored, side_specific) {
            *m = !*m;
        }
    }
}

/// A dimension label's `EDA_TEXT` attributes past its height and pen ([`Dimension::text_size_nm`], [`Dimension::text_thickness_nm`]), each at the
/// value a dimension without it has. `PCB_IO_KICAD_SEXPR::format( const PCB_DIMENSION_BASE* )` writes them in the label's `(gr_text .. (effects (font
/// (face ..) (size H W) (thickness ..) (bold yes) (italic yes)) (justify left|right mirror)))` (`EDA_TEXT::Format`), and `parseDIMENSION`'s `T_gr_text`
/// reads them back (`parsePCB_TEXT`); Dimension Properties (`DIALOG_DIMENSION_PROPERTIES::updateDimensionFromDialog`) and the Properties panel
/// (`PCB_TEXT_DESC` / `EDA_TEXT_DESC`, inherited by `DIMENSION_DESC`) set them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DimensionTextEffects {
    /// `GetTextWidth()`, nm, when it is not the height (`(size H W)`'s second number).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub width_nm: Option<Nm>,
    /// `(face "..")`: the outline font the label is set in; none is KiCad's stroke font.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    /// `IsMirrored()` (`(justify .. mirror)`); `None` is what the layer's side gives (a back layer's label is mirrored), see [`Dimension::text_mirrored`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirrored: Option<bool>,
    /// `GetHorizJustify()` (`(justify left|right)`); centred when absent, as `PCB_DIMENSION_BASE`'s constructor leaves it.
    #[serde(default, skip_serializing_if = "is_centre_justify")]
    pub h_justify: TextJustify,
    /// `IsKeepUpright()`. KiCad keeps it only in memory for a dimension: `format( const PCB_TEXT* )` writes `(unlocked ..)` for a footprint's text and
    /// formats a dimension's label with no parent footprint, and `PCB_TEXT::GetDrawRotation` turns only a footprint text upright; the label's angle is
    /// `updateText`'s. Kept here, never written, never drawn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_upright: bool,
}

impl DimensionTextEffects {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn is_centre_justify(j: &TextJustify) -> bool {
    *j == TextJustify::Center
}

/// `PCB_DIMENSION_BASE`'s five concrete subclasses, as a tag instead of
/// five item types -- see [`Dimension`]'s own doc.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DimensionKind {
    /// `PCB_DIM_ALIGNED`: a crossbar parallel to `end - start`, offset
    /// perpendicular by `height` (signed -- which side of the feature
    /// line the crossbar falls on).
    Aligned {
        #[serde(deserialize_with = "crate::units::de")]
        height: Nm,
    },
    /// `PCB_DIM_ORTHOGONAL`: like `Aligned`, but the crossbar is locked
    /// horizontal or vertical and only that axis of `end - start` is
    /// measured, with a second, independent extension line compensating
    /// for `end` not actually lying on the (axis-locked) crossbar.
    Orthogonal {
        #[serde(deserialize_with = "crate::units::de")]
        height: Nm,
        horizontal: bool,
    },
    /// `PCB_DIM_RADIAL`: `start` is the circle/arc centre (also where a
    /// small fixed-size `+` mark is drawn, `PCB_DIM_RADIAL::updateGeometry`'s
    /// own `centerArm` cross), `end` a point on it; a leader runs outward
    /// from `end` by `leader_length` to a knee, then on to the text.
    Radial {
        #[serde(deserialize_with = "crate::units::de")]
        leader_length: Nm,
    },
    /// `PCB_DIM_LEADER`: a line from `start` (arrow tip) to `end` (knee),
    /// then on to the text, which [`Dimension::text_frame`] may frame.
    Leader,
    /// `PCB_DIM_CENTER`: a `+` mark at `start`, sized and oriented by
    /// `end - start` (one arm along that vector, the other rotated 90°).
    /// Never shows text in practice (nothing stops it, same as source).
    Center,
}

/// `DIM_UNITS_MODE` (`AUTOMATIC` follows the app's own display unit,
/// `state.units` on the frontend -- same split `EDA_UNITS`/`DIM_UNITS_MODE`
/// have in source, where a dimension can pin its own units independent of
/// the frame's).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionUnits {
    Mm,
    Mil,
    Inch,
    Automatic,
}

/// `DIM_UNITS_FORMAT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionUnitsFormat {
    NoSuffix,
    BareSuffix,
    ParenSuffix,
}

/// `DIM_TEXT_POSITION`: the file's `(text_position_mode 0|1|2)`. `Manual` keeps the text where the user put it ([`Dimension::text_pos`]: the point
/// editor's text handle, `ALIGNED_DIMENSION_POINT_EDIT_BEHAVIOR::updateAlignedDimension`'s `SetTextPositionMode( DIM_TEXT_POSITION::MANUAL )`, or the
/// dialog's Position mode with its X and Y): `PCB_DIM_ALIGNED::updateText` and `PCB_DIM_ORTHOGONAL::updateText` move the text only for `OUTSIDE` and
/// `INLINE`. Added after the other two (UI-LEFT P13), so nothing on disk before it carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionTextPosition {
    Outside,
    Inline,
    Manual,
}

impl DimensionTextPosition {
    /// The number `(text_position_mode N)` writes: `DIM_TEXT_POSITION`'s OUTSIDE 0, INLINE 1, MANUAL 2.
    pub fn code(self) -> u8 {
        match self {
            DimensionTextPosition::Outside => 0,
            DimensionTextPosition::Inline => 1,
            DimensionTextPosition::Manual => 2,
        }
    }

    /// Inverse of [`DimensionTextPosition::code`] (`static_cast<DIM_TEXT_POSITION>( parseInt( "text position mode" ) )`); a number that is none of the three is
    /// outside.
    pub fn from_code(n: i64) -> DimensionTextPosition {
        match n {
            1 => DimensionTextPosition::Inline,
            2 => DimensionTextPosition::Manual,
            _ => DimensionTextPosition::Outside,
        }
    }

    /// The word the studio's JSON uses (`outside`, `inline`, `manual`).
    pub fn word(self) -> &'static str {
        match self {
            DimensionTextPosition::Outside => "outside",
            DimensionTextPosition::Inline => "inline",
            DimensionTextPosition::Manual => "manual",
        }
    }
}

/// `DIM_ARROW_DIRECTION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrowDirection {
    Inward,
    Outward,
}

/// `DIM_TEXT_BORDER` (`pcb_dimension.h`): a leader's `(text_frame N)`, 0 to 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionTextBorder {
    /// `DIM_TEXT_BORDER::NONE`.
    #[default]
    None,
    /// `DIM_TEXT_BORDER::RECTANGLE`.
    Rectangle,
    /// `DIM_TEXT_BORDER::CIRCLE`.
    Circle,
    /// `DIM_TEXT_BORDER::ROUNDRECT`.
    RoundRect,
}

impl DimensionTextBorder {
    fn is_none(&self) -> bool {
        *self == Self::None
    }
}

/// `BOARD_DESIGN_SETTINGS`'s `m_Dimension*` fields -- see [`Dimension`]'s
/// own doc on why these are only applied once, at creation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DimensionSettings {
    pub units: DimensionUnits,
    pub units_format: DimensionUnitsFormat,
    pub precision: u8,
    pub suppress_trailing_zeros: bool,
    pub text_position: DimensionTextPosition,
    pub keep_text_aligned: bool,
    #[serde(alias = "text_size_um", deserialize_with = "crate::units::de")]
    pub text_size_nm: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub stroke_width: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub arrow_length: Nm,
    #[serde(deserialize_with = "crate::units::de")]
    pub extension_offset: Nm,
    /// `PCB_DIM_ALIGNED`'s own constructor default (`m_arrowLength *
    /// sin(27.5deg)`) rather than a `BOARD_DESIGN_SETTINGS` field -- source
    /// has no separate board-wide setting for this either.
    #[serde(deserialize_with = "crate::units::de")]
    pub extension_height: Nm,
}

impl Default for DimensionSettings {
    /// `BOARD_DESIGN_SETTINGS::BOARD_DESIGN_SETTINGS()`'s own real
    /// defaults (`board_design_settings.cpp`): precision X_XXXX (4
    /// decimals here, this struct's flat scale), units automatic, no unit
    /// suffix, suppress trailing zeroes, text outside, kept aligned,
    /// 50 mil arrow length, 0.5 mm extension offset. `text_size_nm`/
    /// `stroke_width` fall back to this model's own general text/line
    /// defaults (source pulls these from the generic per-layer text/line
    /// style, not a dimension-specific constant).
    fn default() -> Self {
        let arrow_length = 1_270_000; // 50 mil
        DimensionSettings {
            units: DimensionUnits::Automatic,
            units_format: DimensionUnitsFormat::NoSuffix,
            precision: 4,
            suppress_trailing_zeros: true,
            text_position: DimensionTextPosition::Outside,
            keep_text_aligned: true,
            text_size_nm: Nm::new(1_000_000),
            stroke_width: Nm::new(200_000),
            arrow_length: Nm::new(arrow_length),
            extension_offset: Nm::new(500_000), // 0.5mm
            // `static_cast<int>( m_arrowLength * s_arrowAngle.Sin() )`: truncated, not rounded.
            extension_height: Nm::new((arrow_length as f64 * 27.5f64.to_radians().sin()) as i64),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawingsSection {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shapes: Vec<Shape>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<Text>,
    /// Task item 5. See [`Group`]'s own doc for why it lives here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<Group>,
    /// Task item 7. See [`Dimension`]'s own doc.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<Dimension>,
    /// The length-tuning patterns (`PCB_TUNING_PATTERN`, a `PCB_GENERATOR`): each lists the tracks of its meander and keeps what it takes to build
    /// them again -- see [`crate::tuning::TuningPattern`]. Written to the `.kicad_pcb` as `(generated ..)`. Additive: absent in an older
    /// `design.json` reads as "no patterns". Lives here for the reason [`Group`] does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tuning_patterns: Vec<crate::tuning::TuningPattern>,
    /// `BOARD_DESIGN_SETTINGS`'s dimension-related fields -- the defaults
    /// a freshly drawn [`Dimension`] is styled from (`StyleFromSettings`),
    /// then carries its own copies of afterward (this struct is never
    /// re-applied automatically, matching source).
    #[serde(default)]
    pub dimension_settings: DimensionSettings,
    /// Per-placed-footprint solder-mask facts an imported board needs but a
    /// library [`crate::Footprint`] + [`FootprintInstance`] cannot carry (pad
    /// layer sets and mask margins, mask-only pads, net-tie groups,
    /// `allow_soldermask_bridges`, the zone facts). The footprint's silkscreen,
    /// fab and mask graphics and its texts are not here any more: they are the
    /// footprint's own ([`crate::fp_art::FpArt`], [`crate::Footprint::art`]).
    /// Empty for a design that did not come from a `.kicad_pcb`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub footprint_extras: Vec<FootprintExtra>,
    /// Zone-connection edits made on the board to placed footprints and their pads (Footprint Properties and Pad Properties:
    /// Zone connection, relief gap, spoke width and angle, clearance). They sit over what a `.kicad_pcb` import left in
    /// [`FootprintExtra`], and over a published library footprint's own: see [`Design::pad_zone_facts`]. Additive: absent in an
    /// older `design.json` reads as "no edits".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zone_overrides: Vec<FootprintZoneOverrides>,
    /// The board's default zone settings (`BOARD_DESIGN_SETTINGS::GetDefaultZoneSettings`), what a new zone's dialog opens on (`ZONE_CREATE_HELPER::createNewZone`):
    /// the settings of the zone Zone Properties was last OK'd on (`PCB_EDIT_FRAME::Edit_Zone_Params`' `SetDefaultZoneSettings( zoneInfo )`, `ZONE_SETTINGS <<
    /// *aZone` with no net), as a zone with no outline, net or id. `None` is `ZONE_SETTINGS`' own. UI-LEFT-2 PP10. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_defaults: Option<Zone>,
    /// The board's default zone settings' "Locked" (`ZONE_SETTINGS::m_Locked`, Board Setup > Zones' box, KiCad 25ec2335 `PANEL_ZONE_PROPERTIES::AcceptOptions`):
    /// a new zone starts locked (`ZONE_CREATE_HELPER::createNewZone`, `ExportSetting`'s `SetLocked`), here put in [`Self::locked_ids`]. A zone's lock is that
    /// list's, not a setting of its own, so the default's is kept beside [`Self::zone_defaults`]. KiCad keeps it in memory only (`BOARD_DESIGN_SETTINGS` has no
    /// `defaults.zones.locked`), so the derived project does not carry it; here `design.json` keeps it (UI-LEFT-3 B3-4). Additive.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zone_defaults_locked: bool,
    /// Board Setup > Design Rules > Microvia Stacks (KiCad 25ec2335 `BOARD_DESIGN_SETTINGS::m_ViaStackPresets`, `PANEL_SETUP_VIA_STACKS`), the project's
    /// `board.design_settings.via_stack_presets`, in the page's order (UI-LEFT-3 B3-8). Additive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub via_stack_presets: Vec<crate::setup_pages::ViaStackPreset>,
    /// Explicit per-via tenting overrides (`(via ... (tenting ..))`), looked
    /// up by position+net; a via with no entry follows the board setting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub via_tenting: Vec<ViaTenting>,
    /// Board-level `gr_text` on a silkscreen layer with its full layout
    /// attributes (vertical justification, glyph width/height), imported
    /// from a `.kicad_pcb`. When non-empty these replace `texts`' silkscreen
    /// entries in the silk DRC.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub silk_texts: Vec<FootprintText>,
    /// Board-level `gr_text` on a copper layer: real copper, clearance-
    /// checked against other copper and knocked out of zone fills.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copper_texts: Vec<FootprintText>,
    /// `BOARD_ITEM::IsLocked()`: ids of every locked item -- a placed part's
    /// reference, or a track/via/zone/shape/text id. Cross-kind on purpose,
    /// same storage-convenience reason [`Group`] lives here (one set, one
    /// `Cmd::SetLocked`, no per-struct field to thread through every
    /// construction site). Sorted and de-duplicated; `eda_ops` prunes ids
    /// whose item no longer exists whenever it rewrites the set. Additive:
    /// absent in an older `design.json` reads as "nothing locked".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locked_ids: Vec<String>,
    /// `BOARD_DESIGN_SETTINGS::GetAuxOrigin()`: the drill/place file origin
    /// (`pcbnew.EditorControl.drillOrigin`), the point drill files, position
    /// files and the Gerber plots measure from when they ask for it. `None` is
    /// KiCad's default, (0, 0). Written to the derived `.kicad_pcb` as
    /// `(aux_axis_origin x y)`. Additive: absent in an older `design.json`
    /// reads as "no origin set".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aux_origin: Option<Point>,
    /// `BOARD::GetPageSettings()`: the board's paper (Page Settings, `common.Control.pageSettings`), written to the
    /// derived `.kicad_pcb` as `(paper ...)`. `None` is KiCad's default, A4 landscape. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<crate::page::PageSettings>,
    /// `BOARD::GetTitleBlock()`: the board's title block (Page Settings), written as `(title_block ...)`. `None` is an empty
    /// one. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_block: Option<TitleBlock>,
    /// `BOARD_DESIGN_SETTINGS::GetGridOrigin()`: the point the editing grid is anchored at (`common.Control.gridSetOrigin` /
    /// `gridResetOrigin` / `editGridOrigin`), so a grid point is `origin + n * grid`. `None` is KiCad's default, (0, 0). Written to the
    /// derived `.kicad_pcb` as `(grid_origin x y)`. Additive: absent in an older `design.json` reads as "no origin set".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_origin: Option<Point>,
    /// The board's drawing sheet file (Page Settings' "Drawing sheet:", `DIALOG_PAGES_SETTINGS::OnWksFileSelection`): a `.kicad_wks` path as KiCad keeps it in
    /// the project's `pcbnew.page_layout_descr_file` -- relative to the board's folder when the file is in it, else with a path variable or whole. `None` is
    /// KiCad's default sheet. Written to the derived `.kicad_pro` and passed to kicad-cli's plots (`--drawing-sheet`). Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing_sheet: Option<String>,
    /// Footprints that exist only on the board: copies of a footprint, and footprints pasted in from another board or from KiCad's
    /// clipboard, which have no part in the intent and no symbol in the schematic (KiCad's footprint without a schematic link).
    /// `board::load` folds each into the model as a part of its own -- see [`BoardPart`]. Additive: absent in an older
    /// `design.json` reads as "every footprint is one of the intent's parts".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub board_parts: Vec<BoardPart>,
    /// Nets the board has that come from neither the intent nor a pad of `board_parts`: the ones a design block placed on the board
    /// brought (`PCB_CONTROL::AppendBoard` loads the block's file into the board, which adds each of its nets by name). `board::load`
    /// adds each to the model as a net with no pins. Sorted, no repeats. Additive: absent reads as none. An entry is never taken away again: KiCad's
    /// Update PCB from Schematic would remove a net nothing uses (`RemoveUnusedNets`), here it stays until the design is edited by hand.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub board_nets: Vec<String>,
    /// The Net Inspector's renames and deletes of the board's nets (`PCB_NET_INSPECTOR_PANEL::onRenameSelectedNet`, `onDeleteSelectedNet`): laid over the nets
    /// the schematic (or the intent) gives the board, last, each time the board is loaded (`crates/cli/src/board_net_edits.rs`) -- KiCad renames or removes the
    /// board's `NETINFO_ITEM` and leaves the schematic as it is, until Update PCB from Schematic. `from` is the name the board would have without the edit,
    /// `to` the name it has; an empty `to` is a deleted net (its pads on no net). Additive: absent reads as none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub net_renames: Vec<NetRename>,
    /// File > Import > Netlist...'s record (`DIALOG_IMPORT_NETLIST`, `eda_ops::netlist_update`): the net names, symbol links and values the imported netlist gave the
    /// board's footprints, laid over the model last each time the board is loaded (`crates/cli/src/board.rs::build_model`), so the board keeps them where it would
    /// otherwise take its schematic's -- KiCad's Import Netlist changes the board alone. See [`crate::netlist_import`]. Additive: absent reads as none imported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_netlist: Option<crate::netlist_import::ImportedNetlist>,
    /// Board Setup's edits to the board's rules (net classes, constraints, solder mask and paste, text defaults,
    /// the stackup, violation severities, custom rules): laid over the intent's rules each time the board is
    /// loaded (`crate::rules::RulesOverlay::apply`, `crates/cli/src/board.rs::load`), the way `Design::nets` is.
    /// It lives here and not on `Design` because this is the one optional board-level section that derives
    /// `Default` -- `Design` is written out field by field in some fifty places. Additive: absent in an older
    /// `design.json` reads as "the intent's rules stand".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<crate::rules::RulesOverlay>,
    /// The DRC violations the user waived (`dialog_drc.cpp`'s "Exclude this violation"): `BOARD_DESIGN_SETTINGS::m_DrcExclusions`, written
    /// to the derived `.kicad_pro` as `board.design_settings.drc_exclusions`. Sorted by key, one entry per `(check, items)`. Additive:
    /// absent in an older `design.json` reads as "nothing waived". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drc_exclusions: Vec<DrcExclusion>,
    /// What was edited on the footprints of the board (the Footprint Properties and Pad Properties dialogs, the Properties panel): the
    /// Reference and Value text, user fields, the attributes (DNP, BOM, position files ...) and per-pad overrides. One entry per footprint
    /// that has any, sorted by id -- see [`crate::fp_edit`]. Additive: absent in an older `design.json` reads as "every footprint is as its
    /// library has it". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub footprint_edits: Vec<crate::fp_edit::FootprintEdit>,
    /// The intent's parts that have another reference now (Edit Reference, Annotate, Increment Annotations, Reannotate): laid over the intent's
    /// model each time the board is loaded ([`crate::fp_assign::apply_part_renames`]), so the part, its nets and everything keyed by it are
    /// under the new reference and nothing is left under the old one. One entry per renamed intent part, `from` the intent's reference, sorted by
    /// it. Additive: absent in an older `design.json` reads as "every part has the reference the intent gave it". Lives here for the reason
    /// `rules` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub renamed_parts: Vec<crate::fp_assign::PartRename>,
    /// The footprint each part of the board is on when the board changed it (Change Footprint, Update Footprint from Library, the symbol's Footprint field
    /// followed): the name, and the board's own copy of the footprint where it keeps one -- see [`crate::fp_assign`]. Laid over the intent's parts each time the
    /// board is loaded. One entry per part, sorted by reference. Additive: absent in an older `design.json` reads as "every part is on the footprint the intent
    /// gave it". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub footprint_assignments: Vec<crate::fp_assign::FootprintAssignment>,
    /// `true` when the board's outline is made of the shapes on layer `Edge.Cuts` in [`Self::shapes`] and of nothing else: an
    /// imported board whose Edge.Cuts have arcs, circles, rectangles, curves, cutouts or several loops, which a closed polygon of
    /// straight edges cannot hold. `placement.outline` is then only their summary (the outer ring of the largest outline, curves
    /// flattened -- `eda_drc::outline::refresh_outline_summary`), kept for the readers that want one polygon, and it is not written
    /// to the `.kicad_pcb`. `false` (the default, and an intent's outline) leaves `placement.outline` itself an Edge.Cuts item and any
    /// shape on Edge.Cuts one more of them, a cutout drawn on a board. See `eda_model::outline::edge_cuts_shapes`. Additive: absent in
    /// an older `design.json` reads as `false`. Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outline_is_shapes: bool,
    /// `BOARD::LegacyTeardrops()` (UI-LEFT-2 PP24): the board's teardrops are the file's own zones, not made from the pads' and vias' parameters -- a board read
    /// from a file that says `(general (legacy_teardrops yes))`, or that has a teardrop zone and is older than 20230517 (`parseZONE`). KiCad then leaves them
    /// alone as the board is edited (`TEARDROP_MANAGER::UpdateTeardrops` returns at once), hides the Properties panel's Teardrops rows (`supportsTeardrops`),
    /// greys the dialogs' Teardrops parts with "Board contains legacy teardrops." (`onTeardropsUpdateUi`), lets a teardrop zone be selected
    /// (`PCB_SELECTION_TOOL::Selectable`), and Edit Teardrops' OK clears it (`DIALOG_GLOBAL_EDIT_TEARDROPS::TransferDataFromWindow`). Additive: absent reads as
    /// `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy_teardrops: bool,
    /// `EDA_ITEM::m_customProperties` (KiCad 25ec2335, `std::map<wxString, wxString>`): the "Custom Properties" of a board item -- a name and a text, as many as
    /// the Properties panel's "Add Custom Property" made (`PCB_PROPERTIES_PANEL::addBlankCustomProperty`) or the file held (`(custom_property "name" "text")`,
    /// `KICAD_FORMAT::FormatCustomProperties`), by the item's id (a footprint's reference, a pad's `REF.NUM`, a graphic's, a text's, ..). An entry whose item is
    /// gone goes with it (`Board::tidy_custom_properties`). Additive: absent reads as "none" (UI-LEFT-3, the pcb-props leftovers).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_properties: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    /// The stroke width of the lines of `placement.outline` when they are written as `gr_line`s on `Edge.Cuts` (an imported board whose outline is one closed loop of lines
    /// of one width keeps the width: kicad-cli measures edge clearances from the drawn line, and plots it at that width). `None` is the width KiCad gives a line that
    /// says none. Additive: absent in an older `design.json` reads as `None`. Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "outline_width_um", deserialize_with = "crate::units::de")]
    pub outline_width_nm: Option<Nm>,
    /// What a board text has beyond [`Text`]'s fields (a glyph width that is not the height, a vertical justification, bold, italic, a knockout, the line spacing,
    /// a font face, an automatic stroke width), one entry per text that has any, keyed by the text's id -- see [`crate::board_text`]. Additive: absent in an older
    /// `design.json` reads as "every text is a square-sized, vertically centred, regular line". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_extras: Vec<crate::board_text::TextExtra>,
    /// The barcodes of the board (`(barcode ..)`, KiCad's `PCB_BARCODE`) -- see [`crate::barcode`]. Additive: absent in an older `design.json` reads as "none". Lives here
    /// for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub barcodes: Vec<crate::barcode::Barcode>,
    /// The text boxes, reference images and points of the board, and the hatch fill of its shapes (GAPS.md item 24, P16) -- see [`crate::pcb_items`]. Additive: absent in an older
    /// `design.json` reads as "none". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "crate::pcb_items::BoardItems::is_empty")]
    pub board_items: crate::pcb_items::BoardItems,
    /// The tables of the board (`(table ..)`, KiCad's `PCB_TABLE` with its `PCB_TABLECELL`s) -- see [`crate::table`]. Additive: absent in an older `design.json` reads as
    /// "none". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<crate::table::Table>,
    /// The board setup's tokens the writer does not make from `BoardRules`, as the file wrote them: KiCad 10's defaults for the vias that say nothing of their own,
    /// `(covering (front no) (back no))`, `(plugging ..)`, `(capping no)` and `(filling no)`. Additive: absent reads as "none".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup_tokens: Vec<String>,
    /// The board's plot settings, `(setup (pcbplotparams ..))` (KiCad's `PCB_PLOT_PARAMS`), as an imported board had them -- see [`crate::plot_params`]. The Plot dialog
    /// and kicad-cli's `--board-plot-params` plot with them. Additive: absent in an older `design.json` (and for a board that never had a block) reads as KiCad's defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plot_params: Option<crate::plot_params::PlotParams>,
    /// Export IPC-2581's BOM columns as the dialog last left them (KiCad keeps them in the project file) -- see [`crate::plot_params::Ipc2581Bom`].
    /// Additive: absent reads as none chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipc2581_bom: Option<crate::plot_params::Ipc2581Bom>,
    /// The items of the board file that nothing reads (a text box, a reference image, a target, a table, a board-level property, whatever a newer KiCad adds), each as the file
    /// wrote it on one line: not in the design, not on the canvas, and written back where the board ends, so that the file kicad-cli judges and plots has them. Additive: absent
    /// in an older `design.json` reads as "none". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_items: Vec<String>,
    /// The generators of a kind nothing here reads (KiCad 10's microvia stack, `(generated (type via_stack) ..)`), kept as text like `raw_items` but with their members
    /// by our ids: the file's `(members ..)` names items by the uuids it gave them, which the writer does not write again, so the writer puts in the uuids it wrote
    /// those items as (KiCad's `resolveGroups` drops a generator whose members it cannot find). Additive: absent in an older `design.json` reads as "none".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_generators: Vec<RawGenerator>,
    /// What a via says beyond `Via`'s fields (its type, the unconnected-layer mode, `free`, the zone layer connections, tenting, capping, covering, plugging, filling, its padstack
    /// and teardrop settings, ..), one entry per via that has any, keyed by the via's id -- see [`crate::via_extra`]. Additive: absent in an older `design.json` reads as
    /// "every via is a through via with KiCad's defaults". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub via_extras: Vec<crate::via_extra::ViaExtra>,
    /// The solder-mask openings of the tracks that have one (`(layers "F.Cu" "F.Mask")`, `PCB_TRACK::HasSolderMask`), keyed by the track's id -- see
    /// [`crate::track_mask`]. Additive: absent in an older `design.json` reads as "no track has a mask opening".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub track_masks: Vec<crate::track_mask::TrackMask>,
    /// KiCad 10's copper thieving zones (`ZONE_FILL_MODE::COPPER_THIEVING`, `(fill (mode thieving) .. (thieving (type ..) (size ..) (gap ..) (width ..) (stagger ..)
    /// (orientation ..)))`, file version 20260513): the zone's id and its `(thieving ..)` settings as the file wrote them. Such a zone is written back thieving (and the
    /// board as 20260513, which `parseZONE` asks of it) while its `fill_mode` is `Polygons`; kicad-cli fills it. Additive: absent in an older `design.json` reads as
    /// "no zone is a thieving zone".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zone_thieving: Vec<ZoneThieving>,
    /// The zones whose outline the file drew with arcs (`(pts .. (arc (start ..) (mid ..) (end ..)) ..)`, kept in the zone's `SHAPE_LINE_CHAIN` and written back as arcs by
    /// `format( const ZONE* )`): the `(pts ..)` of each ring as the file had it, written back in place of the flattened points while the zone's outline and holes are
    /// still the ones read ([`ZoneArcs::shape`]). Additive: absent in an older `design.json` reads as "no zone outline has arcs".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zone_arcs: Vec<ZoneArcs>,
    /// A zone's own per-layer settings (`ZONE::LayerProperties`, `(property (layer "F.Cu") (hatch_position (xy ..)))` inside the zone: a hatched fill's offset on that
    /// layer), as the file wrote them, keyed by the zone's id; written back for the layers the zone is still on. Additive: absent in an older `design.json` reads
    /// as "no zone has any".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zone_layer_props: Vec<ZoneThieving>,
    /// The intent (a `ConstraintModel` as YAML) the board's parts, nets, footprints and rules come from when it is not the one `board.json` names: a path relative to the
    /// board's folder. File > Import > Non-KiCad Board File replaces the open board with another one, whose parts are not the intent's (`Cmd::ReplaceBoard`); the other
    /// board's model is a file of its own under `imports/`, named here, so the step is a change of this design and an undo takes the old board back whole. `board::build_model`
    /// starts from it instead of `board.json`'s intent. Additive: absent in an older `design.json` reads as "the intent of `board.json`". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_file: Option<String>,
    /// The files embedded in the board (`BOARD`'s `EMBEDDED_FILES`: Board Setup > Board Data > Embedded Files, `(embedded_files ..)` and `(embedded_fonts ..)` of the `.kicad_pcb`) --
    /// see [`crate::embedded_files`]. The footprints' own lists are [`FootprintExtra::embedded`] and [`crate::fp_edit::FootprintEdit::embedded`]; the board's holds the data of
    /// every file a footprint uses, as KiCad's file does. Additive: absent in an older `design.json` reads as "none". Lives here for the reason `rules` does.
    #[serde(default, skip_serializing_if = "crate::embedded_files::EmbeddedFiles::is_empty")]
    pub embedded: crate::embedded_files::EmbeddedFiles,
}

/// A footprint that lives on the board and nowhere else: what Duplicate and Paste make when they copy a footprint, since the part
/// the footprint stands for has to exist for it to be placed. It plays the role of an intent part for everything downstream --
/// `board::load` adds a [`crate::Part`] named `reference` to the model, joins its pads to the nets in `pad_nets` (a net the board
/// does not have yet is created), and gives its footprint name `definition`'s pads when nothing else resolves that name. The pose
/// is an ordinary `FootprintInstance` in `placement.footprints`; Delete removes the pose and this entry together.
/// One of [`DrawingsSection::net_renames`]: the board's net `from` is called `to` (deleted when `to` is empty).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetRename {
    pub from: String,
    #[serde(default)]
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardPart {
    /// The reference designator, unique among every part of the board.
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The footprint's name ("Lib:Name" or a bare name), as `Part::footprint` carries it.
    pub footprint: String,
    /// The footprint as the copy was made from it: its pads and courtyard, used when the model resolves nothing under `footprint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<LibraryFootprint>,
    /// Pad number -> net name, sorted by pad number. A pad not listed is on no net.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pad_nets: Vec<(String, String)>,
}

/// `PADSTACK`/`PAD` facts for one imported pad that [`crate::Pad`] has no
/// field for. One entry per retained pad, in the same order as the
/// footprint's `pads`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PadMaskInfo {
    /// Every layer named in the pad's `(layers ..)`, wildcards expanded
    /// (`*.Cu` -> every copper layer, `*.Mask` -> `F.Mask`+`B.Mask`).
    #[serde(default)]
    pub layers: Vec<String>,
    /// The layers of the pad besides copper, paste and mask: the silkscreen, fab, courtyard and adhesive layers and the user ones (the
    /// through-hole pads of an older library are on `F.SilkS`, and kicad-cli's silkscreen checks measure them there). Named as for a
    /// top-side footprint, like [`crate::fp_art::FpArt`] (a back-side footprint's `B.SilkS` is `F.SilkS` here), so a footprint that is
    /// flipped takes them to the other side; the writer puts them back into the pad's `(layers ..)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub art_layers: Vec<String>,
    /// `(solder_mask_margin ..)`: the pad's own margin override
    /// (`PADSTACK::SolderMaskMargin`); `None` inherits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub solder_mask_margin: Option<Nm>,
    /// `(solder_paste_margin ..)` and `(solder_paste_margin_ratio ..)`: the pad's own paste margin overrides (`PAD::GetLocalSolderPasteMargin`, `..Ratio`; pre-9.0
    /// files: 0 inherits, `parsePAD`). `None` inherits. The writer gives a library footprint's pad these ([`crate::footprint::LibraryFootprintFacts::pads`]: the board's
    /// footprint is the library's clone); a board file's pad has them in its edit. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub solder_paste_margin: Option<Nm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solder_paste_margin_ratio: Option<f64>,
    /// `(tenting ..)` per outer side (`PADSTACK::*OuterLayers().has_solder_mask`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tent_front: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tent_back: Option<bool>,
    /// `(pintype "..")`, e.g. `"free"` (see `PAD::IsFreePad`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pin_type: String,
    /// The pad's other tokens as the file wrote them, in file order: `(remove_unused_layers ..)`, `(keep_end_layers ..)`, `(zone_layer_connections ..)`, `(teardrops ..)`, `(tenting ..)`,
    /// `(property pad_prop_heatsink)`, `(die_length ..)`, `(padstack ..)`, whatever a newer KiCad adds. What the pad's fields stand for (position, size, shape, drill, layers, net, margins,
    /// clearance, thermal settings, custom primitives, pin function and type) is not in the list. The model does not read them; the writer gives them back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<String>,
    /// `(pinfunction "..")`: the name of the symbol pin the pad is wired to (`PAD::GetPinFunction`), which a netlist update writes on every netted pad of a board made
    /// from a schematic and a rule reads as `A.Pin_Name`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pin_function: String,
    /// The pad's own net (`BOARD_CONNECTED_ITEM::GetNetname`) where another pad of its footprint has its number and is on another net: KiCad keeps a net per `PAD`, the
    /// model one per `REF.NUMBER` (an encoder's two `MP` pads on two `unconnected-..` nets, a test point's two `1` pads). The connectivity and the writer read it
    /// over the number's net (UI-LEFT-2 PP21); `""` is no net. `None` for every other pad. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<String>,
    /// An SMD pad whose `(layers ..)` has no paste layer (a fiducial, a test point, a thermal pad covered by its own paste pads): the writer leaves the paste layer out, as the
    /// pad had it, where an SMD pad otherwise gets its side's paste layer (a stencil aperture of its own).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_paste: bool,
    /// An SMD pad with copper on more than one layer (`(pad "1" smd .. (layers "*.Cu" "*.Paste" "*.Mask"))`, which the PADS importer writes): its copper, paste and mask
    /// layers as the file had them, named as for a top-side footprint like [`Self::art_layers`]. KiCad keeps the pad's layer set as written (`PAD::SetLayerSet`): its DRC
    /// tests the pad on every copper layer of it ("Padstack is questionable") and its connectivity on the front-most (`CN_LIST::Add( PAD* )`: `item->SetLayer(
    /// lmsk.front() )`), and the writer gives the set back where an SMD pad otherwise gets its side's copper, paste and mask. Empty for an SMD pad on one copper layer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub smd_layers: Vec<String>,
    /// The pad is an edge connector pad (`(pad "1" connect ..)`, `PAD_ATTRIB::CONN`): copper on one side, solder mask on both, no paste. The model holds it as an SMD pad; the writer
    /// gives it back its type and its layers, which kicad-cli's padstack check and the mask plot tell from an SMD pad's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub connector: bool,
    /// The paste and mask layers of a through-hole, non-plated or edge connector pad when they are not the `*.Mask` (and no paste) the writer gives such a pad otherwise: a
    /// through-hole pad with paste (`"*.Cu" "*.Paste" "*.Mask"`) or a mask on one side only, an edge connector pad with mask on its own side only. Named as for a top-side
    /// footprint, like [`Self::art_layers`]. KiCad writes the pad's own layer set (`format( const PAD* )`: `formatLayers( aPad->GetLayerSet() )`). `None` is the default set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hole_tech_layers: Option<Vec<String>>,
    /// A pad whose `(layers ..)` has no solder mask layer (copper under the mask, a pad the mask covers): the writer leaves the mask layer out, where a pad otherwise gets its
    /// side's (a through-hole pad both sides').
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_mask: bool,
    /// `(clearance C)` (`PAD::GetLocalClearance`): the pad's own copper clearance, which replaces the net class's and the
    /// zone's for this pad (`DRC_ENGINE::EvalRules`: a local override wins over everything but the board minimum). `None`
    /// inherits the footprint's, then the rules'. Pre-9.0 files: 0 meant "inherit".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub clearance: Option<Nm>,
    /// `(zone_connect N)` (`PAD::GetLocalZoneConnection`): how a zone connects to this pad, overriding the footprint's
    /// and then the zone's own `pad_connection`. `None` is `INHERITED`. Read by the zone filler
    /// (`ZONE_FILLER::knockoutThermalReliefs` -> `DRC_ENGINE::EvalZoneConnection`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_connection: Option<PadConnection>,
    /// `(thermal_gap g)` (`PAD::GetLocalThermalGapOverride`): the pad's own thermal relief gap; `None` inherits the zone's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub thermal_gap: Option<Nm>,
    /// `(thermal_bridge_width w)` (`PAD::GetLocalThermalSpokeWidthOverride`): the pad's own spoke width; `None` inherits the zone's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub thermal_spoke_width: Option<Nm>,
    /// `(thermal_bridge_angle a)` (`PAD::GetThermalSpokeAngle`), millidegrees in KiCad's own sign convention (as in the
    /// file). `None` is the shape's default: 90 degrees for an oval or (rounded) rectangle, 45 for a circle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thermal_spoke_angle_mdeg: Option<Millideg>,
}

/// One placed pad's zone-connection facts, resolved: its own override over its footprint's, then the zone's own
/// `pad_connection` (applied by the filler, `DRC_ENGINE::EvalZoneConnection`). See [`Design::pad_zone_facts`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PadZoneFacts {
    /// The pad's own `(clearance ..)`; `None` inherits the footprint's. See [`PadZoneFacts::clearance`].
    pub pad_clearance: Option<Nm>,
    /// The footprint's `(clearance ..)`.
    pub footprint_clearance: Option<Nm>,
    /// The pad's own `(zone_connect ..)`; `None` inherits.
    pub connection: Option<PadConnection>,
    /// The footprint's `(zone_connect ..)`; `None` inherits (consulted when the pad inherits).
    pub footprint_connection: Option<PadConnection>,
    pub thermal_gap: Option<Nm>,
    pub thermal_spoke_width: Option<Nm>,
    /// Millidegrees, KiCad's sign convention; `None` is the shape's default.
    pub thermal_spoke_angle_mdeg: Option<Millideg>,
}

/// An edit, made on the board, of the zone-connection facts of the pads that carry one pad number in one footprint (a number
/// can be shared by several pads, all of which go on the same pin): every field is the pad's own and `None` inherits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PadZoneOverride {
    pub number: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub clearance: Option<Nm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_connection: Option<PadConnection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub thermal_gap: Option<Nm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub thermal_spoke_width: Option<Nm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thermal_spoke_angle_mdeg: Option<Millideg>,
}

/// The footprint-level facts of a [`FootprintZoneOverrides`]: `FOOTPRINT::SetLocalZoneConnection` and `SetLocalClearance`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintZoneFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_connection: Option<PadConnection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub clearance: Option<Nm>,
}

/// Board-level zone-connection edits of one placed footprint (`Cmd::SetFootprintZoneConnection`, `Cmd::SetPadZoneOverrides`).
/// A footprint with `footprint` set has its footprint-level facts taken from here whole (`None` fields inherit); a pad number
/// listed in `pads` has its facts taken from here whole. Whatever is not listed keeps the imported or published facts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintZoneOverrides {
    /// The footprint instance's reference designator.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footprint: Option<FootprintZoneFacts>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pads: Vec<PadZoneOverride>,
}

impl Design {
    /// The zone-connection facts of pad number `pad_number` (index `pad_idx` of `pad_count`) of placed footprint `fp_id`
    /// whose definition is `footprint_name`, from the first source that has them for that pad: an edit made on the board
    /// ([`DrawingsSection::zone_overrides`]); else the facts the footprint instance carries from a `.kicad_pcb` import
    /// ([`FootprintExtra`], where each board pad holds its own copy, exactly KiCad); else a *published* library footprint of
    /// that name (`Cmd::UpdateFootprintOnBoard`), since the board's pads then come from it.
    pub fn pad_zone_facts(&self, fp_id: &str, footprint_name: &str, pad_idx: usize, pad_count: usize, pad_number: &str) -> PadZoneFacts {
        let dr = self.drawings.as_ref();
        // The pad's own clearance and its footprint's are kept apart until the end (the pad's wins).
        let (mut pad_clearance, mut fp_clearance, mut facts) = (None, None, PadZoneFacts::default());
        // (a record of a footprint made here that holds no zone facts -- only the items Update Footprint on Board put on it, say -- leaves the published library's to apply)
        let own_facts = |e: &&FootprintExtra| e.holds_zone_facts();
        if let Some(extra) = dr.and_then(|d| d.footprint_extras.iter().find(|e| e.id == fp_id)).filter(own_facts) {
            let pad = if extra.pads.len() == pad_count { extra.pads.get(pad_idx) } else { None };
            pad_clearance = pad.and_then(|p| p.clearance);
            fp_clearance = extra.clearance;
            facts = PadZoneFacts {
                pad_clearance: None,
                footprint_clearance: None,
                connection: pad.and_then(|p| p.zone_connection),
                footprint_connection: extra.zone_connection,
                thermal_gap: pad.and_then(|p| p.thermal_gap),
                thermal_spoke_width: pad.and_then(|p| p.thermal_spoke_width),
                thermal_spoke_angle_mdeg: pad.and_then(|p| p.thermal_spoke_angle_mdeg),
            };
        } else if let Some(lib) = self.footprint_library.as_ref().and_then(|l| l.by_name(footprint_name)).filter(|f| f.published) {
            // (a pad taken off the board's footprint is not in `pad_count`: the library's pads are counted from before, `FootprintEdit::removed_pads`)
            let removed = self.footprint_edit(fp_id).map(|e| e.removed_pads.as_slice()).unwrap_or_default();
            let pad = if lib.pads.len() == pad_count + removed.len() { lib.pads.get(crate::fp_edit::base_pad_index(removed, pad_idx)) } else { None };
            pad_clearance = pad.and_then(|p| p.clearance_override);
            facts = PadZoneFacts {
                pad_clearance: None,
                footprint_clearance: None,
                connection: pad.and_then(|p| p.zone_connection),
                footprint_connection: lib.zone_connection,
                thermal_gap: pad.and_then(|p| p.thermal_gap_override),
                thermal_spoke_width: pad.and_then(|p| p.thermal_spoke_width_override),
                thermal_spoke_angle_mdeg: pad.and_then(|p| p.thermal_spoke_angle_mdeg),
            };
        }
        // Edits made on the board replace what they list, whole.
        if let Some(edit) = dr.and_then(|d| d.zone_overrides.iter().find(|e| e.id == fp_id)) {
            if let Some(f) = edit.footprint {
                facts.footprint_connection = f.zone_connection;
                fp_clearance = f.clearance;
            }
            if let Some(p) = edit.pads.iter().find(|p| p.number == pad_number) {
                facts.connection = p.zone_connection;
                facts.thermal_gap = p.thermal_gap;
                facts.thermal_spoke_width = p.thermal_spoke_width;
                facts.thermal_spoke_angle_mdeg = p.thermal_spoke_angle_mdeg;
                pad_clearance = p.clearance;
            }
        }
        facts.pad_clearance = pad_clearance;
        facts.footprint_clearance = fp_clearance;
        facts
    }
}

impl Design {
    /// The zone-connection facts of placed footprint `fp_id` and its pads (`pad_numbers`, in pad order; `footprint_name` is its
    /// definition's name) as the board edit that gives another footprint the same ones, filed under `fp_id`: what a Copy, a Paste
    /// and a Duplicate hand on, since a copy is a new footprint that has no import behind it. `None` when neither the footprint nor
    /// any pad sets anything. See [`Design::pad_zone_facts`].
    pub fn zone_overrides_of(&self, fp_id: &str, footprint_name: &str, pad_numbers: &[&str]) -> Option<FootprintZoneOverrides> {
        let mut edit = FootprintZoneOverrides { id: fp_id.to_string(), ..Default::default() };
        for (i, number) in pad_numbers.iter().enumerate() {
            let f = self.pad_zone_facts(fp_id, footprint_name, i, pad_numbers.len(), number);
            if edit.footprint.is_none() && (f.footprint_clearance.is_some() || f.footprint_connection.is_some()) {
                edit.footprint = Some(FootprintZoneFacts { zone_connection: f.footprint_connection, clearance: f.footprint_clearance });
            }
            let own = PadZoneOverride {
                number: (*number).to_string(),
                clearance: f.pad_clearance,
                zone_connection: f.connection,
                thermal_gap: f.thermal_gap,
                thermal_spoke_width: f.thermal_spoke_width,
                thermal_spoke_angle_mdeg: f.thermal_spoke_angle_mdeg,
            };
            let is_set = own.clearance.is_some() || own.zone_connection.is_some() || own.thermal_gap.is_some() || own.thermal_spoke_width.is_some() || own.thermal_spoke_angle_mdeg.is_some();
            // Pads that share a number share their facts (an edit names the number).
            if is_set && !edit.pads.iter().any(|p| p.number == *number) {
                edit.pads.push(own);
            }
        }
        edit.pads.sort_by(|a, b| a.number.cmp(&b.number));
        (edit.footprint.is_some() || !edit.pads.is_empty()).then_some(edit)
    }
}

impl PadZoneFacts {
    /// `PAD::GetClearanceOverrides`: the pad's own clearance, else its footprint's; `None` when neither sets one.
    pub fn clearance(&self) -> Option<Nm> {
        self.pad_clearance.or(self.footprint_clearance)
    }
}

/// A footprint-owned graphic (or mask-only pad) in board space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintGraphic {
    pub shape: Shape,
    /// `PCB_SHAPE::m_solderMaskMargin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub solder_mask_margin: Option<Nm>,
    /// `Some(number)` when this is really a pad that has no copper layer
    /// (a mask-only aperture pad), which KiCad models as `PCB_PAD_T`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_number: Option<String>,
    /// Net of a mask-only pad (empty = none).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub net: String,
    /// `(pintype ..)` of a mask-only pad.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pin_type: String,
}

/// A non-plated hole whose `(layers ..)` name no copper layer (`issue5990`'s mounting holes and `issue14559`'s plugs are `*.Mask` only): the pad has no copper, but it is a drilled
/// hole that zones and tracks keep clear of on every copper layer (`ZONE_FILLER::knockoutThermalReliefs`: `npthWithHole`). It is in the footprint's frame, as [`crate::Pad`] has it
/// (`at`, `drill` or `drill_slot`, `rot`; `size` is the mask opening, which the mask graphics of [`FootprintExtra::graphics`] keep), so it follows the footprint when it moves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintHole {
    pub pad: crate::footprint::Pad,
    /// The pad's own `(clearance ..)` (`PAD::GetLocalClearance`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub clearance: Option<Nm>,
    /// The hole's `(layers ..)` when it is not `*.Mask` (a mask opening on one side only, `(layers "F.Mask")`, or none, `(layers)`), named as for a top-side footprint like
    /// [`PadMaskInfo::art_layers`]. KiCad writes the pad's own set (`format( const PAD* )`). `None` is `*.Mask`. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layers: Option<Vec<String>>,
    /// The pad's other tokens as the file wrote them, in file order: `(solder_mask_margin ..)`, `(zone_connect ..)`, the paste margins, `(pintype ..)`, whatever a newer KiCad adds
    /// (without the position, size, shape, drill, layers, net, clearance and uuid, which the hole holds or the writer makes). Additive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<String>,
}

/// A pad of a footprint with no copper layer that is not a hole of its own ([`FootprintHole`]): a stencil opening (`(layers "F.Paste")`), a mask aperture, a pad on
/// a technical layer only. KiCad keeps every pad (`PCB_IO_KICAD_SEXPR_PARSER::parsePAD`) and writes it back; the paste plot makes the stencil of them. The model has no
/// copper for it, so it is kept as the file wrote it, its net apart (the file's net code is the file's).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintAuxPad {
    /// The `(pad ...)` as the file had it, without its `(net ..)`.
    pub text: String,
    /// The pad's net, empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub net: String,
}

/// A group inside a footprint ([`FootprintExtra::groups`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintGroup {
    pub name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// Each member by its place: `art:<i>` / `arttext:<i>` (the footprint's i-th graphic / user text, `Footprint::art`), `pad:<number>#<k>` (the k-th pad
    /// with that number), `aperture:<k>` (the k-th pad on no copper: `eda_kicad::aperture_pads::record_aperture_order`), `field:<name>` (Reference, Value or a user
    /// field), `uuid:<u>` (an item the file's text is kept for as it was, a courtyard item),
    /// `group:<i>` (the footprint's i-th group in this list: a group can hold a group, B-9).
    pub members: Vec<String>,
}

/// See [`DrawingsSection::footprint_extras`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintExtra {
    /// The footprint instance's reference designator.
    pub id: String,
    /// The uuid the board file gave the footprint (`uuid`, or the `tstamp` of an older file), written back as it was: a text can name a footprint by it (`${uuid:REFERENCE}`),
    /// and `kicad-cli pcb diff` matches items by it. Absent for a footprint made here, whose uuid is derived from its reference. When two footprints claim one, the first keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    /// Footprint-level `(solder_mask_margin ..)` (`GetLocalSolderMaskMargin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub solder_mask_margin: Option<Nm>,
    /// `(attr .. allow_soldermask_bridges)`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_soldermask_bridges: bool,
    /// `(net_tie_pad_groups "1,2" "3")`, verbatim.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub net_tie_pad_groups: Vec<String>,
    /// `(clearance C)` on the footprint (`FOOTPRINT::GetLocalClearance`): the copper clearance of every pad that does not
    /// set its own. `None` inherits the rules'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub clearance: Option<Nm>,
    /// `(zone_connect N)` on the footprint (`FOOTPRINT::GetLocalZoneConnection`): how zones connect to every pad that
    /// does not set its own. `None` is `INHERITED` (the zone's `pad_connection` applies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_connection: Option<PadConnection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pads: Vec<PadMaskInfo>,
    /// The non-plated holes of the footprint that are on no copper layer ([`FootprintHole`]). Not in `Footprint::pads`: they have no copper to measure, draw or route round.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<FootprintHole>,
    /// The footprint's pads with no copper that are not holes ([`FootprintAuxPad`]), in file order. Written back after the other pads while the part is on the footprint they
    /// were read from ([`Self::source_name`]) and on the side they were read for ([`Self::courtyard_bottom`]), each turned by what the footprint has turned since
    /// ([`Self::aux_pads_rot`]): a pad's `(at x y angle)` is in the footprint's frame, its angle the board's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aux_pads: Vec<FootprintAuxPad>,
    /// The footprint's rotation (`FootprintInstance::rot`) when [`Self::aux_pads`] were read.
    #[serde(default, skip_serializing_if = "is_zero_millideg")]
    pub aux_pads_rot: Millideg,
    /// A footprint on the back read in the library's frame: its pads, art, courtyard, holes and field places as the library footprint has them, the half
    /// turn KiCad's flip puts in a back footprint's orientation (`FOOTPRINT::Flip`) taken off [`FootprintInstance::rot`] -- as a footprint flipped here,
    /// which the writer writes back in KiCad's frame. False for a footprint a reader of before 2026-10-25 read: its geometry is half a turn from the
    /// library's, its orientation the file's, and it is written as it was read. Additive.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub library_frame: bool,
    /// The footprint's Extruded 3D Body as its board file has it (`FOOTPRINT::GetExtrudedBody`, the typed `(model (type extruded) ..)`: [`crate::extruded_body`]), its layer
    /// that of the footprint on the top side. `None` for none (`HasExtrudedBody()` false). The 3D Models tab's own setting is [`crate::fp_edit::FootprintEdit::extruded_body`]. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extruded_body: Option<crate::extruded_body::ExtrudedBody>,
    /// The name the footprint had in the file when it had no library link (`(footprint "D5" ..)`: `LIB_ID::GetLibNickname()` empty, which `LIB_ID::Format` writes as the bare
    /// item name). The writer gives a footprint the `eda` library unless the footprint it writes is this one: a board that came from a KiCad file keeps its footprints as
    /// unlinked as it had them, and kicad-cli's library check (`lib_footprint_issues`) has no `eda` library to report as missing. `None` for a footprint that was linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlinked_name: Option<String>,
    /// The footprint has no courtyard of its own (no item on `F.CrtYd`/`B.CrtYd` in the file): nothing is written for it, where a footprint without one gets the box
    /// `Footprint::courtyard_half` derives from its pads (so the placer has a keep-out to respect). kicad-cli judges what the file says: that box made courtyards of
    /// footprints that had none overlap (`courtyards_overlap`), and `missing_courtyard` could not be reported.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_courtyard: bool,
    /// The footprint's other tokens as the file wrote them, in file order: `(descr ..)`, `(tags ..)`, `(jumper_pad_groups ..)`, `(duplicate_pad_numbers_are_jumpers yes)` (the
    /// pads that share a number are one pad to the connectivity), `autoplace_cost`, and the `Datasheet`, `Description` and `ki_*` properties. The model reads none of them;
    /// the writer gives them back, while the part is on the footprint they were read from ([`Self::source_name`]). The footprint's `(path ..)`, the link to its symbol, is not among
    /// them: the derived schematic's symbols have uuids of their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<String>,
    /// The footprint's own groups (`(group ..)` inside the `(footprint ..)`: `resolveGroups` keeps them, members the footprint's own items), each member named
    /// by its place in the footprint ([`FootprintGroup::members`]); written back while the part is on the footprint they were read from ([`Self::source_name`]).
    /// Additive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<FootprintGroup>,
    /// The courtyard graphics as the file wrote them (`fp_line`, `fp_arc`, `fp_circle`, `fp_rect`, `fp_poly`, `fp_curve` on `F.CrtYd` or `B.CrtYd`), in file order. The checks here
    /// work from the outlines made of them (`Footprint::courtyard_outlines`), but a courtyard of four lines, or a circle, is not one polygon, and a footprint on the board whose
    /// courtyard is no longer the library's does not match the library's copy (`lib_footprint_mismatch`): these are written back, in place of the polygons, while the part is
    /// on the footprint they were read from ([`Self::source_name`]) and on the side they were read for ([`Self::courtyard_bottom`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub courtyard_items: Vec<String>,
    /// The footprint was on the back side when [`Self::courtyard_items`] were read: they are in the file's frame for that side and mean nothing for the other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub courtyard_bottom: bool,
    /// The footprint's name in the file when [`Self::tokens`] and [`Self::courtyard_items`] were read: they describe that footprint and are written only for it (a part exchanged
    /// for another footprint is not described by the old one's text). Empty for a footprint made here.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_name: String,
    /// `(component_classes (class "A") (class "B"))`: the classes the file gives the footprint itself (`FOOTPRINT::GetStaticComponentClass`). A DRC rule reads them as
    /// `A.Component_Class` and `A.hasComponentClass('A')`, together with the classes the project's assignment rules give (`BoardRules::component_classes`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub component_classes: Vec<String>,
    /// `(sheetname ..)` and `(sheetfile ..)`: the schematic sheet the footprint's symbol is on, which a project that makes a class of every sheet reads
    /// (`FOOTPRINT::GetSheetname`). The footprint's `(path ..)`, the link to its symbol, is not kept: the derived schematic has symbols of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheetname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheetfile: Option<String>,
    /// `(units (unit (name "A") (pins "1" "2" ..)) ..)`: the footprint's gates (`FOOTPRINT::GetUnitInfo`), which Swap Gate Nets reads ([`crate::fp_units`]). Empty when the file
    /// gave none: [`crate::fp_units::unit_info`] then asks the symbol.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub units: Vec<crate::fp_units::FootprintUnit>,
    /// The pads with a mask layer and no copper, as mask apertures in board space (`FootprintGraphic::pad_number` is set). A
    /// design imported before footprints had graphics of their own holds the footprint's silk and mask graphics here as well
    /// (`pad_number` is `None`); the importer no longer writes those, they are [`crate::Footprint::art`], and the DRC reads them
    /// only for a footprint that has no art.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphics: Vec<FootprintGraphic>,
    /// Visible footprint texts on silk layers, board space: likewise only in a design imported before footprints had texts of
    /// their own ([`crate::fp_art::FpArt::texts`], and the Reference, Value and user fields of [`crate::fp_edit`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<FootprintText>,
    /// The files the footprint lists as its own (`(embedded_files ..)` inside the `(footprint ..)` of a board): names, types and checksums, the data being the board's
    /// ([`DrawingsSection::embedded`]) -- see [`crate::embedded_files`]. A footprint on a board saved by KiCad names a model it embeds here and in the board's list.
    #[serde(default, skip_serializing_if = "crate::embedded_files::EmbeddedFiles::is_empty")]
    pub embedded: crate::embedded_files::EmbeddedFiles,
    /// The footprint's text boxes, reference images, points and barcodes (`fp_text_box`, `(image ..)`, `(point ..)`, `(barcode ..)` inside the footprint: UI-LEFT P17) and
    /// its dimensions and tables (`(dimension ..)`, `(table ..)`: UI-LEFT PP14), the library footprint's model ([`crate::fp_items::FootprintItems`], those six kinds: a
    /// footprint's zones are the board's zones of `Zone::parent_footprint`, its groups [`Self::groups`]), in the frame of the footprint's pads like its art -- a move, a turn
    /// or a flip of the footprint carries them ([`crate::fp_items_place::placed`]). The footprint's own, as KiCad's footprint owns them: Duplicate, Paste and Create Array copy them with
    /// the footprint, Edit Footprint (Ctrl+E) shows them in its copy and Update Footprint on Board puts the copy's back, and Update and Change Footprint make them the
    /// library footprint's (`ExchangeFootprint` takes them from the new footprint: `eda_ops`' `fp_exchange`). An image's pixels are as the board has them (`FOOTPRINT::Rotate`
    /// and `Flip` turn and mirror them: the browser does it, see [`crate::fp_items_place::ImageXform`]). Written while the part is on the footprint they were read from
    /// ([`Self::source_name`]; a footprint made here keeps the ones the board put on it, [`Self::items_are_for`]). A locked one is among them ([`Self::locked_items`]); a form
    /// the board's reader of its kind refuses stays among [`Self::tokens`]. Additive: an older `design.json` kept them all in [`Self::tokens`].
    #[serde(default, skip_serializing_if = "crate::fp_items::FootprintItems::is_empty")]
    pub items: crate::fp_items::FootprintItems,
    /// The record is the library footprint's, not a board file's (UI-LEFT PP5): what KiCad's footprint holds once it is a clone of the library's (Place Footprint,
    /// Update and Change Footprint, Update PCB from Schematic's exchange, Update Footprint on Board of a footprint made here): its pads' layer sets, die lengths and
    /// properties ([`Self::pads`]), its description, tags, jumper groups, private layers and the items no model holds ([`Self::tokens`], written while the part is on
    /// [`Self::source_name`]), its pads with no copper and its holes, its margins, its 3D body and its items. Its fields are the symbol's and the footprint's edit's,
    /// as a footprint made here has them (`updateFootprintParameters` after the exchange): [`Self::holds_file_form`] is false. Additive.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_library: bool,
    /// The ids of [`Self::items`] that are locked (`(locked yes)`, `BOARD_ITEM::IsLocked` of a footprint's child), written so (UI-LEFT PP14: such an item was kept as
    /// the text of its form). Additive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locked_items: Vec<String>,
    /// Where the footprint was when its zones -- the board's zones whose `Zone::parent_footprint` it is, held in the board's frame as KiCad holds a footprint's
    /// `Zones()` -- were last put where they are ([`crate::fp_items_place::ZonesPose`]). Every command that moves, turns or flips the footprint takes them along
    /// (`FOOTPRINT::Move`, `SetOrientation` and `Flip` pass the transform to each zone): `eda_ops`' `Board::apply` puts them where this pose and the footprint's say
    /// (UI-LEFT PP14). `None`: they are where the footprint's pose is now. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zones_pose: Option<crate::fp_items_place::ZonesPose>,
    /// The uuid each of the footprint's children is written with, by its place (`art:<i>`, `arttext:<i>`, `crtyd:<i>`, `pad:<number>#<k>`, `aperture:<k>`, `field:<name>`,
    /// `item:<id>`, `group:<i>`, as [`FootprintGroup::members`] name them), where it is not the one the writer makes from the place: what Update Footprint on Board
    /// puts back (`FOOTPRINT_EDIT_FRAME::SaveFootprintToBoard`'s `fixUuid`: a child of the editor's copy takes the uuid of the board item it was cloned from,
    /// `m_boardFootprintUuids`; a new one a new uuid). Additive.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub child_uuids: std::collections::BTreeMap<String, String>,
}

impl FootprintExtra {
    /// Whether the record holds what a board file said of the footprint -- its fields and other forms among [`Self::tokens`], written while the part is on
    /// [`Self::source_name`] -- and not only facts the board gave a footprint made here (the items Update Footprint on Board put on it, a mask margin, a uuid an
    /// exchange kept) or a library footprint's ([`Self::from_library`]). The writer takes the fields and the paste margins of a footprint whose record holds none from
    /// the symbol and the footprint's edit, as for one with no record.
    pub fn holds_file_form(&self) -> bool {
        !self.source_name.is_empty() && !self.from_library
    }

    /// Whether the record holds the footprint's zone facts (its pads' facts, its clearance or zone connection, or its file's forms), which `Design::pad_zone_facts`
    /// takes over the library's: not one that only keeps what the board gave a footprint made here (the items Update Footprint on Board put on it, the uuids a flip,
    /// a rename or an exchange kept), which leaves the library's to apply as no record does.
    pub fn holds_zone_facts(&self) -> bool {
        self.holds_file_form() || !self.pads.is_empty() || self.clearance.is_some() || self.zone_connection.is_some()
    }

    /// Whether the record keeps nothing but the uuids of the footprint's children (`child_uuids`: what a flip, a rename or an exchange kept, `crate`-level ops'
    /// `pad_uuids`) and its frame: a footprint made here with such a record is one with no record to everything else.
    pub fn only_keeps_uuids(&self) -> bool {
        FootprintExtra { child_uuids: Default::default(), ..self.clone() } == FootprintExtra { id: self.id.clone(), library_frame: self.library_frame, ..Default::default() }
    }

    /// Whether the record is a board file's: it keeps the uuid the file gave the footprint (an exchange keeps it too) or the file's own forms
    /// ([`Self::holds_file_form`]). A record the board made for a footprint made here (Update Footprint on Board, Update / Change / Place Footprint, a pad
    /// renumber) is not: such a footprint is still the schematic's, its nets named by it and a pin on no net on a net of its own (`unconnected-(..)`).
    pub fn is_board_files(&self) -> bool {
        self.uuid.is_some() || self.holds_file_form()
    }

    /// Whether the item `id` of [`Self::items`] is locked ([`Self::locked_items`]).
    pub fn item_locked(&self, id: &str) -> bool {
        self.locked_items.iter().any(|l| l == id)
    }

    /// Whether [`Self::items`] are the footprint's when the part is on the footprint the board file names `written_name`: the ones read from a file while the part is on
    /// the footprint they were read from, and the ones the board put on a footprint made here whatever it is on.
    pub fn items_are_for(&self, written_name: &str) -> bool {
        !self.holds_file_form() || self.source_name == written_name
    }
}

/// A visible footprint text item (`PCB_FIELD`/`PCB_TEXT` parented to a
/// footprint) on a silkscreen layer, with everything `EDA_TEXT::
/// GetEffectiveTextShape` needs to lay out its stroke-font glyphs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintText {
    /// Shown text, `${REFERENCE}`/`${VALUE}` already resolved.
    pub text: String,
    pub layer: String,
    /// Anchor in board space.
    pub at: Point,
    /// The file's absolute angle, KiCad's sign convention (counter-clockwise
    /// positive), millidegrees.
    pub angle_file_mdeg: i64,
    #[serde(deserialize_with = "crate::units::de")]
    pub size: (Nm, Nm),
    /// `(thickness ..)` as written (0 = unset).
    #[serde(deserialize_with = "crate::units::de")]
    pub thickness: Nm,
    /// `-1` left, `0` centre, `1` right.
    pub halign: i8,
    /// `-1` top, `0` centre, `1` bottom.
    pub valign: i8,
    pub mirror: bool,
    /// `PCB_TEXT::IsKeepUpright` (footprint text default).
    pub keep_upright: bool,
    pub bold: bool,
}

/// See [`DrawingsSection::via_tenting`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViaTenting {
    pub at: Point,
    pub net: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back: Option<bool>,
}

impl DrawingsSection {
    /// Assign a deterministic id to every shape/text/group/dimension
    /// whose `id` is still empty. See [`RoutingSection::assign_missing_ids`]
    /// -- same contract, same reason for a stable per-kind processing order.
    pub fn assign_missing_ids(&mut self) {
        // The hatch of a shape that is gone goes with it, before a shape made now can be given its id (the same geometry makes the same id).
        if !self.board_items.shape_styles.is_empty() {
            let live: std::collections::BTreeSet<String> = self.shapes.iter().map(|s| s.id().to_string()).collect();
            self.board_items.prune_shape_styles(&live);
        }
        let mut existing: std::collections::BTreeSet<String> = self.shapes.iter().map(Shape::id).chain(self.texts.iter().map(|t| t.id.as_str())).chain(self.groups.iter().map(|g| g.id.as_str())).chain(self.dimensions.iter().map(|d| d.id.as_str())).chain(self.tuning_patterns.iter().map(|t| t.id.as_str())).chain(self.barcodes.iter().map(|b| b.id.as_str())).chain(self.board_items.ids()).filter(|s| !s.is_empty()).map(String::from).collect();

        for i in 0..self.tuning_patterns.len() {
            if self.tuning_patterns[i].id.is_empty() {
                let id = next_item_id("tun", &self.tuning_patterns[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.tuning_patterns[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.shapes.len()).collect();
        order.sort_by(|&a, &b| (self.shapes[a].layer(), self.shapes[a].points().first().copied()).cmp(&(self.shapes[b].layer(), self.shapes[b].points().first().copied())));
        for i in order {
            if self.shapes[i].id().is_empty() {
                let id = next_item_id("shp", &self.shapes[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.shapes[i].set_id(id);
            }
        }

        let mut order: Vec<usize> = (0..self.texts.len()).collect();
        order.sort_by(|&a, &b| (&self.texts[a].content, self.texts[a].at).cmp(&(&self.texts[b].content, self.texts[b].at)));
        for i in order {
            if self.texts[i].id.is_empty() {
                let id = next_item_id("txt", &self.texts[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.texts[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.groups.len()).collect();
        order.sort_by(|&a, &b| self.groups[a].id_seed().cmp(&self.groups[b].id_seed()));
        for i in order {
            if self.groups[i].id.is_empty() {
                let id = next_item_id("grp", &self.groups[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.groups[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.dimensions.len()).collect();
        order.sort_by(|&a, &b| (self.dimensions[a].start, self.dimensions[a].end).cmp(&(self.dimensions[b].start, self.dimensions[b].end)));
        for i in order {
            if self.dimensions[i].id.is_empty() {
                let id = next_item_id("dim", &self.dimensions[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.dimensions[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.barcodes.len()).collect();
        order.sort_by(|&a, &b| (&self.barcodes[a].text, self.barcodes[a].at).cmp(&(&self.barcodes[b].text, self.barcodes[b].at)));
        for i in order {
            if self.barcodes[i].id.is_empty() {
                let id = next_item_id("bar", &self.barcodes[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.barcodes[i].id = id;
            }
        }

        self.board_items.assign_missing_ids(&mut existing);
        self.assign_table_ids();
    }
}

// ---------- footprint library (the Footprint Editor's own content) ----------

/// GAPS.md #8's editable footprint library: one entry per footprint name
/// the user has opened in the Footprint Editor. Additive, same convention
/// as every other `Design` section -- a `design.json` written before this
/// editor existed simply has none.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintLibrarySection {
    /// Sorted by `name`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub footprints: Vec<LibraryFootprint>,
    /// The files each footprint embeds (`(embedded_files ..)` of the `.kicad_mod`; Footprint Properties > Embedded Files in the Footprint Editor), by the footprint's
    /// `name` -- see [`crate::embedded_files`]. A footprint with none has no entry. Additive: absent in an older `design.json` reads as "none".
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub embedded: std::collections::BTreeMap<String, crate::embedded_files::EmbeddedFiles>,
    /// The footprints the Footprint Editor holds that were loaded from the board, each linked to the instance it came from (`FOOTPRINT_EDIT_FRAME::LoadFootprintFromBoard`:
    /// a clone with `SetLink( aFootprint->m_Uuid )`, UI-LEFT F3) -- see [`BoardFootprintCopy`]. Not entries of the library: they are not listed, published or saved
    /// into a library; [`FootprintLibrarySection::by_name`] finds them by their key so that every verb of the editor edits one. Additive: absent reads as none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub board_copies: Vec<BoardFootprintCopy>,
    /// The footprints of the libraries of the library tables (`Lib:Name`, never the project library's) that the Footprint Editor deleted or renamed away, whose
    /// file the next Save of their library takes out of the `.pretty` folder (UI-LEFT-2 LL1): `FOOTPRINT_EDIT_FRAME::DeleteFootprintFromLibrary`, and the
    /// footprint `SaveFootprint` deletes when the name it was loaded under changed (`m_footprintNameWhenLoaded`). A name the library holds again (a copy in
    /// `footprints`) is not here. Sorted. Additive: absent reads as none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted: Vec<String>,
}

/// A board footprint the Footprint Editor is editing (`FOOTPRINT_EDIT_FRAME::IsCurrentFPFromBoard`): its `footprint` is keyed by [`BoardFootprintCopy::key_of`] its
/// reference (a name no library footprint can have: `<` and `>` are not legal in one, `LIB_ID::isLegalChar`), `reference` is the instance it is linked to (KiCad's
/// `GetLink()`, the board footprint's uuid; a reference here) and `fpid` the footprint's own `Lib:Name` (`GetFPID()`). "Update Footprint on Board" (Save) puts it back
/// on that instance only (`SaveFootprintToBoard`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardFootprintCopy {
    pub reference: String,
    pub fpid: String,
    pub footprint: LibraryFootprint,
    /// `m_boardFootprintUuids` (`LoadFootprintFromBoard`'s `recordAndUpdateUuid`): the uuid the board item each child of the copy was cloned from is written with, by
    /// the child's id in the copy. Update Footprint on Board gives them back (`SaveFootprintToBoard`'s `fixUuid`). Additive.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub board_uuids: std::collections::BTreeMap<String, String>,
}

impl BoardFootprintCopy {
    /// The key a board copy of the footprint `reference` is edited under.
    pub fn key_of(reference: &str) -> String {
        format!("{BOARD_COPY_PREFIX}{reference}")
    }

    /// The reference a key of [`Self::key_of`] names, if it is one.
    pub fn reference_of_key(key: &str) -> Option<&str> {
        key.strip_prefix(BOARD_COPY_PREFIX)
    }
}

/// See [`BoardFootprintCopy`].
pub const BOARD_COPY_PREFIX: &str = "<board>/";

/// KiCad's `FOOTPRINT_ATTR_T` flags (`pcbnew/footprint.h:83-91`:
/// `FP_THROUGH_HOLE=0x0001, FP_SMD=0x0002, FP_EXCLUDE_FROM_POS_FILES=0x0004,
/// FP_EXCLUDE_FROM_BOM=0x0008, FP_BOARD_ONLY=0x0010, FP_DNP=0x0040`) plus
/// the dialog's two related-but-not-attribute-bit checkboxes
/// (`m_noCourtyards`/`AllowMissingCourtyard`, `m_allowBridges`/
/// `AllowSolderMaskBridges`) -- all on the Footprint Properties dialog's
/// General tab (`dialog_footprint_properties_fp_editor.cpp`). Not mutually
/// exclusive (KiCad itself allows a footprint with neither `smd` nor
/// `through_hole` set -- "Normal", e.g. a pure-mechanical part).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintAttributes {
    #[serde(default)]
    pub smd: bool,
    #[serde(default)]
    pub through_hole: bool,
    #[serde(default)]
    pub exclude_from_bom: bool,
    #[serde(default)]
    pub exclude_from_position_files: bool,
    /// "Board Only" -- not placed from the schematic/BOM at all (a
    /// mechanical-only footprint with no symbol counterpart).
    #[serde(default)]
    pub board_only: bool,
    /// "Do Not Populate" (`FP_DNP`) -- greyed out on the board, excluded
    /// from the BOM/position files regardless of those two flags' own
    /// state.
    #[serde(default)]
    pub dnp: bool,
    /// Suppresses the "missing courtyard" footprint-checker warning for a
    /// footprint that genuinely has none by design.
    #[serde(default)]
    pub allow_missing_courtyard: bool,
    /// Suppresses the "silkscreen clipped by solder mask" warning where
    /// this footprint intentionally overlaps the two.
    #[serde(default)]
    pub allow_soldermask_bridges: bool,
}

fn d_true() -> bool {
    true
}

/// One named field on a footprint (KiCad's `PCB_FIELD`, e.g. a custom
/// "Vendor" or "Datasheet" field beyond the built-in Reference/Value) --
/// `dialog_footprint_properties_fp_editor.cpp`'s Fields grid: its name, its
/// text, whether it is shown and, once it has been placed or read from a
/// file, the layout of its text ([`crate::fp_edit::FieldLayout`]: where, on
/// which layer, how big, how turned) in the footprint's own frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintField {
    pub name: String,
    pub value: String,
    #[serde(default = "d_true")]
    pub visible: bool,
    /// Where the text is and how it is drawn (the layout's own `visible` is this field's `visible`); `None` is what a new field starts from
    /// ([`crate::fp_edit::new_library_field_layout`]: hidden at the origin on the fabrication layer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<crate::fp_edit::FieldLayout>,
}

/// One pad on a [`LibraryFootprint`], in the footprint's own local frame
/// (see that type's doc). Mirrors `crate::footprint::Pad` field-for-field
/// (shape/kind/drill/drill_slot/rot/roundrect_ratio all mean exactly the
/// same thing there) plus what the Pad Properties dialog needs beyond
/// placement geometry: a stable `id` (pad *numbers* are deliberately not
/// unique -- see `crate::footprint::PlacedPad::number`'s own doc -- so
/// addressing one pad for move/edit/delete needs a real id, same reason
/// `Track`/`Via`/`Shape`/`Text` each have one) and per-pad clearance/
/// thermal overrides (`dialog_pad_properties.cpp`'s "Clearance Overrides
/// and Settings" panel; `None` = "use board/zone default", KiCad's own
/// 0-means-inherit convention).
///
/// Deliberately a distinct type from `crate::footprint::Pad` rather than
/// adding `id`/overrides to that one directly: `Pad` is constructed by
/// struct literal (not just `Pad::simple`) in a dozen call sites across
/// `crates/kicad`, `crates/connectivity`, `crates/freeroute`,
/// `crates/interchange` and more -- every one *outside* this task's
/// footprint-editor scope -- and a new required field there would be a
/// breaking change to all of them for a concept (editor identity/
/// overrides) only the editor's own JSON needs. `to_engine_pad`/
/// `from_engine_pad` below are the one seam between the two.
///
/// `shape` is this editor's OWN shape enum ([`LibraryPadShape`]), not
/// `crate::footprint::PadShape` -- it needs two more members (Trapezoid,
/// ChamferedRect, `dialog_pad_properties.cpp`'s shape dropdown) the engine
/// enum doesn't have, for the same "don't touch a type a dozen unrelated
/// call sites construct by struct literal" reason `LibraryPad` itself is
/// a distinct type (see this type's own doc above). `to_engine_pad` maps
/// both of those down to the closest engine shape (documented there).
///
/// `layers` is likewise editor/export-only metadata `crate::footprint::
/// Pad` has no field for at all (the engine infers through-hole-ness from
/// `kind` alone -- see `PlacedPad::through_hole` -- and never needed a
/// real per-pad layer set); this editor keeps it so the Layers tab has
/// something real to show/edit and the derived `.kicad_mod` export (step
/// 6) can write a correct `(layers ...)` line instead of guessing one
/// from `kind`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryPad {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub number: String,
    pub at: Point,
    #[serde(deserialize_with = "crate::units::de")]
    pub size: (Nm, Nm),
    /// `PAD::SetOffset` -- the copper shape's center, relative to `at`
    /// (the pad's drill/anchor position). `{0,0}` for the overwhelming
    /// majority of pads; non-zero mainly shows up on an SMD pad shaped to
    /// land a lead off-center from its footprint-grid position.
    #[serde(default)]
    pub offset: Point,
    #[serde(default)]
    pub shape: LibraryPadShape,
    #[serde(default)]
    pub kind: crate::footprint::PadKind,
    #[serde(default)]
    #[serde(deserialize_with = "crate::units::de")]
    pub drill: Option<Nm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub drill_slot: Option<(Nm, Nm)>,
    #[serde(default)]
    pub rot: Millideg,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roundrect_ratio: Option<f64>,
    /// `PAD::SetTrapezoidDeltaSize` -- (dx, dy), KiCad's own convention of
    /// only ever one axis non-zero (the dialog's axis radio picks which).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub trapezoid_delta: Option<(Nm, Nm)>,
    /// `PAD::SetChamferRectRatio` -- fraction of the shorter side, same
    /// shape as `roundrect_ratio`. Only meaningful for `ChamferedRect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chamfer_ratio: Option<f64>,
    /// `PAD::SetChamferPositions` -- which corners are cut.
    #[serde(default)]
    pub chamfer_corners: ChamferCorners,
    /// A custom pad's anchor, clearance option and primitives (`PAD::GetPrimitives`); `Some` for `LibraryPadShape::Custom`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<crate::footprint::PadCustom>,
    /// KiCad layer names this pad occupies ("F.Cu", "F.Paste", "F.Mask",
    /// "*.Cu", ...) -- see this type's own doc on why the engine's `Pad`
    /// has nothing equivalent. Empty means "not set yet"; the Pad
    /// Properties dialog's layer-preset buttons (SMD/THT/NPTH/connector)
    /// are what normally fill this in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<String>,
    /// `PAD::GetLocalClearance()` -- `None` = inherit the board/footprint default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub clearance_override: Option<Nm>,
    /// `PAD::GetLocalThermalGapOverride()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub thermal_gap_override: Option<Nm>,
    /// `PAD::GetLocalThermalSpokeWidthOverride()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub thermal_spoke_width_override: Option<Nm>,
    /// `PAD::GetLocalZoneConnection()` -- the Pad Properties dialog's "Pad connection" choice; `None` is `INHERITED`
    /// ("From parent footprint").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_connection: Option<PadConnection>,
    /// `PAD::GetThermalSpokeAngle()` -- the dialog's "Spoke angle", millidegrees as in the file; `None` is the shape's
    /// default (90 degrees for an oval or (rounded) rectangle, 45 for a circle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thermal_spoke_angle_mdeg: Option<Millideg>,
    /// `PAD::Padstack()` beyond the pad's own shape: the shapes of its other copper layers (`PADSTACK::MODE`) and what becomes of the layers nothing connects to
    /// (`UNCONNECTED_LAYER_MODE`); the fields above are the front shape. See [`crate::padstack`].
    #[serde(default, skip_serializing_if = "crate::padstack::PadStack::is_default")]
    pub stack: crate::padstack::PadStack,
    /// What the pad's file form says that the editor does not edit (an edge connector pad, the fabrication property, the mask and paste margins, ...), kept for the
    /// writer ([`crate::lib_keep::LibraryPadKeep`]). A copy of the pad (Duplicate, Create Array) has it too, as `FOOTPRINT::DuplicateItem` copies the pad whole.
    #[serde(default, skip_serializing_if = "crate::lib_keep::LibraryPadKeep::is_empty")]
    pub kicad: crate::lib_keep::LibraryPadKeep,
}

/// `PAD_SHAPE` (`pcbnew/padstack.h`) as the Footprint Editor exposes it --
/// see `LibraryPad`'s own doc for why this is a distinct enum from
/// `crate::footprint::PadShape` rather than an extension of it. A custom
/// pad keeps its primitives (`LibraryPad::custom`), so a `.kicad_mod` with
/// one is opened and written back whole; KiCad's Explode/Recombine editing
/// mode for them is a separate subsystem (see PARITY-fpedit.md).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryPadShape {
    Circle,
    #[default]
    Rect,
    Oval,
    RoundRect,
    Trapezoid,
    ChamferedRect,
    /// `PAD_SHAPE::CUSTOM`: an anchor (a circle or a rectangle of `size`) and `LibraryPad::custom`'s primitives.
    Custom,
}

/// `PAD::SetChamferPositions`' four corner flags (`RECT_CHAMFER_TOP_LEFT`
/// etc, `pcbnew/padstack.h`), un-rotated pad-local corners.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChamferCorners {
    #[serde(default)]
    pub top_left: bool,
    #[serde(default)]
    pub top_right: bool,
    #[serde(default)]
    pub bottom_left: bool,
    #[serde(default)]
    pub bottom_right: bool,
}

impl ChamferCorners {
    /// `RECT_CHAMFER_POSITIONS` (`convert_basic_shapes_to_polygon.h`): top left 1, top right 2, bottom left 4, bottom right 8.
    pub fn bits(&self) -> u8 {
        (self.top_left as u8) | (self.top_right as u8) << 1 | (self.bottom_left as u8) << 2 | (self.bottom_right as u8) << 3
    }
    pub fn from_bits(bits: u8) -> Self {
        ChamferCorners { top_left: bits & 1 != 0, top_right: bits & 2 != 0, bottom_left: bits & 4 != 0, bottom_right: bits & 8 != 0 }
    }
    /// `RECT_NO_CHAMFER`.
    pub fn is_none(&self) -> bool {
        self.bits() == 0
    }
    /// The same corners seen in a mirror across the vertical axis (a left-right flip, `PAD::Flip`): left and right swap.
    pub fn mirrored_x(&self) -> Self {
        ChamferCorners { top_left: self.top_right, top_right: self.top_left, bottom_left: self.bottom_right, bottom_right: self.bottom_left }
    }
}

impl LibraryPad {
    fn id_seed(&self) -> String {
        format!("{}|{},{}|{}x{}|{:?}|{:?}", self.number, self.at.x, self.at.y, self.size.0, self.size.1, self.shape, self.kind)
    }

    /// The same pad, as the engine's `crate::footprint::Pad` -- drops
    /// `id`, `layers`, and the override fields (see this type's own doc).
    /// Every shape has its engine twin, so the engine sees the pad's true
    /// copper: a trapezoid with its deltas, a chamfered rectangle with its
    /// ratio and corners, a custom pad with its anchor and primitives.
    pub fn to_engine_pad(&self) -> crate::footprint::Pad {
        use crate::footprint::PadShape as S;
        let shape = match self.shape {
            LibraryPadShape::Circle => S::Circle,
            LibraryPadShape::Rect => S::Rect,
            LibraryPadShape::Oval => S::Oval,
            LibraryPadShape::RoundRect => S::RoundRect,
            LibraryPadShape::Trapezoid => S::Trapezoid,
            LibraryPadShape::ChamferedRect => S::ChamferedRect,
            LibraryPadShape::Custom => S::Custom,
        };
        // A rounded corner ratio belongs to a rounded or chamfered rectangle only.
        let roundrect_ratio = if matches!(shape, S::RoundRect | S::ChamferedRect) { self.roundrect_ratio } else { None };
        let ext = crate::footprint::PadShapeExt {
            offset: (self.offset.x != Nm::ZERO || self.offset.y != Nm::ZERO).then_some((self.offset.x, self.offset.y)),
            trapezoid_delta: if shape == S::Trapezoid { self.trapezoid_delta.filter(|d| *d != (Nm::ZERO, Nm::ZERO)) } else { None },
            chamfer_ratio: if shape == S::ChamferedRect { self.chamfer_ratio } else { None },
            chamfer_corners: if shape == S::ChamferedRect { self.chamfer_corners } else { ChamferCorners::default() },
            custom: if shape == S::Custom { Some(self.custom.clone().unwrap_or_default()) } else { None },
            stack: self.stack.clone(),
        };
        crate::footprint::Pad { opposite_side: self.on_opposite_side(), ext,
            number: self.number.clone(),
            at: (self.at.x, self.at.y),
            size: self.size,
            shape,
            kind: self.kind,
            drill: self.drill,
            drill_slot: self.drill_slot,
            rot: self.rot,
            roundrect_ratio,
        }
    }

    /// The reverse of `to_engine_pad`, for materializing an editable copy
    /// of a resolved `crate::footprint::Footprint` (builtin table, intent-
    /// declared, or a real `.kicad_mod` library file) the first time the
    /// Footprint Editor opens it -- `id` is left empty (the caller backfills
    /// via `LibraryFootprint::assign_missing_ids`) and every editor-only
    /// field (layers, overrides) starts empty/`None`, since the engine's own
    /// `Pad` never had one to read back (the shape's trapezoid, chamfer and
    /// custom fields it has, and they come across whole).
    pub fn from_engine_pad(p: &crate::footprint::Pad) -> Self {
        use crate::footprint::PadShape as S;
        let shape = match p.shape {
            S::Rect => LibraryPadShape::Rect,
            S::RoundRect => LibraryPadShape::RoundRect,
            S::Circle => LibraryPadShape::Circle,
            S::Oval => LibraryPadShape::Oval,
            S::Trapezoid => LibraryPadShape::Trapezoid,
            S::ChamferedRect => LibraryPadShape::ChamferedRect,
            S::Custom => LibraryPadShape::Custom,
        };
        LibraryPad {
            id: String::new(),
            number: p.number.clone(),
            at: Point { x: p.at.0, y: p.at.1 },
            size: p.size,
            offset: p.ext.offset.map(|(x, y)| Point { x, y }).unwrap_or_default(),
            shape,
            kind: p.kind,
            drill: p.drill,
            drill_slot: p.drill_slot,
            rot: p.rot,
            roundrect_ratio: p.roundrect_ratio,
            trapezoid_delta: p.ext.trapezoid_delta,
            chamfer_ratio: p.ext.chamfer_ratio,
            chamfer_corners: p.ext.chamfer_corners,
            custom: p.ext.custom.clone(),
            // (an SMD pad on the other side's copper keeps its side: the back copper, paste and mask, as `PAD::Flip` puts KiCad's SMD pad there)
            layers: if p.opposite_side && p.kind == crate::footprint::PadKind::Smd { ["B.Cu", "B.Paste", "B.Mask"].map(String::from).to_vec() } else { Vec::new() },
            clearance_override: None,
            thermal_gap_override: None,
            thermal_spoke_width_override: None,
            zone_connection: None,
            thermal_spoke_angle_mdeg: None,
            stack: p.ext.stack.clone(),
            kicad: Default::default(),
        }
    }

    /// Whether the pad is an SMD pad on the copper of the other side than its footprint's ([`crate::footprint::Pad::opposite_side`]): in the footprint's own frame
    /// (a top-side footprint), on `B.Cu` and not on `F.Cu` -- as the board's reader tells it (`parse_pad_geometry`; a pad on several copper layers is on the front-most,
    /// `CN_LIST::Add( PAD* )`).
    pub fn on_opposite_side(&self) -> bool {
        let has = |names: &[&str]| self.layers.iter().any(|l| names.contains(&l.as_str()));
        self.kind == crate::footprint::PadKind::Smd && has(&["B.Cu", "*.Cu", "F&B.Cu"]) && !has(&["F.Cu", "*.Cu", "F&B.Cu"])
    }
}

/// `PAD_TOOL::m_editPad` and the `ENTERED` flag of its pad (`pcbnew/tools/pad_tool.cpp`): the pad of a library footprint that is being edited as
/// graphic shapes ("Edit Pad as Graphic Shapes", Ctrl+E) until "Finish Pad Edit" recombines them. While it lasts the pad is its anchor and its
/// basic shapes are free graphics of the footprint on the pad's layer. Part of the footprint, so undo and redo bring the mode back with the pad as
/// `PAD_TOOL::OnUndoRedo` does by looking for the flagged pad. What the explode could not leave as graphics is kept here for the recombine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PadEditMode {
    /// The id of the pad being edited.
    pub pad: String,
    /// The custom pad's zone option (`CUSTOM_SHAPE_ZONE_MODE`), which the pad being its anchor has no place for.
    #[serde(default)]
    pub zone: crate::footprint::CustomZoneMode,
    /// The proxy items of the custom pad (`gr_bbox`, the box the pad number sits in, and `gr_vector`, a thermal spoke template): not copper, so not
    /// graphics to draw; set aside in the footprint's frame (as the explode placed them) and given back to the pad by the recombine.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxies: Vec<crate::footprint::PadPrimitive>,
}

/// A footprint definition as the Footprint Editor shows/edits it --
/// GAPS.md #8's "project footprint library section in the IR". Local
/// frame: nanometres, origin at `anchor` (KiCad's "Place Footprint
/// Anchor" point -- `{0,0}` until that tool moves it), +x right, +y down,
/// un-rotated, always as seen from the top side -- same convention
/// `crate::footprint` already documents for the engine's own `Footprint`/
/// `Pad`, so a `to_engine_footprint`/`from_engine_footprint` round trip
/// never needs an axis flip.
///
/// Reuses `Shape`/`Text` (this module's own board-drawing types) for
/// `graphics`/`texts` rather than inventing parallel footprint-graphic
/// types: the fields (layer/stroke_width/filled/points, or content/at/
/// angle/size/justify/mirror) mean exactly the same thing, just read in
/// this footprint's local frame instead of board space -- `Shape::
/// translate`/`set_layer`/`set_stroke_width`/`set_filled` and each type's
/// own `id`/`set_id` all come along for free.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryFootprint {
    /// "Lib:Name" (opened from a loaded library) or a bare name (authored
    /// from scratch here) -- the same string a `Part::footprint`/
    /// `Part::package` names, and this section's own addressing key (no
    /// separate id: footprint names are already unique the way a
    /// Track/Via/Shape/Text's content never is).
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub keywords: String,
    #[serde(default)]
    pub attributes: FootprintAttributes,
    /// Sorted by `id`.
    #[serde(default)]
    pub pads: Vec<LibraryPad>,
    /// Free-standing graphics (F.SilkS/F.Fab/F.CrtYd/...), sorted by `id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphics: Vec<Shape>,
    /// Sorted by `id`. The footprint's own Reference/Value text fields are
    /// NOT in this list (same split `FootprintField`'s doc notes) -- see
    /// `reference_visible`/`value_visible` below for the little this
    /// editor models of those two.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<Text>,
    /// Extra named fields beyond Reference/Value/Footprint (KiCad's own
    /// built-in three), e.g. a custom "Vendor" or "Datasheet" field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FootprintField>,
    #[serde(default = "d_true")]
    pub reference_visible: bool,
    #[serde(default = "d_true")]
    pub value_visible: bool,
    /// The Reference field's layout, when it was set or read from a file (`(property "Reference" "REF**" (at ..) (layer ..) ..)`); its `text` is the text it shows when that
    /// is not `REF**`. `None` is KiCad's default ([`crate::fp_edit::default_library_reference_layout`]). Its `visible` follows `reference_visible`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<crate::fp_edit::FieldLayout>,
    /// The Value field's layout, likewise; its `text` is the text it shows when that is not the footprint's name. Its `visible` follows `value_visible`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<crate::fp_edit::FieldLayout>,
    /// Courtyard half-extents -- same field/meaning as `crate::footprint::
    /// Footprint::courtyard` (`None` derives one from the pad bbox).
    #[serde(default)]
    #[serde(deserialize_with = "crate::units::de")]
    pub courtyard: Option<(Nm, Nm)>,
    /// `(model "...")` 3D model path -- same field/meaning as
    /// `crate::footprint::Footprint::model`: the first model's path when
    /// [`LibraryFootprint::models3d`] is not empty, else the one model of an
    /// older entry, placed as it comes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Every `(model ...)` of the footprint with the placement KiCad gives it
    /// (offset, scale, rotation, opacity, shown): the Footprint Properties
    /// dialog's 3D Models tab (`PANEL_FP_PROPERTIES_3D_MODEL`,
    /// [`crate::fp_models`]). When it is not empty it is the whole list and
    /// `model` is only its first path; empty, the footprint has `model` alone
    /// (or no model).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models3d: Vec<crate::footprint::Model3d>,
    /// KiCad's footprint anchor (`footprint_editor_control.cpp`'s "Place
    /// Footprint Anchor" tool): the local-frame point every pad/graphic/
    /// text coordinate above is relative to. `{0,0}` (KiCad's
    /// overwhelmingly common case) until that tool moves it.
    #[serde(default)]
    pub anchor: Point,
    /// Whether a board footprint instance naming this footprint should
    /// resolve its pads/courtyard from here (`crate::board::load`'s
    /// overlay onto `ConstraintModel::footprints`, filtered on this flag)
    /// -- KiCad's "Update Footprint from Library", kept an explicit,
    /// user-triggered action rather than instant/automatic propagation:
    /// editing pads here never touches the board on its own; only
    /// `Cmd::UpdateFootprintOnBoard` sets this `true`. Starts `false`, so
    /// opening a real library footprint and nudging a pad can never
    /// change what's already placed without that separate, explicit step.
    #[serde(default)]
    pub published: bool,
    /// `FOOTPRINT::GetLocalZoneConnection()` -- the Footprint Properties dialog's "Zone connection": how a zone connects to
    /// every pad of this footprint that does not set its own. `None` is `INHERITED`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_connection: Option<PadConnection>,
    /// The pad being edited as graphic shapes, if one is (`PAD_TOOL::InPadEditMode`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_edit: Option<PadEditMode>,
    /// The Datasheet field (`FIELD_T::DATASHEET`, the third mandatory row of Footprint Properties' fields grid): its text (`FieldLayout::text`, empty when none) and its
    /// layout. `None` for a footprint that never had one: KiCad gives it a hidden empty one on F.Fab ([`crate::fp_edit::default_library_datasheet_layout`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datasheet: Option<crate::fp_edit::FieldLayout>,
    /// The Description field (`FIELD_T::DESCRIPTION`, the fourth mandatory row), as [`Self::datasheet`]. Not [`Self::description`], which is the library
    /// description, `(descr ..)` (`FOOTPRINT::GetLibDescription`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_field: Option<crate::fp_edit::FieldLayout>,
    /// What the file says that the editor does not edit, kept for the writer ([`crate::lib_keep::LibraryFootprintKeep`]).
    #[serde(default, skip_serializing_if = "crate::lib_keep::LibraryFootprintKeep::is_empty")]
    pub kicad: crate::lib_keep::LibraryFootprintKeep,
    /// The footprint's dimensions, zones, text boxes, points, images, barcodes, tables and groups ([`crate::fp_items`]), in its own frame. Additive: absent in an older
    /// `design.json` reads as "none" (such a footprint kept them as `kicad.tokens`, which the writer still writes back).
    #[serde(default, skip_serializing_if = "crate::fp_items::FootprintItems::is_empty")]
    pub items: crate::fp_items::FootprintItems,
    /// Footprint Properties' Clearance Overrides, Private Layers, Net Ties and jumper groups ([`crate::fp_settings`], UI-LEFT F4). Additive: absent reads as none (an older
    /// `design.json` kept them as `kicad.tokens`, which [`crate::fp_settings::FootprintSettings::absorb_kept`] takes in).
    #[serde(default, skip_serializing_if = "crate::fp_settings::FootprintSettings::is_empty")]
    pub settings: crate::fp_settings::FootprintSettings,
    /// The footprint's Extruded 3D Body (`FOOTPRINT::GetExtrudedBody`, the typed `(model (type extruded) ..)` of its `.kicad_mod`: [`crate::extruded_body`]); `None` for none.
    /// Additive: an older `design.json` kept the typed model among `kicad.tokens`, which the writer still writes back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extruded_body: Option<crate::extruded_body::ExtrudedBody>,
}

impl Default for LibraryFootprint {
    fn default() -> Self {
        LibraryFootprint {
            name: String::new(),
            description: String::new(),
            keywords: String::new(),
            attributes: FootprintAttributes::default(),
            pads: Vec::new(),
            graphics: Vec::new(),
            texts: Vec::new(),
            fields: Vec::new(),
            reference_visible: true,
            value_visible: true,
            reference: None,
            value: None,
            courtyard: None,
            model: None,
            models3d: Vec::new(),
            anchor: Point { x: Nm::ZERO, y: Nm::ZERO },
            published: false,
            zone_connection: None,
            pad_edit: None,
            datasheet: None,
            description_field: None,
            kicad: Default::default(),
            items: Default::default(),
            settings: Default::default(),
            extruded_body: None,
        }
    }
}

impl LibraryFootprint {
    /// A brand-new, empty footprint named `name` -- "New Footprint"
    /// (`footprint_editor_control.cpp`'s `NewFootprint`) before anything
    /// has been drawn in it.
    pub fn new_empty(name: impl Into<String>) -> Self {
        LibraryFootprint { name: name.into(), ..Default::default() }
    }

    /// An editable copy of an already-resolved engine `Footprint`
    /// (builtin table, intent-declared, or a real `.kicad_mod` library
    /// file parsed by `eda_kicad::footprint_lib`) -- what the Footprint
    /// Editor materializes into `FootprintLibrarySection` the first time
    /// an edit touches a footprint that was not already there. Every pad
    /// gets a fresh empty id (backfilled by the caller via
    /// `assign_missing_ids`); attributes/keywords/fields/anchor all start
    /// at their defaults since `crate::footprint::Footprint` has no
    /// concept of any of them yet.
    pub fn from_engine_footprint(fp: &crate::footprint::Footprint) -> Self {
        // The footprint's silkscreen, fab drawings and texts come across as the editor's graphics and texts, with their looks (line styles, hatches, the texts'
        // bold, italic, justification, keep-upright and hidden flag) kept by the ids they are given (UI-LEFT F5).
        let mut out = LibraryFootprint {
            name: fp.name.clone(),
            pads: fp.pads.iter().map(LibraryPad::from_engine_pad).collect(),
            courtyard: fp.courtyard,
            model: fp.model.clone(),
            models3d: fp.models3d.clone(),
            ..Default::default()
        };
        let mut keep = std::mem::take(&mut out.kicad);
        let (graphics, texts) = fp.art.to_library_kept(&mut keep, |graphics, texts| {
            out.graphics = std::mem::take(graphics);
            out.texts = std::mem::take(texts);
            // ids for the graphics and texts only: the pads keep theirs (empty until the editor assigns them)
            let pads = std::mem::take(&mut out.pads);
            out.assign_missing_ids();
            out.pads = pads;
            *graphics = out.graphics.clone();
            *texts = out.texts.clone();
            (out.graphics.iter().map(|g| g.id().to_string()).collect(), out.texts.iter().map(|t| t.id.clone()).collect())
        });
        out.graphics = graphics;
        out.texts = texts;
        out.kicad = keep;
        // what the library footprint said of itself, which the engine's footprint carries ([`crate::footprint::Footprint::library`])
        if let Some(lib) = fp.library.as_deref() {
            out.attributes = lib.attributes.unwrap_or_default();
            out.settings = lib.settings.clone();
            out.zone_connection = lib.zone_connection;
        }
        out
    }

    /// The reverse of `from_engine_footprint`/the basis for exporting a
    /// derived `.kicad_mod` (GAPS.md #8 step 6): this footprint's pads,
    /// courtyard, model and its graphics and texts ([`crate::fp_art`]: the
    /// silkscreen, the fab body and the texts a board shows) as the engine's own
    /// `Footprint` -- fields/attributes stay editor-only (the engine has no use
    /// for a BOM-exclude flag), same split `LibraryPad::to_engine_pad`'s doc
    /// explains. A graphic on the courtyard or the board edge is not art (the
    /// footprint's courtyard is the `courtyard` field).
    pub fn to_engine_footprint(&self) -> crate::footprint::Footprint {
        crate::footprint::Footprint {
            name: self.name.clone(),
            pads: self.pads.iter().map(LibraryPad::to_engine_pad).collect(),
            courtyard: self.courtyard,
            model: self.models3d.first().map(|m| m.path.clone()).or_else(|| self.model.clone()),
            courtyard_outlines: vec![],
            models3d: self.models3d.clone(),
            art: crate::fp_art::FpArt::from_library_kept(&self.graphics, &self.texts, &self.kicad),
            // What the footprint says of itself, which the board's copy of it has (KiCad's board footprint is the library's clone: `BOARD_NETLIST_UPDATER::addNewFootprint`,
            // `PCB_CONTROL::PlaceFootprint`). A footprint drawn here with no courtyard keeps the box the placer derives unless it allows a missing one (a library file's
            // footprint never gets one: `eda_kicad::parse_footprint_file`).
            library: Some(Box::new(crate::footprint::LibraryFootprintFacts {
                attributes: (self.attributes != FootprintAttributes::default()).then_some(self.attributes),
                settings: self.settings.clone(),
                zone_connection: self.zone_connection,
                no_courtyard: self.attributes.allow_missing_courtyard && self.courtyard.is_none() && !self.graphics.iter().any(|g| matches!(g.layer(), "F.CrtYd" | "B.CrtYd")),
                // the pads' layer sets stay what the writer gives each pad's kind, as before
                pads: Vec::new(),
                aperture_pads: Vec::new(),
            })),
        }
    }

    /// Assign a deterministic id to every pad/graphic/text whose `id` is
    /// still empty -- same contract as `RoutingSection`/`DrawingsSection`'s
    /// own `assign_missing_ids` (stable per-kind processing order, `_2`/
    /// `_3`/... suffix on an exact-content duplicate).
    pub fn assign_missing_ids(&mut self) {
        let mut existing: std::collections::BTreeSet<String> = self.pads.iter().map(|p| p.id.clone()).filter(|s| !s.is_empty()).collect();
        existing.extend(self.graphics.iter().map(|g| g.id().to_string()).filter(|s| !s.is_empty()));
        existing.extend(self.texts.iter().map(|t| t.id.clone()).filter(|s| !s.is_empty()));

        let mut order: Vec<usize> = (0..self.pads.len()).collect();
        order.sort_by(|&a, &b| (&self.pads[a].number, self.pads[a].at).cmp(&(&self.pads[b].number, self.pads[b].at)));
        for i in order {
            if self.pads[i].id.is_empty() {
                let id = next_item_id("pad", &self.pads[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.pads[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.graphics.len()).collect();
        order.sort_by(|&a, &b| (self.graphics[a].layer(), self.graphics[a].points().first().copied()).cmp(&(self.graphics[b].layer(), self.graphics[b].points().first().copied())));
        for i in order {
            if self.graphics[i].id().is_empty() {
                let pts: Vec<String> = self.graphics[i].points().iter().map(|p| format!("{},{}", p.x, p.y)).collect();
                let seed = format!("{}|{}", self.graphics[i].layer(), pts.join(";"));
                let id = next_item_id("fpg", &seed, &existing);
                existing.insert(id.clone());
                self.graphics[i].set_id(id);
            }
        }

        let mut order: Vec<usize> = (0..self.texts.len()).collect();
        order.sort_by(|&a, &b| (&self.texts[a].content, self.texts[a].at).cmp(&(&self.texts[b].content, self.texts[b].at)));
        for i in order {
            if self.texts[i].id.is_empty() {
                let seed = format!("{}|{},{}", self.texts[i].content, self.texts[i].at.x, self.texts[i].at.y);
                let id = next_item_id("fpt", &seed, &existing);
                existing.insert(id.clone());
                self.texts[i].id = id;
            }
        }
        // the dimensions, zones, text boxes, ... and the groups ([`crate::fp_items`])
        self.items.assign_missing_ids(&mut existing);
    }

    /// `FOOTPRINT::GetNextPadNumber( aLastPadNumber )` (`footprint.cpp:3357`): the prefix of `last` (`UTIL::GetRefDesPrefix`: its trailing digits and `?` taken off) and
    /// its trailing integer (`GetTrailingInt`), then the first `prefix + n` (`%s%d`) from that integer up that no pad of this footprint has -- `last` itself when it is
    /// free.
    pub fn next_pad_number_after(&self, last: &str) -> String {
        let prefix = last.trim_end_matches(|c: char| c == '?' || c.is_ascii_digit());
        let digit_count = last.chars().rev().take_while(|c| c.is_ascii_digit()).count();
        let mut num: u64 = last[last.len() - digit_count..].parse().unwrap_or(0);
        let used: std::collections::BTreeSet<&str> = self.pads.iter().map(|p| p.number.as_str()).collect();
        while used.contains(format!("{prefix}{num}").as_str()) {
            num += 1;
        }
        format!("{prefix}{num}")
    }

    /// What the pad tool numbers the next pad with on a footprint just loaded: `GetNextPadNumber( m_lastPadNumber )` with the last number `PAD_TOOL::Reset( MODEL_RELOAD )`
    /// gives it, "1" -- the first free number from 1 up.
    pub fn next_pad_number(&self) -> String {
        self.next_pad_number_after("1")
    }
}

impl FootprintLibrarySection {
    /// The library's footprint `name`, or the board copy keyed `name` ([`BoardFootprintCopy::key_of`]).
    pub fn by_name(&self, name: &str) -> Option<&LibraryFootprint> {
        self.footprints.iter().find(|f| f.name == name).or_else(|| self.board_copy(name).map(|c| &c.footprint))
    }
    pub fn by_name_mut(&mut self, name: &str) -> Option<&mut LibraryFootprint> {
        if BoardFootprintCopy::reference_of_key(name).is_some() {
            return self.board_copies.iter_mut().find(|c| c.footprint.name == name).map(|c| &mut c.footprint);
        }
        self.footprints.iter_mut().find(|f| f.name == name)
    }
    /// The board copy keyed `key`.
    pub fn board_copy(&self, key: &str) -> Option<&BoardFootprintCopy> {
        BoardFootprintCopy::reference_of_key(key)?;
        self.board_copies.iter().find(|c| c.footprint.name == key)
    }
    pub fn board_copy_mut(&mut self, key: &str) -> Option<&mut BoardFootprintCopy> {
        BoardFootprintCopy::reference_of_key(key)?;
        self.board_copies.iter_mut().find(|c| c.footprint.name == key)
    }
    pub fn assign_missing_ids(&mut self) {
        for fp in self.footprints.iter_mut().chain(self.board_copies.iter_mut().map(|c| &mut c.footprint)) {
            fp.assign_missing_ids();
        }
    }
}

// ---------- symbol library (the Symbol Editor's own content) ----------
//
// The Symbol Editor tab's editable library content -- same role for
// `crate::symbol::LibSymbol` that `FootprintLibrarySection` above plays for
// `crate::footprint::Footprint`: an *editable*, addressable (every graphic/
// pin has a stable `id`) copy of a symbol, materialized into
// `design.json` the first time it is opened for editing, with its own
// undo domain (`eda_ops::Domain::SymbolEditor`). `crate::symbol::LibSymbol`/
// `SymbolGraphic`/`LibPin` stay exactly as they are -- resolved, read-only
// geometry used by a dozen call sites outside this editor's scope
// (`schematic_json`, ERC, the exporter, the builtin table) -- rather than
// growing an `id`/`body_style` onto them directly, the same reasoning
// `LibraryPad`'s own doc gives for not touching `crate::footprint::Pad`.

/// Sorted by `lib_id`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SymbolLibrarySection {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<LibrarySymbol>,
    /// The files each symbol embeds (`(embedded_files ..)` of the symbol in a `.kicad_sym`), by the symbol's `lib_id` -- see [`crate::embedded_files`]. A symbol with none has no
    /// entry. Additive: absent in an older `design.json` reads as "none".
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub embedded: std::collections::BTreeMap<String, crate::embedded_files::EmbeddedFiles>,
    /// The symbols of the libraries of the library tables (`Lib:Name`, never the project library's) that the Symbol Editor deleted or renamed away, which the
    /// next Save of their library takes out of its file or folder (UI-LEFT-2 LL1): KiCad's `LIB_BUFFER::m_deleted` (`GetDeletedBuffers`, by the original
    /// name, `SYMBOL_LIBRARY_MANAGER::SaveLibrary`) and a renamed buffer's original name (`LIB_BUFFER::SaveBuffer`: "Delete the original symbol if the symbol
    /// name has been changed"). A name the library holds again (a copy in `symbols`) is not here. Sorted. Additive: absent reads as none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted: Vec<String>,
    /// The names a renamed symbol of a library of the tables went by before, oldest first, by its present `lib_id` (UI-LEFT-3 L3-1): what KiCad's buffer
    /// keeps as its original (`SYMBOL_BUFFER::GetOriginal`, whose name `RevertSymbol` goes back to with `UpdateSymbolAfterRename( &original, .. )`, and which
    /// `LIB_BUFFER::SaveBuffer` takes out of the file). The first of them (or the present name) the library's file holds is the one Revert goes back to and
    /// Save derives from (`crates/cli/src/library_buffer.rs`). A Put, a Forget or a Delete of the symbol ends its entry (a new buffer). Additive: absent
    /// reads as none.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub renamed: std::collections::BTreeMap<String, Vec<String>>,
}

impl SymbolLibrarySection {
    pub fn by_lib_id(&self, lib_id: &str) -> Option<&LibrarySymbol> {
        self.symbols.iter().find(|s| s.lib_id == lib_id)
    }
    pub fn by_lib_id_mut(&mut self, lib_id: &str) -> Option<&mut LibrarySymbol> {
        self.symbols.iter_mut().find(|s| s.lib_id == lib_id)
    }
    pub fn assign_missing_ids(&mut self) {
        for s in &mut self.symbols {
            s.assign_missing_ids();
        }
    }
}

/// `FILL_T` as the Shape Properties dialog actually offers it: KiCad's
/// `color`/hatch modes are real file values but not authorable from this
/// editor's own dialog -- the same simplification `crate::symbol::
/// SymbolGraphic`'s single `filled: bool` already makes for every other
/// caller, just with one more usable state (a filled-with-background-color
/// shape, e.g. a DeMorgan box, is common enough in real libraries to be
/// worth the real three-way choice here even though the engine's own type
/// only ever reads it as "filled or not" -- see `to_engine_graphics`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryFill {
    #[default]
    None,
    Outline,
    Background,
    /// `FILL_T::FILLED_WITH_COLOR`, `(fill (type color) (color r g b a))`: what Text Box Properties' "Filled" gives a library text box (`DIALOG_TEXT_PROPERTIES::
    /// TransferDataFromWindow`: `SetFillMode( m_filledCtrl->GetValue() ? FILLED_WITH_COLOR : NO_FILL )`), drawn in the box's own fill colour or, with none,
    /// `LAYER_DEVICE_BACKGROUND`'s (`SCH_PAINTER::getRenderColor`). A shape keeps no colour of its own here, so a shape read with it is filled as with `Background`.
    Color,
}

fn d_body_style_one() -> u32 {
    1
}
fn is_body_style_one(b: &u32) -> bool {
    *b == 1
}
fn d_pin_shape() -> String {
    "line".to_string()
}
fn d_pin_name_offset_mm() -> f64 {
    0.508 // KiCad's own default (20 mil) -- `TEXT_OFFSET_RATIO` applied to the standard 1.27mm pin length.
}

/// One drawn primitive of a [`LibrarySymbol`] -- same shapes/fields as
/// `crate::symbol::SymbolGraphic`, plus a stable `id` (addressing, for
/// move/edit/delete -- see this section's own intro) and `body_style`
/// (KiCad's DeMorgan alternate; `SymbolGraphic` has no such field at all,
/// since no placed-instance renderer in this app resolves one today --
/// see [`LibrarySymbol::to_engine_symbol`]'s own doc on what that means
/// here). `unit`/`body_style` keep `SymbolGraphic`'s own "0 = shared by
/// every unit/style" convention.
///
/// Serialized as a `kind`-tagged object; *read* by the hand-written `Deserialize` below (see
/// [`LibrarySymbolGraphicWire`] for why serde's own tagged-enum reader is not used).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LibrarySymbolGraphic {
    Rectangle {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        #[serde(default)]
        unit: u32,
        #[serde(default = "d_body_style_one", skip_serializing_if = "is_body_style_one")]
        body_style: u32,
        start: crate::symbol::SPoint,
        end: crate::symbol::SPoint,
        stroke_mm: f64,
        #[serde(default)]
        fill: LibraryFill,
    },
    Polyline {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        #[serde(default)]
        unit: u32,
        #[serde(default = "d_body_style_one", skip_serializing_if = "is_body_style_one")]
        body_style: u32,
        pts: Vec<crate::symbol::SPoint>,
        stroke_mm: f64,
        #[serde(default)]
        fill: LibraryFill,
    },
    Circle {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        #[serde(default)]
        unit: u32,
        #[serde(default = "d_body_style_one", skip_serializing_if = "is_body_style_one")]
        body_style: u32,
        center: crate::symbol::SPoint,
        radius_mm: f64,
        stroke_mm: f64,
        #[serde(default)]
        fill: LibraryFill,
    },
    Arc {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        #[serde(default)]
        unit: u32,
        #[serde(default = "d_body_style_one", skip_serializing_if = "is_body_style_one")]
        body_style: u32,
        start: crate::symbol::SPoint,
        mid: crate::symbol::SPoint,
        end: crate::symbol::SPoint,
        stroke_mm: f64,
        #[serde(default)]
        fill: LibraryFill,
    },
    /// `SCH_TEXT` of a library symbol (`(text "text" (at x y angle) (effects (font (size ..) bold italic) (justify ..)))`): the text, its anchor, its angle (0 or 90) and
    /// size, and the looks `DIALOG_TEXT_PROPERTIES` edits -- bold, italic and the justification (centred on both axes unless the file says otherwise, `EDA_TEXT`'s
    /// default). The pen and the hidden flag stay in [`crate::lib_keep::KeptTextStyle`]. A text read before these four were members has them there too; see
    /// [`LibrarySymbol::absorb_kept_text_styles`].
    Text {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        #[serde(default)]
        unit: u32,
        #[serde(default = "d_body_style_one", skip_serializing_if = "is_body_style_one")]
        body_style: u32,
        text: String,
        at: crate::symbol::SPoint,
        #[serde(default)]
        angle_deg: f64,
        size_mm: f64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        bold: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        italic: bool,
        #[serde(default, skip_serializing_if = "is_center_h")]
        h_align: crate::sym_fields::FieldHAlign,
        #[serde(default, skip_serializing_if = "is_center_v")]
        v_align: crate::sym_fields::FieldVAlign,
        /// `SCH_ITEM::IsPrivate` ("Private to Symbol Editor", `(text private ..)`): drawn in the Symbol Editor only (`SCH_PAINTER::draw` returns for it elsewhere).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        private: bool,
        /// `EDA_TEXT::GetFont` (Text Properties' Font, `(font (face ..))`): `None` is the default font; see [`crate::sch_extras::TextStyle::font`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font: Option<String>,
        /// `EDA_TEXT::GetTextColor` (`(font .. (color r g b a))`): `None` is `COLOR4D::UNSPECIFIED`, `LAYER_DEVICE`'s colour.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_color: Option<crate::sch_extras::SchColor>,
    },
    /// `SCH_SHAPE` of `SHAPE_T::BEZIER` in a library symbol, `(bezier (pts (xy start) (xy c1) (xy c2) (xy end)) (stroke ..) (fill ..))`
    /// (`formatBezier`): a cubic curve from `start` to `end` pulled by the two control points, in the symbol's own mm with Y up.
    Bezier {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        #[serde(default)]
        unit: u32,
        #[serde(default = "d_body_style_one", skip_serializing_if = "is_body_style_one")]
        body_style: u32,
        start: crate::symbol::SPoint,
        c1: crate::symbol::SPoint,
        c2: crate::symbol::SPoint,
        end: crate::symbol::SPoint,
        stroke_mm: f64,
        #[serde(default)]
        fill: LibraryFill,
    },
    /// `SCH_TEXTBOX` of a library symbol, `(text_box "text" (at x y angle) (size w h) (margins m m m m) (stroke ...) (fill ...) (effects ...))`: a box with text in it, wrapped to the
    /// box's width. `start` and `end` are two opposite corners of the box (`GetStart()` is where the box was begun), in the symbol's own mm with Y up; `angle_deg` is 0 or 90, the way
    /// the text runs. `margin_mm` is the margin on all four sides (the four margins of the file are read as the greatest of them); 0 says "the default one" -- half the stroke width
    /// and three quarters of the text size, `SCH_TEXTBOX::GetLegacyTextMargin`. A negative `stroke_mm` is no border (`STROKE_PARAMS` width -1); 0 is the default line width.
    TextBox {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        #[serde(default)]
        unit: u32,
        #[serde(default = "d_body_style_one", skip_serializing_if = "is_body_style_one")]
        body_style: u32,
        text: String,
        start: crate::symbol::SPoint,
        end: crate::symbol::SPoint,
        #[serde(default)]
        angle_deg: f64,
        size_mm: f64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        bold: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        italic: bool,
        h_align: crate::sym_fields::FieldHAlign,
        v_align: crate::sym_fields::FieldVAlign,
        #[serde(default, skip_serializing_if = "is_zero_f64")]
        margin_mm: f64,
        stroke_mm: f64,
        #[serde(default)]
        fill: LibraryFill,
        /// `SCH_ITEM::IsPrivate` ("Private to Symbol Editor", `(text_box private ..)`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        private: bool,
        /// The text's font (`(font (face ..))`); `None` is the default one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font: Option<String>,
        /// The text's colour (`EDA_TEXT::GetTextColor`); `None` is `COLOR4D::UNSPECIFIED`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_color: Option<crate::sch_extras::SchColor>,
        /// The border's colour (`STROKE_PARAMS::GetColor`, `(stroke .. (color r g b a))`, Text Box Properties' "Border color"); `None` is `COLOR4D::UNSPECIFIED`, the layer's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_color: Option<crate::sch_extras::SchColor>,
        /// The fill's colour when `fill` is [`LibraryFill::Color`] (`GetFillColor`, "Fill color"); `None` is `COLOR4D::UNSPECIFIED`, written `(color 0 0 0 0)`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill_color: Option<crate::sch_extras::SchColor>,
    },
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

fn is_center_h(a: &crate::sym_fields::FieldHAlign) -> bool {
    *a == crate::sym_fields::FieldHAlign::Center
}

fn is_center_v(a: &crate::sym_fields::FieldVAlign) -> bool {
    *a == crate::sym_fields::FieldVAlign::Center
}

/// `SCH_ITEM::GetMaxError` of an item of a library symbol (no schematic): `ARC_LOW_DEF_MM`, 0.02 mm, the error a bezier is cut into segments at.
pub const SYMBOL_BEZIER_MAX_ERROR_MM: f64 = 0.02;

/// A library bezier as the polyline `EDA_SHAPE::RebuildBezierToSegmentsPointsList( GetMaxError() )` makes of it (`BEZIER_POLY::GetPoly`), in the symbol's mm with Y up:
/// start first, end last, within [`SYMBOL_BEZIER_MAX_ERROR_MM`] of the curve.
pub fn bezier_symbol_points(start: crate::symbol::SPoint, c1: crate::symbol::SPoint, c2: crate::symbol::SPoint, end: crate::symbol::SPoint) -> Vec<crate::symbol::SPoint> {
    let nm = |p: crate::symbol::SPoint| Point { x: Nm::from_mm(p.x), y: Nm::from_mm(p.y) };
    crate::bezier::bezier_polyline(nm(start), nm(c1), nm(c2), nm(end), Nm::from_mm(SYMBOL_BEZIER_MAX_ERROR_MM))
        .into_iter()
        .map(|p| crate::symbol::SPoint { x: crate::units::to_mm(p.x), y: crate::units::to_mm(p.y) })
        .collect()
}

/// The margin of a library text box, in mm: its own when it has one, else the default, `SCH_TEXTBOX::GetLegacyTextMargin` of a box on `LAYER_DEVICE` -- four fifths of the text height,
/// rounded to the schematic's internal unit (0.1 um).
pub fn text_box_margin_mm(size_mm: f64, margin_mm: f64) -> f64 {
    if margin_mm > 0.0 {
        return margin_mm;
    }
    (size_mm * 0.8 * 10_000.0).round() / 10_000.0
}

/// The flat shape `LibrarySymbolGraphic` is read from: the `kind` tag, the fields every kind has, and one optional field for every field some kind
/// has. An internally tagged enum would read the object into serde's buffer first, to find the tag; with `serde_json`'s `arbitrary_precision`
/// feature -- which the `eda` build gets from `starlark` -- a fractional number held in that buffer comes back out as a map, "invalid type:
/// map, expected f64", so a `design.json` with a single graphic in a symbol of its library (all in mm) could not be loaded by the studio or the CLI.
/// Reading typed fields straight off the object has no buffer. The JSON is the same as ever, and a field that does not belong to the `kind`
/// is still refused (`deny_unknown_fields` on the enum did that).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LibrarySymbolGraphicWire {
    kind: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    unit: u32,
    #[serde(default = "d_body_style_one")]
    body_style: u32,
    #[serde(default)]
    fill: Option<LibraryFill>,
    #[serde(default)]
    stroke_mm: Option<f64>,
    #[serde(default)]
    start: Option<crate::symbol::SPoint>,
    #[serde(default)]
    mid: Option<crate::symbol::SPoint>,
    #[serde(default)]
    c1: Option<crate::symbol::SPoint>,
    #[serde(default)]
    c2: Option<crate::symbol::SPoint>,
    #[serde(default)]
    end: Option<crate::symbol::SPoint>,
    #[serde(default)]
    center: Option<crate::symbol::SPoint>,
    #[serde(default)]
    radius_mm: Option<f64>,
    #[serde(default)]
    pts: Option<Vec<crate::symbol::SPoint>>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    at: Option<crate::symbol::SPoint>,
    #[serde(default)]
    angle_deg: Option<f64>,
    #[serde(default)]
    size_mm: Option<f64>,
    #[serde(default)]
    bold: Option<bool>,
    #[serde(default)]
    italic: Option<bool>,
    #[serde(default)]
    h_align: Option<crate::sym_fields::FieldHAlign>,
    #[serde(default)]
    v_align: Option<crate::sym_fields::FieldVAlign>,
    #[serde(default)]
    margin_mm: Option<f64>,
    #[serde(default)]
    private: Option<bool>,
    #[serde(default)]
    font: Option<String>,
    #[serde(default)]
    text_color: Option<crate::sch_extras::SchColor>,
    #[serde(default)]
    stroke_color: Option<crate::sch_extras::SchColor>,
    #[serde(default)]
    fill_color: Option<crate::sch_extras::SchColor>,
}

impl<'de> Deserialize<'de> for LibrarySymbolGraphic {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let w = LibrarySymbolGraphicWire::deserialize(d)?;
        let allowed: &'static [&'static str] = match w.kind.as_str() {
            "rectangle" => &["stroke_mm", "fill", "start", "end"],
            "polyline" => &["stroke_mm", "fill", "pts"],
            "circle" => &["stroke_mm", "fill", "center", "radius_mm"],
            "arc" => &["stroke_mm", "fill", "start", "mid", "end"],
            "text" => &["text", "at", "angle_deg", "size_mm", "bold", "italic", "h_align", "v_align", "private", "font", "text_color"],
            "bezier" => &["stroke_mm", "fill", "start", "c1", "c2", "end"],
            "text_box" => &["text", "start", "end", "angle_deg", "size_mm", "bold", "italic", "h_align", "v_align", "margin_mm", "stroke_mm", "fill", "private", "font", "text_color", "stroke_color", "fill_color"],
            other => return Err(D::Error::unknown_variant(other, &["rectangle", "polyline", "circle", "arc", "text", "text_box", "bezier"])),
        };
        let present = [
            ("stroke_mm", w.stroke_mm.is_some()),
            ("fill", w.fill.is_some()),
            ("start", w.start.is_some()),
            ("mid", w.mid.is_some()),
            ("c1", w.c1.is_some()),
            ("c2", w.c2.is_some()),
            ("end", w.end.is_some()),
            ("center", w.center.is_some()),
            ("radius_mm", w.radius_mm.is_some()),
            ("pts", w.pts.is_some()),
            ("text", w.text.is_some()),
            ("at", w.at.is_some()),
            ("angle_deg", w.angle_deg.is_some()),
            ("size_mm", w.size_mm.is_some()),
            ("bold", w.bold.is_some()),
            ("italic", w.italic.is_some()),
            ("h_align", w.h_align.is_some()),
            ("v_align", w.v_align.is_some()),
            ("margin_mm", w.margin_mm.is_some()),
            ("private", w.private.is_some()),
            ("font", w.font.is_some()),
            ("text_color", w.text_color.is_some()),
            ("stroke_color", w.stroke_color.is_some()),
            ("fill_color", w.fill_color.is_some()),
        ];
        for (name, there) in present {
            if there && !allowed.contains(&name) {
                return Err(D::Error::unknown_field(name, allowed));
            }
        }
        let LibrarySymbolGraphicWire { kind, id, unit, body_style, fill, stroke_mm, start, mid, c1, c2, end, center, radius_mm, pts, text, at, angle_deg, size_mm, bold, italic, h_align, v_align, margin_mm, private, font, text_color, stroke_color, fill_color } = w;
        let private = private.unwrap_or_default();
        let need = |name: &'static str| D::Error::missing_field(name);
        let fill = fill.unwrap_or_default();
        Ok(match kind.as_str() {
            "rectangle" => LibrarySymbolGraphic::Rectangle { id, unit, body_style, start: start.ok_or_else(|| need("start"))?, end: end.ok_or_else(|| need("end"))?, stroke_mm: stroke_mm.ok_or_else(|| need("stroke_mm"))?, fill },
            "polyline" => LibrarySymbolGraphic::Polyline { id, unit, body_style, pts: pts.ok_or_else(|| need("pts"))?, stroke_mm: stroke_mm.ok_or_else(|| need("stroke_mm"))?, fill },
            "circle" => LibrarySymbolGraphic::Circle { id, unit, body_style, center: center.ok_or_else(|| need("center"))?, radius_mm: radius_mm.ok_or_else(|| need("radius_mm"))?, stroke_mm: stroke_mm.ok_or_else(|| need("stroke_mm"))?, fill },
            "arc" => LibrarySymbolGraphic::Arc {
                id,
                unit,
                body_style,
                start: start.ok_or_else(|| need("start"))?,
                mid: mid.ok_or_else(|| need("mid"))?,
                end: end.ok_or_else(|| need("end"))?,
                stroke_mm: stroke_mm.ok_or_else(|| need("stroke_mm"))?,
                fill,
            },
            "text_box" => LibrarySymbolGraphic::TextBox {
                id,
                unit,
                body_style,
                text: text.ok_or_else(|| need("text"))?,
                start: start.ok_or_else(|| need("start"))?,
                end: end.ok_or_else(|| need("end"))?,
                angle_deg: angle_deg.unwrap_or_default(),
                size_mm: size_mm.ok_or_else(|| need("size_mm"))?,
                bold: bold.unwrap_or_default(),
                italic: italic.unwrap_or_default(),
                // a text box starts left and top (`SCH_TEXTBOX::SCH_TEXTBOX`), unlike a field, which is centred
                h_align: h_align.unwrap_or(crate::sym_fields::FieldHAlign::Left),
                v_align: v_align.unwrap_or(crate::sym_fields::FieldVAlign::Top),
                margin_mm: margin_mm.unwrap_or_default(),
                stroke_mm: stroke_mm.ok_or_else(|| need("stroke_mm"))?,
                fill,
                private,
                font,
                text_color,
                stroke_color,
                fill_color,
            },
            "bezier" => LibrarySymbolGraphic::Bezier {
                id,
                unit,
                body_style,
                start: start.ok_or_else(|| need("start"))?,
                c1: c1.ok_or_else(|| need("c1"))?,
                c2: c2.ok_or_else(|| need("c2"))?,
                end: end.ok_or_else(|| need("end"))?,
                stroke_mm: stroke_mm.ok_or_else(|| need("stroke_mm"))?,
                fill,
            },
            _ => LibrarySymbolGraphic::Text {
                id,
                unit,
                body_style,
                text: text.ok_or_else(|| need("text"))?,
                at: at.ok_or_else(|| need("at"))?,
                angle_deg: angle_deg.unwrap_or_default(),
                size_mm: size_mm.ok_or_else(|| need("size_mm"))?,
                bold: bold.unwrap_or_default(),
                italic: italic.unwrap_or_default(),
                h_align: h_align.unwrap_or_default(),
                v_align: v_align.unwrap_or_default(),
                private,
                font,
                text_color,
            },
        })
    }
}

impl LibrarySymbolGraphic {
    pub fn id(&self) -> &str {
        use LibrarySymbolGraphic::*;
        match self {
            Rectangle { id, .. } | Polyline { id, .. } | Circle { id, .. } | Arc { id, .. } | Text { id, .. } | TextBox { id, .. } | Bezier { id, .. } => id,
        }
    }
    pub fn set_id(&mut self, new_id: String) {
        use LibrarySymbolGraphic::*;
        match self {
            Rectangle { id, .. } | Polyline { id, .. } | Circle { id, .. } | Arc { id, .. } | Text { id, .. } | TextBox { id, .. } | Bezier { id, .. } => *id = new_id,
        }
    }
    pub fn unit(&self) -> u32 {
        use LibrarySymbolGraphic::*;
        match self {
            Rectangle { unit, .. } | Polyline { unit, .. } | Circle { unit, .. } | Arc { unit, .. } | Text { unit, .. } | TextBox { unit, .. } | Bezier { unit, .. } => *unit,
        }
    }
    pub fn set_unit(&mut self, new_unit: u32) {
        use LibrarySymbolGraphic::*;
        match self {
            Rectangle { unit, .. } | Polyline { unit, .. } | Circle { unit, .. } | Arc { unit, .. } | Text { unit, .. } | TextBox { unit, .. } | Bezier { unit, .. } => *unit = new_unit,
        }
    }
    pub fn body_style(&self) -> u32 {
        use LibrarySymbolGraphic::*;
        match self {
            Rectangle { body_style, .. } | Polyline { body_style, .. } | Circle { body_style, .. } | Arc { body_style, .. } | Text { body_style, .. } | TextBox { body_style, .. } | Bezier { body_style, .. } => *body_style,
        }
    }
    pub fn set_body_style(&mut self, style: u32) {
        use LibrarySymbolGraphic::*;
        match self {
            Rectangle { body_style, .. } | Polyline { body_style, .. } | Circle { body_style, .. } | Arc { body_style, .. } | Text { body_style, .. } | TextBox { body_style, .. } | Bezier { body_style, .. } => *body_style = style,
        }
    }
    /// Every point this graphic touches, local mm -- for `assign_missing_ids`'s seed and a move/translate.
    pub fn points(&self) -> Vec<crate::symbol::SPoint> {
        use LibrarySymbolGraphic::*;
        match self {
            Rectangle { start, end, .. } => vec![*start, *end],
            Polyline { pts, .. } => pts.clone(),
            Circle { center, .. } => vec![*center],
            Arc { start, mid, end, .. } => vec![*start, *mid, *end],
            Text { at, .. } => vec![*at],
            TextBox { start, end, .. } => vec![*start, *end],
            Bezier { start, c1, c2, end, .. } => vec![*start, *c1, *c2, *end],
        }
    }
    pub fn translate(&mut self, dx_mm: f64, dy_mm: f64) {
        use LibrarySymbolGraphic::*;
        let t = |p: &mut crate::symbol::SPoint| {
            p.x += dx_mm;
            p.y += dy_mm;
        };
        match self {
            Rectangle { start, end, .. } => {
                t(start);
                t(end);
            }
            Polyline { pts, .. } => pts.iter_mut().for_each(t),
            Circle { center, .. } => t(center),
            Arc { start, mid, end, .. } => {
                t(start);
                t(mid);
                t(end);
            }
            Text { at, .. } => t(at),
            TextBox { start, end, .. } => {
                t(start);
                t(end);
            }
            Bezier { start, c1, c2, end, .. } => {
                t(start);
                t(c1);
                t(c2);
                t(end);
            }
        }
    }
    /// The same graphic as `crate::symbol::SymbolGraphic` -- drops `id`
    /// and `body_style` (see this type's own doc; a caller that cares
    /// about body style, i.e. `LibrarySymbol::to_engine_symbol`, filters
    /// by it *before* calling this) and collapses `fill` down to the
    /// engine's own `filled: bool` (`Background`/`Outline` both read as
    /// `true` -- a real difference in real KiCad rendering this port's
    /// engine-side type has never modeled, same approximation
    /// `LibraryPad::to_engine_pad`'s shape collapse already documents).
    /// A text box has no engine counterpart: it comes out as its border and fill (a rectangle); the engine symbol keeps the box itself, its text with it, in
    /// [`crate::symbol::LibConnectivity::text_boxes`] (drawn by a placed symbol as [`crate::sym_textbox`] has it).
    /// `SCH_ITEM::IsPrivate`: a text or text box marked "Private to Symbol Editor". (A shape's private flag is not held here.)
    pub fn is_private(&self) -> bool {
        matches!(self, LibrarySymbolGraphic::Text { private: true, .. } | LibrarySymbolGraphic::TextBox { private: true, .. })
    }

    /// The graphic as a placed symbol draws it. A private item draws nothing there: `SCH_PAINTER::draw( SCH_TEXT / SCH_TEXTBOX )` returns
    /// `if( aText->IsPrivate() && !m_schSettings.m_IsSymbolEditor )`.
    pub fn to_engine_graphics(&self) -> Vec<crate::symbol::SymbolGraphic> {
        use crate::symbol::SymbolGraphic as EG;
        if self.is_private() {
            return Vec::new();
        }
        let filled = |f: LibraryFill| f != LibraryFill::None;
        vec![match self {
            LibrarySymbolGraphic::Rectangle { unit, start, end, stroke_mm, fill, .. } => EG::Rectangle { unit: *unit, start: *start, end: *end, stroke_mm: *stroke_mm, filled: filled(*fill) },
            LibrarySymbolGraphic::Polyline { unit, pts, stroke_mm, fill, .. } => EG::Polyline { unit: *unit, pts: pts.clone(), stroke_mm: *stroke_mm, filled: filled(*fill) },
            LibrarySymbolGraphic::Circle { unit, center, radius_mm, stroke_mm, fill, .. } => EG::Circle { unit: *unit, center: *center, radius_mm: *radius_mm, stroke_mm: *stroke_mm, filled: filled(*fill) },
            LibrarySymbolGraphic::Arc { unit, start, mid, end, stroke_mm, fill, .. } => EG::Arc { unit: *unit, start: *start, mid: *mid, end: *end, stroke_mm: *stroke_mm, filled: filled(*fill) },
            LibrarySymbolGraphic::Text { unit, text, at, angle_deg, size_mm, .. } => EG::Text { unit: *unit, text: text.clone(), at: *at, angle_deg: *angle_deg, size_mm: *size_mm },
            LibrarySymbolGraphic::TextBox { unit, start, end, stroke_mm, fill, .. } => {
                // the border and the fill are the box; no border (a negative width) leaves a filled box its fill alone
                if *stroke_mm < 0.0 && *fill == LibraryFill::None {
                    return Vec::new();
                }
                EG::Rectangle { unit: *unit, start: *start, end: *end, stroke_mm: *stroke_mm, filled: filled(*fill) }
            }
            // The engine's drawing has no curve: a placed symbol draws the bezier as the polyline `BEZIER_POLY::GetPoly` makes of it, at the schematic's
            // `ARC_LOW_DEF` (as the engine's own reader of a library file cuts one, `crate::symbol`).
            LibrarySymbolGraphic::Bezier { unit, start, c1, c2, end, stroke_mm, fill, .. } => EG::Polyline { unit: *unit, pts: bezier_symbol_points(*start, *c1, *c2, *end), stroke_mm: *stroke_mm, filled: filled(*fill) },
        }]
    }
    /// The reverse of `to_engine_graphics`, for materializing an editable
    /// copy of an already-resolved `crate::symbol::LibSymbol` -- `id`
    /// starts empty (backfilled by `assign_missing_ids`), `body_style`
    /// always 1 (the engine type has no alternate-style concept to read
    /// one back from), `fill` is `None`/`Background` (the engine's
    /// `filled` has no "outline-only" state of its own to distinguish --
    /// an edit that re-saves an opened symbol unchanged keeps whichever
    /// of those two this maps to, a real but narrow fidelity gap, see
    /// PARITY-symedit.md).
    pub fn from_engine_graphic(g: &crate::symbol::SymbolGraphic) -> Self {
        use crate::symbol::SymbolGraphic as EG;
        let fill = |f: bool| if f { LibraryFill::Background } else { LibraryFill::None };
        match g {
            EG::Rectangle { unit, start, end, stroke_mm, filled } => LibrarySymbolGraphic::Rectangle { id: String::new(), unit: *unit, body_style: 1, start: *start, end: *end, stroke_mm: *stroke_mm, fill: fill(*filled) },
            EG::Polyline { unit, pts, stroke_mm, filled } => LibrarySymbolGraphic::Polyline { id: String::new(), unit: *unit, body_style: 1, pts: pts.clone(), stroke_mm: *stroke_mm, fill: fill(*filled) },
            EG::Circle { unit, center, radius_mm, stroke_mm, filled } => LibrarySymbolGraphic::Circle { id: String::new(), unit: *unit, body_style: 1, center: *center, radius_mm: *radius_mm, stroke_mm: *stroke_mm, fill: fill(*filled) },
            EG::Arc { unit, start, mid, end, stroke_mm, filled } => LibrarySymbolGraphic::Arc { id: String::new(), unit: *unit, body_style: 1, start: *start, mid: *mid, end: *end, stroke_mm: *stroke_mm, fill: fill(*filled) },
            EG::Text { unit, text, at, angle_deg, size_mm } => LibrarySymbolGraphic::Text {
                id: String::new(),
                unit: *unit,
                body_style: 1,
                text: text.clone(),
                at: *at,
                angle_deg: *angle_deg,
                size_mm: *size_mm,
                bold: false,
                italic: false,
                h_align: Default::default(),
                v_align: Default::default(),
                private: false,
                font: None,
                text_color: None,
            },
        }
    }
}

/// One alternate function of a library symbol's pin (`SCH_PIN::ALT`, `(alternate "name" type shape)`): the name it goes by, the electrical type and the graphic style it
/// takes when a schematic selects it. Same raw-token convention as the pin's own `electrical_type` and `shape`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinAlternate {
    pub name: String,
    pub electrical_type: String,
    #[serde(default = "d_pin_shape")]
    pub shape: String,
}

/// One pin of a [`LibrarySymbol`] -- same fields as `crate::symbol::
/// LibPin`, plus `id` (addressing), `body_style`, and the Pin Properties
/// dialog's own name/number text-size fields (`LibPin` has none of these
/// three -- editor-only metadata, same split `LibraryPad`'s own doc
/// explains for its own overrides).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibrarySymbolPin {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub number: String,
    #[serde(default)]
    pub name: String,
    /// Same raw-string convention as `crate::symbol::LibPin::electrical_type`
    /// (KiCad's own token, not a closed Rust enum) -- see that field's doc.
    pub electrical_type: String,
    #[serde(default = "d_pin_shape")]
    pub shape: String,
    pub at: crate::symbol::SPoint,
    pub angle_deg: f64,
    pub length_mm: f64,
    #[serde(default = "d_unit_one", skip_serializing_if = "is_unit_one")]
    pub unit: u32,
    #[serde(default = "d_body_style_one", skip_serializing_if = "is_body_style_one")]
    pub body_style: u32,
    /// `(hide yes)` -- see `crate::symbol::LibPin`'s own doc (this app's
    /// read-only resolved type has no such field at all; this editor is
    /// the only place it is modeled, same as a footprint pad's clearance
    /// overrides).
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_size_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number_size_mm: Option<f64>,
    /// `SCH_PIN::GetAlternates()`: the pin's alternate functions -- the Pin Properties dialog's "Alternate Assignments". Sorted by name, a name once and not empty
    /// (the file keeps them in a `std::map`, and the dialog says "Alternate pin definitions must have a name."). Not available for a symbol with several body styles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternates: Vec<PinAlternate>,
}

impl LibrarySymbolPin {
    fn id_seed(&self) -> String {
        format!("{}|{}|{:.4},{:.4}", self.unit, self.number, self.at.x, self.at.y)
    }
    /// The same pin as `crate::symbol::LibPin` -- drops `id`/
    /// `body_style`/the text-size overrides (see this type's own doc).
    pub fn to_engine_pin(&self) -> crate::symbol::LibPin {
        crate::symbol::LibPin { number: self.number.clone(), name: self.name.clone(), electrical_type: self.electrical_type.clone(), shape: self.shape.clone(), at: self.at, angle_deg: self.angle_deg, length_mm: self.length_mm, unit: self.unit, hidden: self.hidden }
    }
    /// The reverse of `to_engine_pin` -- `id` empty (backfilled), `body_style`
    /// 1, text sizes at their defaults (the engine type never had
    /// them to read back).
    pub fn from_engine_pin(p: &crate::symbol::LibPin) -> Self {
        LibrarySymbolPin { id: String::new(), number: p.number.clone(), name: p.name.clone(), electrical_type: p.electrical_type.clone(), shape: p.shape.clone(), at: p.at, angle_deg: p.angle_deg, length_mm: p.length_mm, unit: p.unit, body_style: 1, hidden: p.hidden, name_size_mm: None, number_size_mm: None, alternates: Vec::new() }
    }
}

/// A symbol definition as the Symbol Editor shows/edits it -- the Symbol
/// Editor tab's own "project symbol library section in the IR" (see this
/// section's own intro). `lib_id` is both the addressing key (like
/// `LibraryFootprint::name`) and the string a `SymbolInstance`/
/// `PowerSymbol::lib_id` names: `"Lib:Name"` when opened from a real/
/// builtin library or from an already-placed instance, or a bare/`"eda:
/// <ref>"`-prefixed name for one authored from scratch or opened from an
/// instance with no resolvable library symbol (see `Cmd::OpenSymbolForEdit`'s
/// own doc).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibrarySymbol {
    pub lib_id: String,
    /// The library's "Reference" field default ("R", "U", "#PWR", ...).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reference_prefix: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub keywords: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub datasheet: String,
    /// `dialog_lib_symbol_properties.cpp`'s "Define as power symbol".
    #[serde(default)]
    pub power: bool,
    #[serde(default = "d_true")]
    pub in_bom: bool,
    #[serde(default = "d_true")]
    pub on_board: bool,
    #[serde(default)]
    pub pin_numbers_hidden: bool,
    #[serde(default)]
    pub pin_names_hidden: bool,
    #[serde(default = "d_pin_name_offset_mm")]
    pub pin_name_offset_mm: f64,
    /// How many units this symbol declares (an op-amp's 4 gates, say) --
    /// same meaning as `crate::symbol::LibSymbol::unit_count`.
    #[serde(default = "d_unit_one", skip_serializing_if = "is_unit_one")]
    pub unit_count: u32,
    /// KiCad's DeMorgan alternate body style -- whether a second
    /// (`body_style == 2`) set of graphics/pins exists at all. See
    /// `to_engine_symbol`'s own doc for the real, documented gap in how
    /// far this app's placed-instance rendering follows it.
    #[serde(default)]
    pub has_alternate_body_style: bool,
    /// `LIB_SYMBOL::GetBodyStyleNames` (Symbol Properties' "Custom body styles:", `(body_styles "Name" ..)`): the names of a symbol's own body styles, one
    /// per style from 1, when it is not a De Morgan one ([`Self::has_alternate_body_style`] false); empty for a single body style. See [`Self::body_style_count`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub body_style_names: Vec<String>,
    /// `dialog_lib_symbol_properties.cpp`'s Footprint Filters list (glob
    /// patterns a footprint-chooser would narrow to for this symbol) --
    /// stored for round-tripping through `.kicad_sym`; nothing in this
    /// app's own footprint resolution reads it yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub footprint_filters: Vec<String>,
    /// Sorted by `id`.
    #[serde(default)]
    pub graphics: Vec<LibrarySymbolGraphic>,
    /// Sorted by `id`.
    #[serde(default)]
    pub pins: Vec<LibrarySymbolPin>,
    /// Whether a schematic symbol/power-symbol instance naming this
    /// `lib_id` should resolve its graphics/pins from here
    /// (`crate::board::load`'s overlay onto `ConstraintModel::symbols`,
    /// filtered on this flag) -- KiCad's "Update Symbol from Library",
    /// same explicit, user-triggered convention `LibraryFootprint::
    /// published`'s own doc describes. Starts `false`.
    #[serde(default)]
    pub published: bool,
    /// `(extends "Parent")`: the `lib_id` of the symbol this one is derived from (`LIB_SYMBOL::SetParent`), in the same library. A derived symbol keeps no graphics or pins
    /// of its own: [`SymbolLibrarySection::flatten`] gives the symbol with everything it inherits. See [`crate::sym_fields`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extends: Option<String>,
    /// The symbol's properties beyond the text members above: the layout of each field, `Value` and `Footprint`, and the user fields -- see [`crate::sym_fields`]. Empty for
    /// a symbol that was never given one: it has the five mandatory fields at their default places.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<crate::sym_fields::LibrarySymbolField>,
    /// `LIB_SYMBOL::UnitsLocked` (the file's hidden `ki_locked` property, `SaveSymbol`): the units are not interchangeable -- Symbol Properties' "All units are
    /// interchangeable" unchecked on a symbol of several units (`TransferDataFromWindow`: `LockUnits( GetUnitCount() > 1 && !interchangeable )`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub units_locked: bool,
    /// `(power local)` (`LIB_SYMBOL::IsLocalPower`, "Define as local power symbol"): with [`Self::power`], a power symbol whose net is local to its sheet; `(power)` and
    /// `(power global)` are a global one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub power_local: bool,
    /// `(exclude_from_sim yes)` ("Exclude from simulation").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclude_from_sim: bool,
    /// `(in_pos_files no)` ("Exclude from position files").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclude_from_pos_files: bool,
    /// What the file says that the editor does not edit, kept for the writer ([`crate::lib_keep::LibrarySymbolKeep`]).
    #[serde(default, skip_serializing_if = "crate::lib_keep::LibrarySymbolKeep::is_empty")]
    pub kicad: crate::lib_keep::LibrarySymbolKeep,
}

impl Default for LibrarySymbol {
    fn default() -> Self {
        LibrarySymbol {
            lib_id: String::new(),
            reference_prefix: "U".to_string(),
            description: String::new(),
            keywords: String::new(),
            datasheet: String::new(),
            power: false,
            in_bom: true,
            on_board: true,
            pin_numbers_hidden: false,
            pin_names_hidden: false,
            pin_name_offset_mm: d_pin_name_offset_mm(),
            unit_count: 1,
            has_alternate_body_style: false,
            body_style_names: Vec::new(),
            footprint_filters: Vec::new(),
            graphics: Vec::new(),
            pins: Vec::new(),
            published: false,
            extends: None,
            fields: Vec::new(),
            units_locked: false,
            power_local: false,
            exclude_from_sim: false,
            exclude_from_pos_files: false,
            kicad: Default::default(),
        }
    }
}

impl LibrarySymbol {
    /// `LIB_SYMBOL::GetBodyStyleCount`: 2 for a De Morgan symbol, else one per custom name (at least 1).
    pub fn body_style_count(&self) -> u32 {
        if self.has_alternate_body_style {
            2
        } else {
            (self.body_style_names.len() as u32).max(1)
        }
    }

    /// `LIB_SYMBOL::IsMultiBodyStyle`.
    pub fn is_multi_body_style(&self) -> bool {
        self.body_style_count() > 1
    }

    /// `LIB_SYMBOL::GetBodyStyleDescription( aBodyStyle, aLabel = true )`: "Standard" / "Alternate" of a De Morgan symbol, a custom style's name, else "?".
    pub fn body_style_description(&self, body_style: u32) -> String {
        if self.has_alternate_body_style {
            match body_style {
                2 => return "Alternate".to_string(),
                1 => return "Standard".to_string(),
                _ => {}
            }
        } else if self.is_multi_body_style() && body_style >= 1 {
            if let Some(name) = self.body_style_names.get(body_style as usize - 1) {
                return name.clone();
            }
        }
        "?".to_string()
    }

    /// A text's bold, italic and justification are members of [`LibrarySymbolGraphic::Text`] since 2026-11-05 (the Text Properties dialog edits them, Mirror flips the
    /// justification); before, the reader kept them in [`crate::lib_keep::KeptTextStyle`] by the text's id. This moves what a kept style says into its text and leaves
    /// the pen and the hidden flag (and any other `justify` word) where they were. A kept style is the file's own, so it wins over the text's defaults; once moved it is
    /// gone from the kept style, so the text's own looks are the ones that count from then on. Run before an edit of the symbol, before it is written and before it is served.
    /// Idempotent.
    pub fn absorb_kept_text_styles(&mut self) {
        use crate::sym_fields::{FieldHAlign, FieldVAlign};
        if self.kicad.text_styles.is_empty() {
            return;
        }
        for g in &mut self.graphics {
            let LibrarySymbolGraphic::Text { id, bold, italic, h_align, v_align, .. } = g else { continue };
            let Some(style) = self.kicad.text_styles.get_mut(id.as_str()) else { continue };
            *bold |= std::mem::take(&mut style.bold);
            *italic |= std::mem::take(&mut style.italic);
            style.justify.retain(|w| match w.as_str() {
                "left" => {
                    *h_align = FieldHAlign::Left;
                    false
                }
                "right" => {
                    *h_align = FieldHAlign::Right;
                    false
                }
                "top" => {
                    *v_align = FieldVAlign::Top;
                    false
                }
                "bottom" => {
                    *v_align = FieldVAlign::Bottom;
                    false
                }
                _ => true,
            });
        }
        self.kicad.text_styles.retain(|_, t| !t.is_default());
    }

    /// A brand-new, empty symbol named `lib_id` -- KiCad's "New Symbol"
    /// and "Edit Symbol" on an unresolvable name are the same verb here,
    /// same precedent `LibraryFootprint::new_empty`'s own doc explains.
    pub fn new_empty(lib_id: impl Into<String>) -> Self {
        LibrarySymbol { lib_id: lib_id.into(), ..Default::default() }
    }

    /// An editable copy of an already-resolved engine `LibSymbol`
    /// (real library file, builtin table, or an already-placed instance's
    /// own resolution) -- what the Symbol Editor materializes the first
    /// time an edit touches a symbol not already in `SymbolLibrarySection`.
    pub fn from_engine_symbol(sym: &crate::symbol::LibSymbol) -> Self {
        // A symbol with an alternate body: what both bodies draw alike (an item equal in the two) is shared (`body_style` 0, KiCad's `Name_<unit>_0`
        // sub-block), the rest belongs to its own style -- the reverse of what `to_engine_symbol` does.
        let (mut graphics, mut pins): (Vec<LibrarySymbolGraphic>, Vec<LibrarySymbolPin>) = (Vec::new(), Vec::new());
        // (every body of a symbol of custom body styles alike, KiCad 25ec2335: an item every body draws is shared)
        let bodies = sym.all_bodies();
        if bodies.len() < 2 {
            graphics.extend(sym.graphics.iter().map(LibrarySymbolGraphic::from_engine_graphic));
            pins.extend(sym.pins.iter().map(LibrarySymbolPin::from_engine_pin));
        } else {
            for &(style, list, _) in &bodies {
                for g in list {
                    let shared = bodies.iter().all(|(_, other, _)| other.contains(g));
                    if shared && style != 1 {
                        continue;
                    }
                    let mut item = LibrarySymbolGraphic::from_engine_graphic(g);
                    item.set_body_style(if shared { 0 } else { style });
                    graphics.push(item);
                }
            }
            for &(style, _, list) in &bodies {
                for p in list {
                    let shared = bodies.iter().all(|(_, _, other)| other.contains(p));
                    if shared && style != 1 {
                        continue;
                    }
                    let mut item = LibrarySymbolPin::from_engine_pin(p);
                    item.body_style = if shared { 0 } else { style };
                    pins.push(item);
                }
            }
        }
        // each pin's alternate functions (r5 D5-H3), and its text sizes (UI-LEFT-3 S3-22)
        for p in pins.iter_mut() {
            if let Some(alts) = sym.connectivity.pin_alternates.get(&p.number) {
                p.alternates = alts.clone();
            }
            if let Some(&(name, number)) = sym.connectivity.pin_text_sizes.get(&p.number) {
                (p.name_size_mm, p.number_size_mm) = (Some(name), Some(number));
            }
        }
        LibrarySymbol {
            lib_id: sym.lib_id.clone(),
            reference_prefix: sym.reference_prefix.clone(),
            description: sym.description.clone(),
            // (the keywords the engine's symbol keeps, `LibConnectivity::keywords`, which `to_engine_symbol` gives back)
            keywords: sym.connectivity.keywords.clone(),
            datasheet: sym.datasheet.clone(),
            power: sym.power,
            in_bom: sym.in_bom,
            on_board: sym.on_board,
            pin_names_hidden: sym.pin_names_hidden,
            pin_numbers_hidden: sym.pin_numbers_hidden,
            pin_name_offset_mm: sym.pin_name_offset_mm,
            unit_count: sym.unit_count.max(1),
            has_alternate_body_style: sym.alternate.is_some() && sym.connectivity.body_style_names.is_empty(),
            body_style_names: sym.connectivity.body_style_names.clone(),
            exclude_from_pos_files: sym.connectivity.exclude_from_pos_files,
            graphics,
            pins,
            ..Default::default()
        }
    }

    /// The reverse of `from_engine_symbol`, and the basis for both
    /// `board::load`'s publish overlay and the derived `.kicad_sym` export:
    /// this symbol's graphics/pins as the engine's own `LibSymbol`.
    ///
    /// The normal body style is the items of `body_style` 0 (shared) and 1; a symbol that declares an alternate one (`has_alternate_body_style`)
    /// also gets [`crate::symbol::LibSymbol::alternate`], the shared items and those of `body_style` 2, which is what a placed symbol in body style 2
    /// draws and is written with (`LIB_SYMBOL::GetBodyStyleCount`). A symbol that declares none keeps no alternate even if a stray item is of
    /// `body_style` 2: KiCad would not show it either. A symbol of custom body styles (`body_style_names`) has its second style as the alternate and each
    /// further one in [`crate::symbol::LibConnectivity::extra_bodies`] (KiCad 25ec2335: a placed symbol draws any of its `GetBodyStyleCount()` styles), with its names.
    /// A shape marked "Private to Symbol Editor" (`SCH_ITEM::IsPrivate`, kept in [`crate::lib_keep::LibrarySymbolKeep::graphic_looks`]): a placed symbol does not draw it
    /// (`SCH_PAINTER::draw( SCH_SHAPE )` returns `if( aShape->IsPrivate() && !m_schSettings.m_IsSymbolEditor )`). A text's and a text box's own flag is
    /// [`LibrarySymbolGraphic::is_private`].
    pub fn is_private_shape(&self, g: &LibrarySymbolGraphic) -> bool {
        self.kicad.graphic_looks.get(g.id()).is_some_and(|l| l.private)
    }

    pub fn to_engine_symbol(&self) -> crate::symbol::LibSymbol {
        let alternate = self.is_multi_body_style().then(|| {
            Box::new(crate::symbol::AlternateBody::new(
                self.graphics.iter().filter(|g| (g.body_style() == 0 || g.body_style() == 2) && !self.is_private_shape(g)).flat_map(|g| g.to_engine_graphics()).collect(),
                self.pins.iter().filter(|p| p.body_style == 0 || p.body_style == 2).map(|p| p.to_engine_pin()).collect(),
            ))
        });
        crate::symbol::LibSymbol {
            lib_id: self.lib_id.clone(),
            graphics: self.graphics.iter().filter(|g| g.body_style() <= 1 && !self.is_private_shape(g)).flat_map(|g| g.to_engine_graphics()).collect(),
            pins: self.pins.iter().filter(|p| p.body_style <= 1).map(|p| p.to_engine_pin()).collect(),
            power: self.power,
            in_bom: self.in_bom,
            on_board: self.on_board,
            datasheet: self.datasheet.clone(),
            description: self.description.clone(),
            reference_prefix: self.reference_prefix.clone(),
            unit_count: self.unit_count.max(1),
            pin_names_hidden: self.pin_names_hidden,
            pin_numbers_hidden: self.pin_numbers_hidden,
            pin_name_offset_mm: self.pin_name_offset_mm,
            alternate,
            connectivity: crate::symbol::LibConnectivity {
                extra_bodies: if self.is_multi_body_style() {
                    (3..=self.body_style_count())
                        .map(|style| {
                            crate::symbol::AlternateBody::of_style(
                                style,
                                self.graphics.iter().filter(|g| (g.body_style() == 0 || g.body_style() == style) && !self.is_private_shape(g)).flat_map(|g| g.to_engine_graphics()).collect(),
                                self.pins.iter().filter(|p| p.body_style == 0 || p.body_style == style).map(|p| p.to_engine_pin()).collect(),
                            )
                        })
                        .collect()
                } else {
                    Vec::new()
                },
                body_style_names: if self.has_alternate_body_style { Vec::new() } else { self.body_style_names.clone() },
                power_local: self.power && self.power_local,
                duplicate_pin_numbers_are_jumpers: self.kicad.duplicate_pin_numbers_are_jumpers,
                jumper_pin_groups: self.kicad.jumper_pin_groups.clone(),
                pin_alternates: self.pins.iter().filter(|p| !p.alternates.is_empty()).map(|p| (p.number.clone(), p.alternates.clone())).collect(),
                unit_names: self.kicad.unit_names.clone(),
                user_fields: self.fields.iter().filter(|f| !crate::sym_fields::is_mandatory_field(&f.name) && !f.name.starts_with("ki_")).map(|f| (f.name.clone(), f.text.clone())).collect(),
                keywords: self.keywords.clone(),
                value: self.fields.iter().find(|f| f.name == "Value").map(|f| f.text.clone()).unwrap_or_default(),
                footprint: self.fields.iter().find(|f| f.name == "Footprint").map(|f| f.text.clone()).unwrap_or_default(),
                fp_filters: self.footprint_filters.iter().map(|f| f.replace(' ', "{space}")).collect::<Vec<_>>().join(" "),
                // the pins' text sizes where either is not 50 mil, and "Exclude from position files" (UI-LEFT-3 S3-22)
                pin_text_sizes: self
                    .pins
                    .iter()
                    .map(|p| (p.number.clone(), (p.name_size_mm.unwrap_or(1.27), p.number_size_mm.unwrap_or(1.27))))
                    .filter(|(_, (a, b))| (a - 1.27).abs() > 1e-9 || (b - 1.27).abs() > 1e-9)
                    .collect(),
                exclude_from_pos_files: self.exclude_from_pos_files,
                // the text boxes a placed symbol draws (not one private to the Symbol Editor), of the body styles its graphics are taken from, without the editor's
                // ids: the engine symbol of a library's symbol and of the same one opened in the editor have the same boxes
                text_boxes: self
                    .graphics
                    .iter()
                    .filter(|g| matches!(g, LibrarySymbolGraphic::TextBox { .. }) && !g.is_private() && (g.body_style() <= 1 || (self.is_multi_body_style() && g.body_style() <= self.body_style_count())))
                    .map(|g| {
                        let mut g = g.clone();
                        g.set_id(String::new());
                        g
                    })
                    .collect(),
                // the shapes' fills and looks, and the private ones (`LibrarySymbolKeep::graphic_looks`, `stroke_types`), PARITY-sch §87
                shape_looks: self.graphics.iter().filter(|g| g.body_style() <= 1 || (self.is_multi_body_style() && g.body_style() == 2)).filter_map(|g| self.shape_look(g)).collect(),
                // the texts' justification, face, colour, pen and hidden flag (UI-LEFT-3 S3-5), of the body styles its graphics are taken from
                text_looks: self.graphics.iter().filter(|g| g.body_style() <= 1 || (self.is_multi_body_style() && g.body_style() <= self.body_style_count())).filter_map(|g| self.text_look(g)).collect(),
                field_looks: self.kicad.field_looks.clone(),
            },
        }
    }

    /// The look of a shape of the symbol as a placed symbol keeps it ([`crate::symbol::LibConnectivity::shape_looks`]); `None` for a text and a shape of no fill
    /// and no look of its own. A text box's is that of its border and fill (the rectangle [`LibrarySymbolGraphic::to_engine_graphics`] makes of it): its fill, line
    /// style and border and fill colours (UI-LEFT-3 S3-8), which a placed symbol draws the box with (`SCH_PAINTER::draw( SCH_TEXTBOX )`) and the cache writes.
    fn shape_look(&self, g: &LibrarySymbolGraphic) -> Option<crate::symbol::ShapeLook> {
        if let LibrarySymbolGraphic::TextBox { fill, stroke_color, fill_color, .. } = g {
            let graphic = g.to_engine_graphics().into_iter().next()?;
            let looks = crate::lib_keep::KeptGraphicLooks { stroke_color: *stroke_color, fill_color: *fill_color, ..Default::default() };
            return crate::symbol::ShapeLook::of(graphic, 0, *fill, self.kicad.stroke_types.get(g.id()).cloned(), looks);
        }
        let fill = match g {
            LibrarySymbolGraphic::Rectangle { fill, .. } | LibrarySymbolGraphic::Polyline { fill, .. } | LibrarySymbolGraphic::Circle { fill, .. } | LibrarySymbolGraphic::Arc { fill, .. } | LibrarySymbolGraphic::Bezier { fill, .. } => *fill,
            _ => return None,
        };
        let graphic = g.to_engine_graphics().into_iter().next()?;
        let looks = self.kicad.graphic_looks.get(g.id()).cloned().unwrap_or_default();
        let style = if self.is_private_shape(g) { if self.is_multi_body_style() { g.body_style() } else { 0 } } else { 0 };
        crate::symbol::ShapeLook::of(graphic, style, fill, self.kicad.stroke_types.get(g.id()).cloned(), looks)
    }

    /// The look of a text of the symbol as a placed symbol keeps it ([`crate::symbol::LibConnectivity::text_looks`]): its justification, bold, italic, face and
    /// colour, with the pen and the hidden flag the file gave it (`LibrarySymbolKeep::text_styles`); `None` for anything but a text drawn on a sheet and for a
    /// text of no look of its own.
    fn text_look(&self, g: &LibrarySymbolGraphic) -> Option<crate::symbol::TextLook> {
        let LibrarySymbolGraphic::Text { h_align, v_align, bold, italic, font, text_color, private: false, .. } = g else { return None };
        let graphic = g.to_engine_graphics().into_iter().next()?;
        let kept = self.kicad.text_styles.get(g.id());
        crate::symbol::TextLook::of(graphic, *h_align, *v_align, *bold || kept.is_some_and(|k| k.bold), *italic || kept.is_some_and(|k| k.italic), font.clone(), *text_color, kept.and_then(|k| k.thickness_mm), kept.is_some_and(|k| k.hidden))
    }

    /// Assign a deterministic id to every pin/graphic whose `id` is still
    /// empty -- same contract as `FootprintLibrarySection`'s own (stable
    /// per-kind order, content-hash id, `_2`/`_3`... on an exact-content
    /// collision).
    pub fn assign_missing_ids(&mut self) {
        let mut existing: std::collections::BTreeSet<String> = self.pins.iter().map(|p| p.id.clone()).filter(|s| !s.is_empty()).collect();
        existing.extend(self.graphics.iter().map(|g| g.id().to_string()).filter(|s| !s.is_empty()));

        let mut order: Vec<usize> = (0..self.pins.len()).collect();
        order.sort_by(|&a, &b| (self.pins[a].unit, &self.pins[a].number, self.pins[a].at.x, self.pins[a].at.y).partial_cmp(&(self.pins[b].unit, &self.pins[b].number, self.pins[b].at.x, self.pins[b].at.y)).unwrap_or(std::cmp::Ordering::Equal));
        for i in order {
            if self.pins[i].id.is_empty() {
                let id = next_item_id("pin", &self.pins[i].id_seed(), &existing);
                existing.insert(id.clone());
                self.pins[i].id = id;
            }
        }

        let mut order: Vec<usize> = (0..self.graphics.len()).collect();
        order.sort_by(|&a, &b| {
            let ka = (self.graphics[a].unit(), self.graphics[a].body_style(), self.graphics[a].points().first().map(|p| (p.x, p.y)));
            let kb = (self.graphics[b].unit(), self.graphics[b].body_style(), self.graphics[b].points().first().map(|p| (p.x, p.y)));
            ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
        });
        for i in order {
            if self.graphics[i].id().is_empty() {
                let pts: Vec<String> = self.graphics[i].points().iter().map(|p| format!("{:.4},{:.4}", p.x, p.y)).collect();
                let seed = format!("{}|{}|{}", self.graphics[i].unit(), self.graphics[i].body_style(), pts.join(";"));
                let id = next_item_id("sym", &seed, &existing);
                existing.insert(id.clone());
                self.graphics[i].set_id(id);
            }
        }
    }

    /// `FOOTPRINT::GetNextPadNumber`'s pin-number analogue
    /// (`SYMBOL_EDITOR_PIN_TOOL`'s own auto-increment while placing pins
    /// in sequence): split `last` into its non-numeric prefix and
    /// trailing integer, increment until `prefix+integer` collides with
    /// no existing pin number *on any unit* of this symbol (KiCad numbers
    /// pins uniquely across the whole part by default; a deliberately
    /// interchangeable multi-unit symbol that wants the same number
    /// reused per unit is not this function's concern -- the dialog can
    /// still type one by hand).
    pub fn next_pin_number_after(&self, last: &str) -> String {
        let digit_count = last.chars().rev().take_while(|c| c.is_ascii_digit()).count();
        let split_at = last.len() - digit_count;
        let prefix = &last[..split_at];
        let mut num: u64 = last[split_at..].parse().unwrap_or(0);
        let used: std::collections::BTreeSet<&str> = self.pins.iter().map(|p| p.number.as_str()).collect();
        loop {
            num += 1;
            let candidate = format!("{prefix}{num}");
            if !used.contains(candidate.as_str()) {
                return candidate;
            }
        }
    }

    /// `next_pin_number_after`, seeded from this symbol's own
    /// highest-numbered existing pin -- `"1"` for the first pin on a
    /// blank symbol, same convention `next_pad_number`'s own doc explains.
    pub fn next_pin_number(&self) -> String {
        let last = self
            .pins
            .iter()
            .max_by_key(|p| {
                let n = p.number.as_str();
                let digit_count = n.chars().rev().take_while(|c| c.is_ascii_digit()).count();
                n[n.len() - digit_count..].parse::<u64>().unwrap_or(0)
            })
            .map(|p| p.number.as_str())
            .unwrap_or("0");
        self.next_pin_number_after(last)
    }
}

/// Deterministic, dependency-free 64-bit hash (FNV-1a) of a byte string,
/// hex-encoded. Not cryptographic, and deliberately not
/// `std::hash::DefaultHasher`: the standard library does not promise that
/// hasher's algorithm stays the same across releases, and an id that moved
/// because the toolchain changed would break every caller holding one.
/// FNV-1a is a fixed, tiny algorithm we own outright.
fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// A short, stable id (`<prefix>_<12 hex chars>`) from a content hash of
/// `seed`, deduplicated against `existing` by appending `_2`, `_3`, ... when
/// two items hash the same (an exact duplicate, e.g. a hand-add repeated
/// verbatim) -- so ids are always unique within one design, and, given the
/// same seed and the same existing set, always the same.
///
/// Public so a verb that makes several linked items at once (a pasted group and its members, a duplicated footprint and its
/// copper) can name them all before it inserts any.
pub fn next_item_id(prefix: &str, seed: &str, existing: &std::collections::BTreeSet<String>) -> String {
    let base = format!("{prefix}_{}", &fnv1a_hex(seed.as_bytes())[..12]);
    if !existing.contains(&base) {
        return base;
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{base}_{n}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

impl Serialize for Design {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Design::serialize(self, s)
    }
}

/// Reads a design file of any version: one older than [`SCHEMA_VERSION`] (micrometres) has every length multiplied by 1000 as it is read -- each length
/// field reads through `crate::units::de`, which applies the scale `crate::units::read_versioned` sets for the document -- so it is in nanometres, once,
/// and comes back stamped with the current version. Every reader of a design (the board's `design.json`, the `.history` snapshots, a pipeline's output)
/// goes through this, so each file is converted on its own stamp and an undo across the change never mixes units.
impl<'de> crate::units::Versioned<'de> for Design {
    fn derived<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Design::deserialize(d)
    }
}

impl<'de> Deserialize<'de> for Design {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let (mut design, _): (Design, _) = crate::units::read_versioned(d, SCHEMA_VERSION, true)?;
        design.schema = SCHEMA_VERSION;
        // a per-placement reference filed under the immediate placement's id alone (a file written before the whole path was kept)
        crate::sheet_list::migrate_override_paths(&mut design);
        // a pad uuid kept twice (a design an earlier build saved) is given to one footprint now, for good
        design.give_kept_pad_uuids_one_owner();
        Ok(design)
    }
}

impl Design {
    /// Leaves every pad uuid the footprints' records keep (`FootprintExtra::child_uuids`, `pad:<n>#<k>`) kept by one record: the lowest reference's keeps it
    /// (the record the writer gave it to -- possibly of no placed footprint, or of a place its footprint no longer has, when the uuid is written nowhere -- so
    /// the written board does not change) and the other records forget it (their pad is made a uuid from its place, or that place's `:kept-elsewhere:` one, as
    /// the writer already made it). Run as the design is read: a uuid two records keep (a design.json an earlier build saved; its board file wrote it once)
    /// then stays with that footprint, where the writer's choice of the lowest reference would follow a rename or a delete to the other one -- as a uuid KiCad
    /// renews in Repair Board (`BOARD::RepairDuplicateItemUuids`, the earlier in board order -- footprints are written by reference -- keeps it) stays with
    /// its item. A uuid one record keeps at two places is left as it is (a TODO: which is a pad the footprint still has is not known here). Returns how many
    /// were forgotten.
    pub fn give_kept_pad_uuids_one_owner(&mut self) -> usize {
        let Some(d) = self.drawings.as_mut() else { return 0 };
        let mut owner: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        for e in &d.footprint_extras {
            for (_, u) in e.child_uuids.iter().filter(|(p, _)| p.starts_with("pad:")) {
                let o = owner.entry(u.clone()).or_insert_with(|| e.id.clone());
                if e.id < *o {
                    *o = e.id.clone();
                }
            }
        }
        let mut forgotten = 0;
        for e in &mut d.footprint_extras {
            let id = e.id.clone();
            e.child_uuids.retain(|place, u| {
                let keep = !place.starts_with("pad:") || owner.get(u.as_str()).is_none_or(|r| *r == id);
                forgotten += usize::from(!keep);
                keep
            });
        }
        forgotten
    }

    /// Canonical bytes: sorted vectors, then compact JSON. Hash these.
    pub fn canonical_bytes(&self) -> serde_json::Result<Vec<u8>> {
        let mut d = self.clone();
        if let Some(s) = &mut d.schematic {
            s.symbols.sort_by(|a, b| a.id.cmp(&b.id));
            s.wires.sort_by(|a, b| (&a.net, a.pts.first()).cmp(&(&b.net, b.pts.first())));
            s.labels.sort_by(|a, b| (&a.net, a.at).cmp(&(&b.net, b.at)));
            s.power_symbols.sort_by(|a, b| a.id.cmp(&b.id));
            s.no_connects.sort_by(|a, b| a.at.cmp(&b.at));
            s.sheets.sort_by(|a, b| a.name.cmp(&b.name));
            s.extras.canonicalize();
        }
        if let Some(p) = &mut d.placement {
            p.footprints.sort_by(|a, b| a.id.cmp(&b.id));
        }
        if let Some(r) = &mut d.routing {
            r.tracks
                .sort_by(|a, b| (&a.net, &a.layer, a.pts.first()).cmp(&(&b.net, &b.layer, b.pts.first())));
            r.vias.sort_by(|a, b| (&a.net, a.at).cmp(&(&b.net, b.at)));
            r.zones.sort_by(|a, b| (&a.net, &a.layer).cmp(&(&b.net, &b.layer)));
        }
        if let Some(dr) = &mut d.drawings {
            dr.shapes.sort_by(|a, b| a.id().cmp(b.id()));
            dr.texts.sort_by(|a, b| a.id.cmp(&b.id));
            dr.board_items.canonicalize();
        }
        if let Some(lib) = &mut d.footprint_library {
            lib.footprints.sort_by(|a, b| a.name.cmp(&b.name));
            for fp in &mut lib.footprints {
                fp.pads.sort_by(|a, b| a.id.cmp(&b.id));
                fp.graphics.sort_by(|a, b| a.id().cmp(b.id()));
                fp.texts.sort_by(|a, b| a.id.cmp(&b.id));
            }
        }
        serde_json::to_vec(&d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pad uuid two records keep is kept by one after a read: the lowest reference, at every place it keeps it; other uuids and non-pad children untouched.
    #[test]
    fn a_pad_uuid_two_records_keep_is_kept_by_one_footprint_after_a_read() {
        let mut d = sample();
        let extra = |id: &str, kept: &[(&str, &str)]| {
            let mut e = FootprintExtra { id: id.into(), library_frame: true, ..Default::default() };
            for (p, u) in kept {
                e.child_uuids.insert((*p).into(), (*u).into());
            }
            e
        };
        let r2 = extra("R2", &[("pad:1#1", "u-shared"), ("pad:2#1", "u-r2"), ("fp_text:x", "u-shared")]);
        let r1 = extra("R1", &[("pad:2#1", "u-shared"), ("pad:1#1", "u-shared"), ("pad:3#1", "u-r1")]);
        d.drawings.get_or_insert_with(Default::default).footprint_extras = vec![r2, r1];
        let read: Design = serde_json::from_slice(&d.canonical_bytes().unwrap()).unwrap();
        let kept = |id: &str| read.drawings.as_ref().unwrap().footprint_extras.iter().find(|e| e.id == id).unwrap().child_uuids.clone();
        let r1 = kept("R1");
        assert_eq!(r1.get("pad:1#1").map(String::as_str), Some("u-shared"), "R1 keeps it");
        assert_eq!(r1.get("pad:2#1").map(String::as_str), Some("u-shared"), "at both its places: left as it is (a TODO)");
        assert_eq!(r1.get("pad:3#1").map(String::as_str), Some("u-r1"));
        let r2 = kept("R2");
        assert_eq!(r2.get("pad:1#1"), None, "R2 forgets it");
        assert_eq!(r2.get("pad:2#1").map(String::as_str), Some("u-r2"));
        assert_eq!(r2.get("fp_text:x").map(String::as_str), Some("u-shared"), "only pads' uuids are given an owner here");
        let mut again = read.clone();
        assert_eq!(again.give_kept_pad_uuids_one_owner(), 0, "read once is read");
    }

    fn sample() -> Design {
        Design {
            schema: crate::ir::SCHEMA_VERSION,
            provenance: Provenance {
                engine_version: "0.1.0".into(),
                intent_hash: "b3a9".into(),
                seed: 7,
                stage_hashes: vec![],
            },
            schematic: Some(SchematicSection {
                symbols: vec![
                    SymbolInstance { id: "U1".into(), at: Point { x: Nm::new(50_800_000), y: Nm::new(63_500_000) }, rot: 0, mirrored: false, mirror_y: false, lib_id: String::new(), unit: 1, value: String::new(), footprint: String::new(), datasheet: String::new() , dnp: false, exclude_from_bom: false, exclude_from_board: false, exclude_from_sim: false, no_footprint: false },
                    SymbolInstance { id: "C1".into(), at: Point { x: Nm::new(38_100_000), y: Nm::new(63_500_000) }, rot: 90_000, mirrored: false, mirror_y: false, lib_id: String::new(), unit: 1, value: String::new(), footprint: String::new(), datasheet: String::new() , dnp: false, exclude_from_bom: false, exclude_from_board: false, exclude_from_sim: false, no_footprint: false },
                ],
                wires: vec![Wire { id: String::new(), net: "VIN".into(), pins: vec!["U1.3".into(), "C1.1".into()], pts: vec![Point { x: Nm::new(35_000_000), y: Nm::new(60_000_000) }, Point { x: Nm::new(48_000_000), y: Nm::new(60_000_000) }], bus: false }],
                labels: vec![],
                texts: vec![],
                power_symbols: vec![],
                no_connects: vec![],
                bus_entries: vec![],
                erc_exclusions: vec![], erc_pin_map: None, user_fields: Default::default(), field_layout: Default::default(), imported_from_kicad: false,
                title_block: None,
                sheets: vec![],
                instance_overrides: vec![],
                junctions: vec![],
                lines: vec![], extras: Default::default(),
            }),
            nets: None,
            placement: None,
            routing: None,
            drawings: None,
            footprint_library: None,
            sheet_contents: None,
            bus_aliases: vec![], symbol_library: None,
        }
    }

    #[test]
    fn roundtrip() {
        let d = sample();
        let json = serde_json::to_string(&d).unwrap();
        let back: Design = serde_json::from_str(&json).unwrap();
        assert_eq!(back.schematic.as_ref().unwrap().symbols.len(), 2);
    }

    #[test]
    fn canonical_is_order_independent() {
        let d1 = sample();
        let mut d2 = sample();
        d2.schematic.as_mut().unwrap().symbols.reverse();
        assert_eq!(d1.canonical_bytes().unwrap(), d2.canonical_bytes().unwrap());
    }

    #[test]
    fn unknown_fields_rejected() {
        let json = r#"{"schema":1,"provenance":{"engine_version":"0","intent_hash":"x","seed":0},"bogus":1}"#;
        assert!(serde_json::from_str::<Design>(json).is_err());
    }

    #[test]
    fn empty_sections_omitted() {
        let mut d = sample();
        d.schematic = None;
        let json = serde_json::to_string(&d).unwrap();
        assert!(!json.contains("schematic"));
    }

    // -------------------------------------------------------- item ids

    fn track(net: &str, layer: &str, pts: &[(Nm, Nm)]) -> Track {
        Track { id: String::new(), net: net.into(), pins: vec![], layer: layer.into(), width: Nm::new(200_000), pts: pts.iter().map(|&(x, y)| Point { x, y }).collect(), arc_mid_offset: None }
    }
    fn via(net: &str, x: Nm, y: Nm) -> Via {
        Via { id: String::new(), net: net.into(), at: Point { x, y }, drill: Nm::new(300_000), diameter: Nm::new(600_000), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }
    }

    /// A `design.json` written before ids existed: no `id` key on any
    /// track/via. It must still load (old field simply absent, `#[serde(default)]`
    /// fills empty), and a normalization pass must then back-fill ids
    /// deterministically and leave the rest of the document untouched.
    #[test]
    fn an_old_design_without_ids_loads_and_backfills_them() {
        let json = r#"{
            "schema": 1,
            "provenance": {"engine_version": "0", "intent_hash": "x", "seed": 0},
            "routing": {
                "tracks": [{"net": "GND", "layer": "F.Cu", "width": 200, "pts": [{"x": 0, "y": 0}, {"x": 1000, "y": 0}]}],
                "vias": [{"net": "GND", "at": {"x": 500, "y": 500}, "drill": 300, "diameter": 600, "from_layer": "F.Cu", "to_layer": "B.Cu"}],
                "zones": [{"net": "GND", "layer": "B.Cu", "outline": [{"x": 0, "y": 0}, {"x": 1000, "y": 0}, {"x": 1000, "y": 1000}]}]
            }
        }"#;
        let mut d: Design = serde_json::from_str(json).expect("an old design.json with no ids must still parse");
        let rt = d.routing.as_ref().unwrap();
        assert!(rt.tracks[0].id.is_empty());
        assert!(rt.vias[0].id.is_empty());
        assert!(rt.zones[0].id.is_empty());

        d.assign_missing_ids();
        let rt = d.routing.as_ref().unwrap();
        assert!(!rt.tracks[0].id.is_empty());
        assert!(!rt.vias[0].id.is_empty());
        assert!(!rt.zones[0].id.is_empty());
    }

    /// Same routing, assigned twice (independently, e.g. on two different
    /// machines opening the same old file) -> the same ids. And a second
    /// call on an already-assigned design changes nothing, so a load ->
    /// save -> load round trip is stable.
    #[test]
    fn id_assignment_is_deterministic_and_stable_on_resave() {
        let build = || RoutingSection { tracks: vec![track("GND", "F.Cu", &[(Nm::ZERO, Nm::ZERO), (Nm::new(1_000_000), Nm::ZERO)]), track("VCC", "F.Cu", &[(Nm::ZERO, Nm::ZERO), (Nm::ZERO, Nm::new(1_000_000))])], vias: vec![via("GND", Nm::new(500_000), Nm::new(500_000))], zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() };

        let mut a = build();
        a.assign_missing_ids();
        let mut b = build();
        b.assign_missing_ids();
        assert_eq!(a.tracks[0].id, b.tracks[0].id);
        assert_eq!(a.tracks[1].id, b.tracks[1].id);
        assert_eq!(a.vias[0].id, b.vias[0].id);

        let before = a.clone();
        a.assign_missing_ids(); // second pass: must be a no-op
        assert_eq!(a.tracks[0].id, before.tracks[0].id);
        assert_eq!(a.tracks[1].id, before.tracks[1].id);
    }

    /// Ids come from content, not position in the array: reordering the
    /// same tracks must not change which id lands on which track.
    #[test]
    fn ids_do_not_depend_on_array_order() {
        let mut rt1 = RoutingSection { tracks: vec![track("GND", "F.Cu", &[(Nm::ZERO, Nm::ZERO), (Nm::new(1_000_000), Nm::ZERO)]), track("VCC", "F.Cu", &[(Nm::ZERO, Nm::ZERO), (Nm::ZERO, Nm::new(1_000_000))])], vias: vec![], zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() };
        let mut rt2 = RoutingSection { tracks: vec![rt1.tracks[1].clone(), rt1.tracks[0].clone()], vias: vec![], zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() };
        rt1.assign_missing_ids();
        rt2.assign_missing_ids();
        let gnd1 = rt1.tracks.iter().find(|t| t.net == "GND").unwrap();
        let gnd2 = rt2.tracks.iter().find(|t| t.net == "GND").unwrap();
        assert_eq!(gnd1.id, gnd2.id);
    }

    /// Two tracks that happen to be identical (a hand-add repeated
    /// verbatim) must still get two distinct ids.
    #[test]
    fn duplicate_content_gets_distinct_ids() {
        let mut rt = RoutingSection { tracks: vec![track("GND", "F.Cu", &[(Nm::ZERO, Nm::ZERO), (Nm::new(1_000_000), Nm::ZERO)]), track("GND", "F.Cu", &[(Nm::ZERO, Nm::ZERO), (Nm::new(1_000_000), Nm::ZERO)])], vias: vec![], zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() };
        rt.assign_missing_ids();
        assert_ne!(rt.tracks[0].id, rt.tracks[1].id);
    }

    /// `SetTrackWidth`-style edits (anything that changes `width` but not
    /// `net`/`layer`/`pts`) must not change the id that was already
    /// assigned -- callers (the web UI, `DeleteTrack`) hold onto it.
    #[test]
    fn changing_width_after_assignment_does_not_move_the_id() {
        let mut rt = RoutingSection { tracks: vec![track("GND", "F.Cu", &[(Nm::ZERO, Nm::ZERO), (Nm::new(1_000_000), Nm::ZERO)])], vias: vec![], zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() };
        rt.assign_missing_ids();
        let id = rt.tracks[0].id.clone();
        rt.tracks[0].width = Nm::new(500_000); // what `SetTrackWidth` does
        assert_eq!(rt.tracks[0].id, id);
    }

    /// r4 R4-3: `diff_pair_dimensions` -- an old design without the list reads as none (additive), and a set list survives the JSON round trip.
    #[test]
    fn diff_pair_presets_default_to_empty_and_round_trip() {
        let mut rt: RoutingSection = serde_json::from_value(serde_json::json!({
            "tracks": [], "vias": [], "zones": [], "track_width_presets": [], "via_presets": [],
            "teardrop_settings": serde_json::to_value(TeardropSettings::default()).unwrap(),
        }))
        .expect("an older routing section reads");
        assert_eq!(rt.diff_pair_presets, vec![], "absent: no pairs saved yet");
        rt.diff_pair_presets = vec![DiffPairPreset { width: Nm::new(200_000), gap: Nm::new(150_000), via_gap: Nm::new(180_000) }];
        let written = serde_json::to_value(&rt).unwrap();
        assert_eq!(written["diff_pair_presets"], serde_json::json!([{ "width": 200_000, "gap": 150_000, "via_gap": 180_000 }]));
        let back: RoutingSection = serde_json::from_value(written).expect("reads back");
        assert_eq!(back.diff_pair_presets, rt.diff_pair_presets);
    }

    #[test]
    fn shape_and_text_ids_backfill_the_same_way() {
        let mut dr = DrawingsSection {
            shapes: vec![Shape::Segment { id: String::new(), layer: "F.SilkS".into(), stroke_width: Nm::new(150_000), filled: false, start: Point { x: Nm::ZERO, y: Nm::ZERO }, end: Point { x: Nm::new(1_000_000), y: Nm::ZERO } }],
            texts: vec![Text { id: String::new(), content: "REV A".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, angle: 0, layer: "F.SilkS".into(), size_nm: Nm::new(1_000_000), stroke_width: Nm::new(150_000), justify: TextJustify::Center, mirror: false }],
            ..Default::default()
        };
        dr.assign_missing_ids();
        assert!(!dr.shapes[0].id().is_empty());
        assert!(!dr.texts[0].id.is_empty());
        assert!(dr.shapes[0].id().starts_with("shp_"));
        assert!(dr.texts[0].id.starts_with("txt_"));
    }

    #[test]
    fn shape_translate_moves_every_point() {
        let mut s = Shape::Rect { id: "shp_1".into(), layer: "F.SilkS".into(), stroke_width: Nm::new(100_000), filled: false, start: Point { x: Nm::ZERO, y: Nm::ZERO }, end: Point { x: Nm::new(100_000), y: Nm::new(100_000) } };
        s.translate(Nm::new(10_000), Nm::new(20_000));
        assert_eq!(s.points(), vec![Point { x: Nm::new(10_000), y: Nm::new(20_000) }, Point { x: Nm::new(110_000), y: Nm::new(120_000) }]);
    }

    // -------------------------------------------------- footprint library

    fn lib_pad(number: &str, x: Nm, y: Nm) -> LibraryPad {
        LibraryPad {
            id: String::new(),
            number: number.into(),
            at: Point { x, y },
            offset: Point::default(),
            size: (Nm::new(1_000_000), Nm::new(1_000_000)),
            shape: LibraryPadShape::RoundRect,
            kind: crate::footprint::PadKind::Smd,
            drill: None,
            drill_slot: None,
            rot: 0,
            roundrect_ratio: Some(0.25),
            trapezoid_delta: None,
            chamfer_ratio: None,
            chamfer_corners: ChamferCorners::default(),
            custom: None,
            layers: vec!["F.Cu".into()],
            clearance_override: None,
            thermal_gap_override: None,
            thermal_spoke_width_override: None,
            zone_connection: None,
            thermal_spoke_angle_mdeg: None,
            stack: Default::default(),
            kicad: Default::default(),
        }
    }

    #[test]
    fn footprint_library_pad_ids_are_assigned_and_stable() {
        let mut fp = LibraryFootprint::new_empty("Test:Lib");
        fp.pads = vec![lib_pad("1", Nm::ZERO, Nm::ZERO), lib_pad("2", Nm::new(1_000_000), Nm::ZERO)];
        fp.assign_missing_ids();
        assert!(fp.pads.iter().all(|p| !p.id.is_empty()), "{:?}", fp.pads);
        assert_ne!(fp.pads[0].id, fp.pads[1].id);
        let ids_before: Vec<String> = fp.pads.iter().map(|p| p.id.clone()).collect();
        fp.assign_missing_ids(); // a second pass must be a no-op
        let ids_after: Vec<String> = fp.pads.iter().map(|p| p.id.clone()).collect();
        assert_eq!(ids_before, ids_after);
    }

    #[test]
    fn next_pad_number_is_the_first_free_number_from_the_last_one() {
        let empty = LibraryFootprint::new_empty("Test:Lib");
        assert_eq!(empty.next_pad_number(), "1");

        let mut fp = LibraryFootprint::new_empty("Test:Lib");
        fp.pads = vec![lib_pad("1", Nm::ZERO, Nm::ZERO), lib_pad("2", Nm::new(1_000_000), Nm::ZERO)];
        assert_eq!(fp.next_pad_number(), "3");

        // `GetNextPadNumber( "3" )` with "3" free is "3" (it was "5": the integer was counted up before it was tried); with "3" taken, the next free one
        fp.pads.push(lib_pad("4", Nm::new(2_000_000), Nm::ZERO));
        assert_eq!(fp.next_pad_number_after("3"), "3");
        fp.pads.push(lib_pad("3", Nm::new(3_000_000), Nm::ZERO));
        assert_eq!(fp.next_pad_number_after("3"), "5");
        // the last number "1" of a footprint just loaded fills the first gap, as KiCad's pad tool does
        fp.pads.retain(|p| p.number != "1");
        assert_eq!(fp.next_pad_number(), "1");
        // `GetRefDesPrefix` takes trailing `?` off with the digits; `%d` drops leading zeros
        assert_eq!(fp.next_pad_number_after("A07"), "A7");
        assert_eq!(fp.next_pad_number_after("B?"), "B0");
    }

    #[test]
    fn library_pad_round_trips_through_engine_pad_for_simple_shapes() {
        let p = lib_pad("1", Nm::new(500_000), Nm::new(-500_000));
        let engine = p.to_engine_pad();
        assert_eq!(engine.number, "1");
        assert_eq!(engine.at, (Nm::new(500_000), Nm::new(-500_000)));
        assert_eq!(engine.shape, crate::footprint::PadShape::RoundRect);
        assert_eq!(engine.roundrect_ratio, Some(0.25));

        let back = LibraryPad::from_engine_pad(&engine);
        assert_eq!(back.number, engine.number);
        assert_eq!(back.at, Point { x: Nm::new(500_000), y: Nm::new(-500_000) });
        assert_eq!(back.shape, LibraryPadShape::RoundRect);
        assert!(back.id.is_empty(), "from_engine_pad must leave id for the caller to assign");
    }

    #[test]
    fn trapezoid_chamfered_and_custom_pads_keep_their_shape_in_the_engine_and_come_back() {
        use crate::footprint::{PadAnchor, PadCustom, PadPrimitive, PadShape};
        let mut trap = lib_pad("1", Nm::ZERO, Nm::ZERO);
        trap.shape = LibraryPadShape::Trapezoid;
        trap.roundrect_ratio = None;
        trap.trapezoid_delta = Some((Nm::new(200_000), Nm::ZERO));
        trap.offset = Point { x: Nm::new(100_000), y: Nm::new(-50_000) };
        let engine = trap.to_engine_pad();
        assert_eq!((engine.shape, engine.ext.trapezoid_delta, engine.ext.offset), (PadShape::Trapezoid, Some((Nm::new(200_000), Nm::ZERO)), Some((Nm::new(100_000), Nm::new(-50_000)))));
        assert_eq!(LibraryPad::from_engine_pad(&engine).trapezoid_delta, Some((Nm::new(200_000), Nm::ZERO)));

        let mut chf = lib_pad("1", Nm::ZERO, Nm::ZERO);
        chf.shape = LibraryPadShape::ChamferedRect;
        chf.chamfer_ratio = Some(0.2);
        chf.chamfer_corners = ChamferCorners { top_left: true, ..Default::default() };
        let engine = chf.to_engine_pad();
        assert_eq!((engine.shape, engine.roundrect_ratio, engine.ext.chamfer_ratio), (PadShape::ChamferedRect, Some(0.25), Some(0.2)), "the rounded corners keep their own ratio");
        let back = LibraryPad::from_engine_pad(&engine);
        assert_eq!((back.shape, back.chamfer_ratio, back.chamfer_corners, back.roundrect_ratio), (LibraryPadShape::ChamferedRect, Some(0.2), chf.chamfer_corners, Some(0.25)));

        let mut custom = lib_pad("1", Nm::ZERO, Nm::ZERO);
        custom.shape = LibraryPadShape::Custom;
        custom.roundrect_ratio = None;
        let prim = PadPrimitive { shape: Shape::Segment { id: String::new(), layer: String::new(), stroke_width: Nm::new(100_000), filled: false, start: Point { x: Nm::ZERO, y: Nm::ZERO }, end: Point { x: Nm::new(1_000_000), y: Nm::ZERO } }, proxy: false };
        custom.custom = Some(PadCustom { anchor: PadAnchor::Rect, zone: Default::default(), primitives: vec![prim] });
        let engine = custom.to_engine_pad();
        assert_eq!(engine.shape, PadShape::Custom);
        assert_eq!(engine.ext.custom, custom.custom);
        assert_eq!(LibraryPad::from_engine_pad(&engine).custom, custom.custom);
    }

    #[test]
    fn footprint_library_round_trips_through_engine_footprint() {
        let engine = crate::footprint::builtin("0603").unwrap();
        let lib = LibraryFootprint::from_engine_footprint(&engine);
        assert_eq!(lib.pads.len(), engine.pads.len());
        assert!(lib.pads.iter().all(|p| p.id.is_empty()));
        assert!(!lib.published, "opening a footprint must never auto-publish it to the board");
        let mut lib = lib;
        lib.assign_missing_ids();
        let back = lib.to_engine_footprint();
        assert_eq!(back.pads.len(), engine.pads.len());
        assert_eq!(back.courtyard, engine.courtyard);
    }

    #[test]
    fn footprint_library_section_is_additive_on_an_old_design() {
        // A `design.json` written before this editor existed has no
        // `footprint_library` key at all; it must still load, and a
        // normalization pass must not invent one out of thin air.
        let json = r#"{"schema": 1, "provenance": {"engine_version": "0", "intent_hash": "x", "seed": 0}}"#;
        let mut d: Design = serde_json::from_str(json).expect("an old design.json with no footprint_library must still parse");
        assert!(d.footprint_library.is_none());
        d.assign_missing_ids();
        assert!(d.footprint_library.is_none(), "assign_missing_ids must not create a section that was never there");
    }

    // ---------------------------------------------------- symbol library

    fn lib_pin(number: &str, unit: u32, x: f64, y: f64) -> LibrarySymbolPin {
        LibrarySymbolPin {
            id: String::new(),
            number: number.into(),
            name: String::new(),
            electrical_type: "passive".into(),
            shape: "line".into(),
            at: crate::symbol::SPoint::new(x, y),
            angle_deg: 270.0,
            length_mm: 2.54,
            unit,
            body_style: 1,
            hidden: false,
            name_size_mm: None,
            number_size_mm: None,
            alternates: Vec::new(),
        }
    }

    #[test]
    fn symbol_library_pin_and_graphic_ids_are_assigned_and_stable() {
        let mut sym = LibrarySymbol::new_empty("Test:Lib");
        sym.pins = vec![lib_pin("1", 1, 0.0, 3.81), lib_pin("2", 1, 0.0, -3.81)];
        sym.graphics = vec![LibrarySymbolGraphic::Rectangle { id: String::new(), unit: 1, body_style: 1, start: crate::symbol::SPoint::new(-1.0, -1.0), end: crate::symbol::SPoint::new(1.0, 1.0), stroke_mm: 0.254, fill: LibraryFill::None }];
        sym.assign_missing_ids();
        assert!(sym.pins.iter().all(|p| !p.id.is_empty()), "{:?}", sym.pins);
        assert!(sym.graphics.iter().all(|g| !g.id().is_empty()));
        assert_ne!(sym.pins[0].id, sym.pins[1].id);
        let ids_before: Vec<String> = sym.pins.iter().map(|p| p.id.clone()).collect();
        sym.assign_missing_ids(); // a second pass must be a no-op
        let ids_after: Vec<String> = sym.pins.iter().map(|p| p.id.clone()).collect();
        assert_eq!(ids_before, ids_after);
    }

    #[test]
    fn next_pin_number_increments_and_skips_collisions() {
        let empty = LibrarySymbol::new_empty("Test:Lib");
        assert_eq!(empty.next_pin_number(), "1");

        let mut sym = LibrarySymbol::new_empty("Test:Lib");
        sym.pins = vec![lib_pin("1", 1, 0.0, 3.81), lib_pin("2", 1, 0.0, -3.81)];
        assert_eq!(sym.next_pin_number(), "3");

        // A manually-added "4" alongside a hole left at "3" must still
        // skip the now-occupied "4" when continuing from "3".
        sym.pins.push(lib_pin("4", 1, 2.54, 0.0));
        assert_eq!(sym.next_pin_number_after("3"), "5");
    }

    #[test]
    fn symbol_library_round_trips_through_engine_symbol() {
        let engine = crate::symbol::builtin("Device:R").unwrap();
        let lib = LibrarySymbol::from_engine_symbol(&engine);
        assert_eq!(lib.pins.len(), engine.pins.len());
        assert!(lib.pins.iter().all(|p| p.id.is_empty()));
        assert!(!lib.published, "opening a symbol must never auto-publish it to the board");
        let mut lib = lib;
        lib.assign_missing_ids();
        let back = lib.to_engine_symbol();
        assert_eq!(back.pins.len(), engine.pins.len());
        assert_eq!(back.graphics.len(), engine.graphics.len());
        assert_eq!(back.reference_prefix, engine.reference_prefix);
    }

    #[test]
    fn symbol_library_to_engine_keeps_the_alternate_body_style_as_its_own_body() {
        // `to_engine_symbol` is the publish path a placed instance's rendering reads (`board::load`'s overlay). The normal body style (`body_style` 0 and 1)
        // is the symbol; the alternate one (0 and 2) is `LibSymbol::alternate`, which a placed symbol in style 2 draws -- never both at once.
        let mut sym = LibrarySymbol::new_empty("Test:Lib");
        sym.has_alternate_body_style = true;
        sym.pins = vec![lib_pin("1", 1, 0.0, 3.81), {
            let mut alt = lib_pin("1", 1, 0.0, 3.81);
            alt.body_style = 2;
            alt.at.x = 1.27;
            alt
        }];
        let back = sym.to_engine_symbol();
        assert_eq!(back.pins.len(), 1, "the normal body style publishes its own pins only");
        let alt = back.alternate.as_ref().expect("a symbol that declares an alternate body style has one");
        assert_eq!(alt.pins.len(), 1);
        assert_eq!(alt.pins[0].at.x, 1.27, "the alternate body has the alternate style's pin");
        assert_eq!(back.in_style(2).pins[0].at.x, 1.27, "a placed symbol in style 2 draws it");
        assert_eq!(back.in_style(1).pins[0].at.x, back.pins[0].at.x);
        // one that declares none has none, whatever stray item is of style 2
        sym.has_alternate_body_style = false;
        let single = sym.to_engine_symbol();
        assert!(single.alternate.is_none());
        assert_eq!(single.pins.len(), 1);
        assert_eq!(single.in_style(2).pins.len(), 1, "a one-style symbol draws its body in any style");
    }

    #[test]
    fn symbol_library_alternate_body_style_round_trips_through_the_engine_symbol() {
        let mut sym = LibrarySymbol::new_empty("Test:Gate");
        sym.has_alternate_body_style = true;
        let rect = |style: u32, x: f64| LibrarySymbolGraphic::Rectangle { id: String::new(), unit: 1, body_style: style, start: crate::symbol::SPoint::new(-x, -1.0), end: crate::symbol::SPoint::new(x, 1.0), stroke_mm: 0.254, fill: LibraryFill::None };
        // a shared outline, one body per style, a shared pin and one pin of the alternate style only
        sym.graphics = vec![rect(0, 3.0), rect(1, 1.0), rect(2, 2.0)];
        let mut pin_alt = lib_pin("2", 1, 0.0, 0.0);
        pin_alt.body_style = 2;
        let mut pin_shared = lib_pin("1", 1, 0.0, 3.81);
        pin_shared.body_style = 0;
        sym.pins = vec![pin_shared, pin_alt];
        let engine = sym.to_engine_symbol();
        assert_eq!(engine.graphics.len(), 2, "the shared outline and the normal body");
        assert_eq!(engine.alternate.as_ref().unwrap().graphics.len(), 2, "the shared outline and the alternate body");
        assert_eq!((engine.pins.len(), engine.alternate.as_ref().unwrap().pins.len()), (1, 2));
        let back = LibrarySymbol::from_engine_symbol(&engine);
        assert!(back.has_alternate_body_style);
        let by_style = |style: u32| back.graphics.iter().filter(|g| g.body_style() == style).count();
        assert_eq!((by_style(0), by_style(1), by_style(2)), (1, 1, 1), "shared stays shared");
        let pins_by_style = |style: u32| back.pins.iter().filter(|p| p.body_style == style).count();
        assert_eq!((pins_by_style(0), pins_by_style(1), pins_by_style(2)), (1, 0, 1));
        // and publishing it again changes nothing
        let again = back.to_engine_symbol();
        assert_eq!((again.graphics.len(), again.pins.len()), (engine.graphics.len(), engine.pins.len()));
        assert_eq!(again.alternate.as_ref().unwrap().pins.len(), 2);
    }

    #[test]
    fn symbol_library_section_is_additive_on_an_old_design() {
        // A `design.json` written before this editor existed has no
        // `symbol_library` key at all; it must still load, and a
        // normalization pass must not invent one out of thin air.
        let json = r#"{"schema": 1, "provenance": {"engine_version": "0", "intent_hash": "x", "seed": 0}}"#;
        let mut d: Design = serde_json::from_str(json).expect("an old design.json with no symbol_library must still parse");
        assert!(d.symbol_library.is_none());
        d.assign_missing_ids();
        assert!(d.symbol_library.is_none(), "assign_missing_ids must not create a section that was never there");
    }
    /// Additive IR: a `design.json` written before `erc_pin_map` /
    /// `user_fields` existed still parses (absent = KiCad default / no user
    /// fields) and re-serializes without them; set values round-trip.
    #[test]
    fn erc_pin_map_and_user_fields_are_additive_in_the_json() {
        let old = r#"{"symbols":[],"wires":[]}"#;
        let sch: SchematicSection = serde_json::from_str(old).unwrap();
        assert!(sch.erc_pin_map.is_none());
        assert!(sch.user_fields.is_empty());
        let back = serde_json::to_string(&sch).unwrap();
        assert!(!back.contains("erc_pin_map") && !back.contains("user_fields"), "absent stays absent: {back}");

        let mut sch = sch;
        let mut matrix = ErcPinMap::default_matrix();
        matrix[1][1] = 0;
        sch.erc_pin_map = Some(ErcPinMap { matrix });
        sch.user_fields.entry("R1".into()).or_default().insert("MPN".into(), "ERJ-3".into());
        let json = serde_json::to_string(&sch).unwrap();
        let round: SchematicSection = serde_json::from_str(&json).unwrap();
        assert_eq!(round.erc_pin_map, sch.erc_pin_map);
        assert_eq!(round.user_fields, sch.user_fields);
        assert_eq!(round.erc_pin_map.unwrap().matrix[1][1], 0);
    }
}
