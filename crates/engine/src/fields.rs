//! Where the fields of a placed symbol, a power symbol and a sheet are drawn.
//!
//! KiCad keeps a position, an angle, a justification and a visibility for every field of every instance (`SCH_FIELD`). The IR keeps
//! them in [`FieldPlacement`]s (`SchematicSection::field_layout`), in the frame of the unturned item, so a move, a turn or a mirror
//! carries them along as it carries the pins. This module places them the way Autoplace Fields does
//! (`eeschema/autoplace_fields.cpp`, `AUTOPLACER::DoAutoplace` in its "auto" mode: no collision search, fields to the side of the
//! symbol that has no pins, else the side with the fewest, always horizontal), and turns a placement into where the text is on the
//! sheet (`SCH_FIELD::GetPosition`, `GetBoundingBox`: the text box carried through the symbol's transform).
//!
//! The arithmetic is KiCad's, in schematic internal units (0.1 um) with C++'s truncating division, so a field lands where KiCad
//! would put it.

use eda_model::units::Nm;
use eda_model::ir::{field_key, FieldPlacement, Point, PowerSymbol, SchematicSection, SheetInstance, SymbolInstance, TextJustify, TextVAlign};
use eda_model::kicad_font::{default_pen_iu, kiround, text_box_iu, HJustify, VJustify, DEFAULT_TEXT_SIZE_IU};
use eda_model::kicad_geom::{pin_bbox, PinOrient, Rect, TextStyle};
use eda_model::symbol::LibSymbol;
use eda_model::Part;

use crate::symgeom::{bake, unbake, SymbolGeom};

/// One field of an item: its name, the text it shows, whether it is drawn, and how its text is set (what Autoplace Fields measures it by).
#[derive(Debug, Clone, PartialEq)]
pub struct FieldSpec {
    pub name: String,
    pub text: String,
    pub visible: bool,
    /// The text's size, nanometres; 0 is the default, 50 mil.
    pub size_nm: Nm,
    pub bold: bool,
    pub italic: bool,
    pub name_shown: bool,
    /// `SCH_FIELD::CanAutoplace`: Autoplace Fields leaves a field that does not allow it where it is.
    pub can_autoplace: bool,
    /// The justification the field has now, in the item's own frame (`FieldPlacement::h` / `v`), when a placement says: what Autoplace Fields keeps when
    /// "Allow field autoplace to change justification" is off ([`AutoplacePrefs::allow_rejustify`]). `None` for a field that has no placement yet.
    pub just: Option<(TextJustify, TextVAlign)>,
}

impl FieldSpec {
    pub fn new(name: &str, text: String, visible: bool) -> FieldSpec {
        FieldSpec { name: name.to_string(), text, visible, size_nm: Nm::ZERO, bold: false, italic: false, name_shown: false, can_autoplace: true, just: None }
    }

    /// The same field as a stored placement sets it: visibility, size, bold, italic, shown name and whether it may be autoplaced.
    pub fn styled_by(mut self, p: &FieldPlacement) -> FieldSpec {
        self.visible = p.visible;
        self.size_nm = p.size_nm;
        self.bold = p.bold;
        self.italic = p.italic;
        self.name_shown = p.name_shown;
        self.can_autoplace = !p.no_autoplace;
        self.just = Some((p.h, p.v));
        self
    }

    /// `SCH_FIELD::GetShownText`.
    pub fn shown_text(&self) -> String {
        if self.name_shown {
            format!("{}: {}", self.name, self.text)
        } else {
            self.text.clone()
        }
    }
}

/// A field on the sheet: what the `.kicad_sch` writer emits and the painter draws. The anchor is in nanometres; `vertical` is the
/// text's angle on the sheet (90 degrees); `h` and `v` justify the text against the anchor in the text's own axes, as the file does.
#[derive(Debug, Clone, PartialEq)]
pub struct PageField {
    pub name: String,
    pub text: String,
    pub at: (f64, f64),
    pub vertical: bool,
    pub h: HJustify,
    pub v: VJustify,
    pub visible: bool,
    /// The text's size (height and width), nanometres.
    pub size_nm: f64,
    pub bold: bool,
    pub italic: bool,
    /// `SCH_FIELD::IsNameShown`: [`shown_text`](Self::shown_text) leads with the field's name.
    pub name_shown: bool,
    /// `!SCH_FIELD::CanAutoplace`.
    pub no_autoplace: bool,
}

impl PageField {
    /// The text as it is drawn (`SCH_FIELD::GetShownText`): `Name: value` when the name is shown.
    pub fn shown_text(&self) -> String {
        if self.name_shown {
            format!("{}: {}", self.name, self.text)
        } else {
            self.text.clone()
        }
    }

    /// How the text is set: its size, the pen (a fifth of the size when bold, `GetPenSizeForBold`) and its justification.
    pub fn style(&self) -> TextStyle {
        field_style(self.size_nm, self.bold, self.h, self.v)
    }
}

/// The style a text of `size_nm` (bold or not) is measured in.
pub fn field_style(size_nm: f64, bold: bool, h: HJustify, v: VJustify) -> TextStyle {
    let size_iu = kiround(size_nm / eda_model::units::SCH_IU_NM as f64);
    TextStyle { size_iu, thickness_iu: if bold { kiround(size_iu as f64 / 5.0) } else { 0 }, h, v }
}

// ---------------------------------------------------------------------------------------------------------- frames

/// A 2 x 2 matrix of a rotation or mirror (entries -1, 0, 1).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Lin([[i32; 2]; 2]);

impl Lin {
    fn apply(self, v: (i32, i32)) -> (i32, i32) {
        (self.0[0][0] * v.0 + self.0[0][1] * v.1, self.0[1][0] * v.0 + self.0[1][1] * v.1)
    }
    fn mul(self, o: Lin) -> Lin {
        let a = self.0;
        let b = o.0;
        Lin([[a[0][0] * b[0][0] + a[0][1] * b[1][0], a[0][0] * b[0][1] + a[0][1] * b[1][1]], [a[1][0] * b[0][0] + a[1][1] * b[1][0], a[1][0] * b[0][1] + a[1][1] * b[1][1]]])
    }
    /// A rotation or mirror's inverse is its transpose.
    fn transpose(self) -> Lin {
        Lin([[self.0[0][0], self.0[1][0]], [self.0[0][1], self.0[1][1]]])
    }
    /// The turn and mirror of a placed symbol (`placed::bake_offset` without the translation): KiCad's `TRANSFORM`, the turn (counter-clockwise on
    /// the sheet) and then the mirror.
    fn of_symbol(rot_millideg: u32, mirrored: bool) -> Lin {
        let m = if mirrored { Lin([[-1, 0], [0, 1]]) } else { Lin([[1, 0], [0, 1]]) };
        let r = match rot_millideg % 360_000 {
            90_000 => Lin([[0, 1], [-1, 0]]),
            180_000 => Lin([[-1, 0], [0, -1]]),
            270_000 => Lin([[0, -1], [1, 0]]),
            _ => Lin([[1, 0], [0, 1]]),
        };
        m.mul(r)
    }
    /// A text turned a quarter counter-clockwise on the sheet (`RotatePoint`: (x, y) goes to (y, -x)).
    fn text_turn(vertical: bool) -> Lin {
        if vertical {
            Lin([[0, 1], [-1, 0]])
        } else {
            Lin([[1, 0], [0, 1]])
        }
    }
    fn swaps_axes(self) -> bool {
        self.0[0][0] == 0
    }
}

/// Which way a justified text's box lies from its anchor: left-justified runs to +x, top-justified to +y.
fn just_dir(h: TextJustify, v: TextVAlign) -> (i32, i32) {
    (
        match h {
            TextJustify::Left => 1,
            TextJustify::Center => 0,
            TextJustify::Right => -1,
        },
        match v {
            TextVAlign::Top => 1,
            TextVAlign::Center => 0,
            TextVAlign::Bottom => -1,
        },
    )
}

fn dir_just(d: (i32, i32)) -> (TextJustify, TextVAlign) {
    (
        match d.0.signum() {
            1 => TextJustify::Left,
            -1 => TextJustify::Right,
            _ => TextJustify::Center,
        },
        match d.1.signum() {
            1 => TextVAlign::Top,
            -1 => TextVAlign::Bottom,
            _ => TextVAlign::Center,
        },
    )
}

pub fn to_hj(h: TextJustify) -> HJustify {
    match h {
        TextJustify::Left => HJustify::Left,
        TextJustify::Center => HJustify::Center,
        TextJustify::Right => HJustify::Right,
    }
}

pub fn to_vj(v: TextVAlign) -> VJustify {
    match v {
        TextVAlign::Top => VJustify::Top,
        TextVAlign::Center => VJustify::Center,
        TextVAlign::Bottom => VJustify::Bottom,
    }
}

/// A placement in the item's own frame on the sheet: `at` is the item's origin, `rot`/`mirrored` how it is turned, `width` the box a
/// mirror is about (0 for an item with its origin at its anchor).
pub fn page_field(at: Point, rot: u32, mirrored: bool, width: f64, p: &FieldPlacement, text: &str) -> PageField {
    let (ox, oy) = bake(rot, mirrored, width, p.dx.as_f64(), p.dy.as_f64());
    let m = Lin::of_symbol(rot, mirrored).mul(Lin::text_turn(p.angle == 90_000));
    let vertical = m.apply((1, 0)).0 == 0;
    let d_page = m.apply(just_dir(p.h, p.v));
    // a vertical text reads along the page's y axis: its own axes are the page's turned back a quarter
    let d_text = if vertical { (-d_page.1, d_page.0) } else { d_page };
    let (h, v) = dir_just(d_text);
    PageField {
        name: p.name.clone(),
        text: text.to_string(),
        at: (at.x.as_f64() + ox, at.y.as_f64() + oy),
        vertical,
        h: to_hj(h),
        v: to_vj(v),
        visible: p.visible,
        size_nm: p.text_size_nm().as_f64(),
        bold: p.bold,
        italic: p.italic,
        name_shown: p.name_shown,
        no_autoplace: p.no_autoplace,
    }
}

/// The reverse: a field placed horizontally on the sheet (what autoplace produces) as a placement in the item's own frame.
pub fn local_placement(at: Point, rot: u32, mirrored: bool, width: f64, name: &str, anchor: (f64, f64), h: TextJustify, v: TextVAlign, visible: bool) -> FieldPlacement {
    local_placement_on_page(at, rot, mirrored, width, name, anchor, false, h, v, visible)
}

/// The reverse of [`page_field`] for a text of either orientation: the field named `name` with its anchor at `anchor` on the sheet, running
/// along the sheet's y axis when `page_vertical`, justified `h` and `v` in the text's own axes (what the file says and `SCH_FIELD::
/// GetEffectiveHorizJustify` reads), as a placement in the item's own frame. This is `SCH_FIELD::SetPosition` (the inverse of the symbol's
/// transform) and the angle and justification that, once the symbol's transform has turned them, read as asked. Size and the flags of the
/// placement are the caller's to fill.
#[allow(clippy::too_many_arguments)]
pub fn local_placement_on_page(at: Point, rot: u32, mirrored: bool, width: f64, name: &str, anchor: (f64, f64), page_vertical: bool, h: TextJustify, v: TextVAlign, visible: bool) -> FieldPlacement {
    let (lx, ly) = unbake(rot, mirrored, width, anchor.0 - at.x.as_f64(), anchor.1 - at.y.as_f64());
    let l = Lin::of_symbol(rot, mirrored);
    // the stored angle that, with the symbol's own turn, shows the text as asked (KiCad's autoplace stores the one that shows it horizontally)
    let stored_vertical = page_vertical != l.swaps_axes();
    let m = l.mul(Lin::text_turn(stored_vertical));
    // the direction the text's box lies from its anchor, on the sheet: a vertical text's own axes are the sheet's turned back a quarter
    let d_text = just_dir(h, v);
    let d_page = if page_vertical { (d_text.1, -d_text.0) } else { d_text };
    let d_local = m.transpose().apply(d_page);
    let (lh, lv) = dir_just(d_local);
    FieldPlacement { name: name.to_string(), dx: Nm::kiround(lx), dy: Nm::kiround(ly), angle: if stored_vertical { 90_000 } else { 0 }, h: lh, v: lv, visible, ..FieldPlacement::at_origin(name) }
}

/// The field `f` (drawn on the sheet as it says) as a `.kicad_sch` stores it on a symbol turned `rot` and mirrored `mirrored` (KiCad's `TRANSFORM`,
/// [`crate::symgeom::kicad_turn`]): the anchor stays where it is on the sheet (`SCH_FIELD::GetPosition` is the sheet's), while the angle and the
/// justification are the ones in the symbol's own frame that its transform turns into `f`'s (`SCH_FIELD::GetDrawRotation`,
/// `GetEffectiveHorizJustify` / `GetEffectiveVertJustify`) -- [`local_placement_on_page`]'s angle and justification.
pub fn stored_on_symbol(f: &PageField, rot: u32, mirrored: bool) -> PageField {
    let from_hj = |h: HJustify| match h {
        HJustify::Left => TextJustify::Left,
        HJustify::Center => TextJustify::Center,
        HJustify::Right => TextJustify::Right,
    };
    let from_vj = |v: VJustify| match v {
        VJustify::Top => TextVAlign::Top,
        VJustify::Center => TextVAlign::Center,
        VJustify::Bottom => TextVAlign::Bottom,
    };
    let p = local_placement_on_page(Point { x: Nm::ZERO, y: Nm::ZERO }, rot, mirrored, 0.0, &f.name, f.at, f.vertical, from_hj(f.h), from_vj(f.v), f.visible);
    PageField { vertical: p.angle == 90_000, h: to_hj(p.h), v: to_vj(p.v), ..f.clone() }
}

// ------------------------------------------------------------------------------------------------------ specs

/// The names of a symbol's four standard fields (`SCH_SYMBOL`'s mandatory ones, `FIELD_T::REFERENCE` to `DATASHEET`): a user-defined field cannot take one.
pub const STANDARD_FIELDS: [&str; 4] = ["Reference", "Value", "Footprint", "Datasheet"];

/// Is `name` the name of one of a symbol's four standard fields, whatever the case (`parseSchField` and `FindFieldCaseInsensitive` take `value` for the Value)?
pub fn is_standard_field(name: &str) -> bool {
    STANDARD_FIELDS.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// The four fields of a placed symbol, in KiCad's order, with the text each shows.
pub fn symbol_specs(sym: &SymbolInstance, part: Option<&Part>, datasheet_of_lib: &str) -> Vec<FieldSpec> {
    let value = if !sym.value.is_empty() { sym.value.clone() } else { part.and_then(|p| p.value.clone()).unwrap_or_else(|| sym.id.clone()) };
    // the symbol's own, else none where it was emptied, else the name the board's footprint goes by (`footprint_lib_id`: a package's installed KiCad
    // footprint), as the schematic writer writes it (`symbol_footprint_field`)
    let footprint = eda_model::footprint::symbol_footprint_field(sym, part);
    let datasheet = if !sym.datasheet.is_empty() { sym.datasheet.clone() } else { datasheet_of_lib.to_string() };
    vec![
        // a placeholder (`R?1`) shows the unannotated `R?` it stands for (UI-LEFT S14)
        FieldSpec::new("Reference", eda_model::annotate::shown_reference(&sym.id).to_string(), true),
        FieldSpec::new("Value", value, true),
        FieldSpec::new("Footprint", footprint, false),
        FieldSpec::new("Datasheet", datasheet, false),
    ]
}

/// The fields of a placed symbol as the sheet `sch` has them: the four of [`symbol_specs`], then the user-defined ones `sch` keeps for the symbol
/// (`SchematicSection::user_fields`: by name, the text each shows), each hidden until a placement says otherwise
/// (`FIELDS_EDITOR_GRID_DATA_MODEL::ApplyData` makes a field it adds with `SetVisible( false )`, as `DIALOG_SYMBOL_PROPERTIES::OnAddField` does). A user field named
/// like a standard one is not a field of its own (the standard one has that name) and is left out.
///
/// The user fields come in the order the placed unit keeps them: a placed `SCH_SYMBOL`'s fields are a list (`m_fields`), the mandatory ones first and the others
/// in the order Symbol Properties' Move Up / Move Down left them (`DIALOG_SYMBOL_PROPERTIES::OnMoveUp` / `OnMoveDown`, `TransferDataFromWindow`'s `SetOrdinal`)
/// or the file had them (`parseSchematicSymbol` reads them in order, `saveSymbol` writes them so). Here that order is the order of the unit's stored placements
/// (`SchematicSection::field_layout`); a field the unit keeps no placement for comes after them, by name (UI-LEFT-2 SS7).
pub fn symbol_specs_in(sch: &SchematicSection, sym: &SymbolInstance, part: Option<&Part>, datasheet_of_lib: &str) -> Vec<FieldSpec> {
    let mut specs = symbol_specs(sym, part, datasheet_of_lib);
    if let Some(user) = sch.user_fields.get(&sym.id) {
        let stored = sch.field_layout.get(&field_key(&sym.id, sym.unit));
        let rank = |name: &str| stored.and_then(|s| s.iter().position(|p| p.name == name)).unwrap_or(usize::MAX);
        let mut own: Vec<FieldSpec> = user.iter().filter(|(name, _)| !is_standard_field(name)).map(|(name, text)| FieldSpec::new(name, text.clone(), false)).collect();
        // stable: the fields with no placement keep the name order the map gives them
        own.sort_by_key(|s| rank(&s.name));
        specs.extend(own);
    }
    specs
}

/// `specs` with the visibility and text setting the placements `stored` give each field (a field `stored` says nothing of keeps its default).
pub fn specs_styled(specs: Vec<FieldSpec>, stored: Option<&[FieldPlacement]>) -> Vec<FieldSpec> {
    match stored {
        Some(st) => specs.into_iter().map(|sp| match st.iter().find(|p| p.name == sp.name) {
            Some(p) => sp.styled_by(p),
            None => sp,
        }).collect(),
        None => specs,
    }
}

// ------------------------------------------------------------------------------------------------------ autoplace

const MIL_IU: i64 = 254;
const HPADDING: i64 = 25 * MIL_IU;
const VPADDING: i64 = 15 * MIL_IU;
const GRID_IU: i64 = 50 * MIL_IU;
/// `FIELD_PADDING` (autoplace_fields.cpp): the gap between two fields when they are not aligned to the 50 mil grid.
const FIELD_PADDING: i64 = 15 * MIL_IU;

/// The person's Symbol Field Automatic Placement (`EESCHEMA_SETTINGS::m_AutoplaceFields`, Preferences > Schematic Editor > Editing Options, `autoplace_fields.*`
/// of eeschema.json, all on by default):
///   * `enable` ("Automatically place symbol fields"): a symbol placed, turned, given another unit, or whose field or properties were edited has its fields placed by
///     Autoplace Fields (`SCH_DRAWING_TOOLS::PlaceSymbol`, `SCH_EDIT_TOOL::Rotate`, `SCH_EDIT_FRAME::SelectUnit`, `SCH_EDIT_TOOL::editFieldText` and `Properties`,
///     `DIALOG_CHANGE_SYMBOLS::processSymbols`: `if( m_frame->eeconfig()->m_AutoplaceFields.enable )`); off, a new symbol's fields are where its library puts them and
///     nothing moves them but the Autoplace Fields command. Read by the verbs of `eda_ops`, not here.
///   * `allow_rejustify` ("Allow field autoplace to change justification", `AUTOPLACER::m_allow_rejustify`): `justifyField` sets each field's justification for the
///     side it goes to; off, a field keeps its own (`fieldHPlacement` places it by that).
///   * `align_to_grid` ("Always align autoplaced fields to the 50 mil grid", `AUTOPLACER::m_align_to_grid`): the fields' rows are rounded to 50 mil and their
///     anchors put on it (`computeFBoxSize`, `fieldVPlacement`, `DoAutoplace`); off, the rows are the text's height and `FIELD_PADDING` apart.
///
/// KiCad reads them from the settings file wherever `AUTOPLACER` is built (`Kiface().KifaceSettings()`). The studio keeps them in the browser with the person's other
/// preferences; each request sets them for the thread it runs on ([`with_autoplace_prefs`]), and a command run with none (the CLI, a test) has KiCad's defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoplacePrefs {
    pub enable: bool,
    pub allow_rejustify: bool,
    pub align_to_grid: bool,
}

impl Default for AutoplacePrefs {
    fn default() -> Self {
        AutoplacePrefs { enable: true, allow_rejustify: true, align_to_grid: true }
    }
}

thread_local! {
    static AUTOPLACE_PREFS: std::cell::Cell<AutoplacePrefs> = std::cell::Cell::new(AutoplacePrefs { enable: true, allow_rejustify: true, align_to_grid: true });
}

/// The Symbol Field Automatic Placement in force on this thread.
pub fn autoplace_prefs() -> AutoplacePrefs {
    AUTOPLACE_PREFS.with(|p| p.get())
}

/// Run `f` with `prefs` in force on this thread, and put back what was in force before.
pub fn with_autoplace_prefs<R>(prefs: AutoplacePrefs, f: impl FnOnce() -> R) -> R {
    let _scope = scoped_autoplace_prefs(prefs);
    f()
}

/// `prefs` in force on this thread until the scope returned is dropped, which puts back what was in force before.
#[must_use = "the preferences are in force only while the scope lives"]
pub fn scoped_autoplace_prefs(prefs: AutoplacePrefs) -> AutoplacePrefsScope {
    AutoplacePrefsScope(AUTOPLACE_PREFS.with(|p| p.replace(prefs)))
}

/// See [`scoped_autoplace_prefs`].
pub struct AutoplacePrefsScope(AutoplacePrefs);

impl Drop for AutoplacePrefsScope {
    fn drop(&mut self) {
        let before = self.0;
        AUTOPLACE_PREFS.with(|p| p.set(before));
    }
}

impl AutoplacePrefs {
    /// The request's `autoplace` (`{ "enable", "allow_rejustify", "align_to_grid" }`, each a boolean; one left out is KiCad's default, on).
    pub fn from_json(v: Option<&serde_json::Value>) -> AutoplacePrefs {
        let d = AutoplacePrefs::default();
        let flag = |k: &str, dflt: bool| v.and_then(|o| o.get(k)).and_then(serde_json::Value::as_bool).unwrap_or(dflt);
        AutoplacePrefs { enable: flag("enable", d.enable), allow_rejustify: flag("allow_rejustify", d.allow_rejustify), align_to_grid: flag("align_to_grid", d.align_to_grid) }
    }
}

/// `round_n`: round up or down to a multiple of `n`, with C++'s truncating division.
fn round_n(value: i64, n: i64, up: bool) -> i64 {
    if value % n != 0 {
        n * (value / n + if up { 1 } else { 0 })
    } else {
        value
    }
}

fn iu(nm: f64) -> i64 {
    (nm / eda_model::units::SCH_IU_NM as f64).round() as i64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Right,
    Top,
    Left,
    Bottom,
}

impl Side {
    fn vec(self) -> (i64, i64) {
        match self {
            Side::Right => (1, 0),
            Side::Top => (0, -1),
            Side::Left => (-1, 0),
            Side::Bottom => (0, 1),
        }
    }
}

/// `getPinSide`: a pin that runs right from its tip is on the left of the symbol.
fn pin_side(o: PinOrient) -> Side {
    match o {
        PinOrient::Right => Side::Left,
        PinOrient::Left => Side::Right,
        PinOrient::Up => Side::Bottom,
        PinOrient::Down => Side::Top,
    }
}

/// What an Autoplace Fields run in manual mode knows of the sheet around the symbol (`AUTOPLACER::m_colliders`, `getDrawableArea`).
#[derive(Debug, Clone, Default)]
pub struct Surroundings {
    /// Boxes of what is drawn around the symbol, nanometres: every item but the symbol itself (a symbol by its body and pins, wires, labels,
    /// text, sheets, shapes) and the shown fields of the other symbols.
    pub colliders: Vec<Collider>,
    /// The sheet inside its border, nanometres; `None` for no limit.
    pub drawable: Option<crate::hier::kit::Rect>,
}

/// One item the fields must keep clear of.
#[derive(Debug, Clone)]
pub struct Collider {
    pub rect: crate::hier::kit::Rect,
    /// Set for a wire or a bus: the y of its two ends, nanometres (`SCH_LINE::GetStartPoint().y`, `GetEndPoint().y`).
    pub wire: Option<(Nm, Nm)>,
}

/// `AUTOPLACER::COLLISION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Collision {
    Objects,
    HWires,
}

const WIRE_V_SPACING: i64 = 100 * MIL_IU;

/// A box in internal units: x0, y0, x1, y1.
type IuBox = [i64; 4];

fn iu_box(r: crate::hier::kit::Rect) -> IuBox {
    let iu = eda_model::units::SCH_IU_NM;
    [r.x0.get() / iu, r.y0.get() / iu, r.x1.get() / iu, r.y1.get() / iu]
}

/// `BOX2I::Intersects`: the boxes share a point -- touching counts ("if a common area exists, it must have a positive (null accepted) size": `left <= right
/// && top <= bottom`), so a wire on the field box's edge collides (r2 C-M7).
fn boxes_intersect(a: IuBox, b: IuBox) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

/// `chooseSideFiltered`: the sides that collide the way `which` says leave the list, and the one of them with the fewest pins (the later of equals)
/// is kept as the fall-back.
fn choose_side_filtered(sides: &mut Vec<(Side, usize)>, colliding: &[(Side, Collision)], which: Collision, last: (Side, u64)) -> (Side, u64) {
    let mut sel = last;
    let mut i = 0;
    while i < sides.len() {
        let collide = colliding.iter().any(|(s, c)| *s == sides[i].0 && *c == which);
        if !collide {
            i += 1;
            continue;
        }
        if (sides[i].1 as u64) <= sel.1 {
            sel = (sides[i].0, sides[i].1 as u64);
        }
        sides.remove(i);
    }
    sel
}

/// A field of the batch being placed, measured: the text as shown and the pen it is drawn with.
struct Measured {
    text: String,
    size_iu: i64,
    pen_iu: i64,
}

fn measure(f: &FieldSpec) -> Measured {
    let size_iu = if f.size_nm > Nm::ZERO { f.size_nm.get() / eda_model::units::SCH_IU_NM } else { DEFAULT_TEXT_SIZE_IU };
    let pen_iu = if f.bold { kiround(size_iu as f64 / 5.0) } else { default_pen_iu(size_iu) };
    Measured { text: f.shown_text(), size_iu, pen_iu }
}

/// Autoplace Fields for one symbol (`AUTOPLACER::DoAutoplace`): the anchor and the justification of each of `fields` (the visible ones that
/// allow it) on the sheet, horizontal text. Without `manual` this is the automatic mode (the side with no pins, else the one with the fewest);
/// with it the manual one: the sides where the fields would run over something drawn are left for last (`getCollidingSides`), and above or below
/// a symbol between horizontal wires the fields are spaced to fit between them (`fitFieldsBetweenWires`). `force` puts them on a side of the
/// symbol KiCad would not have chosen, `push` grid steps (50 mil) further from it: where the schematic needs the room the symbol's own side has
/// not got.
///
/// The person's [`AutoplacePrefs`] decide two things (`AUTOPLACER::m_allow_rejustify`, `m_align_to_grid`): with "Allow field autoplace to change justification" off a
/// field keeps the justification `page_just` gives it (on the sheet, as the field will be drawn: `GetHorizJustify` read through `IsHorizJustifyFlipped`), and with
/// "Always align autoplaced fields to the 50 mil grid" off the rows are the text's height and `FIELD_PADDING` apart and nothing is rounded to the grid.
#[allow(clippy::too_many_arguments)]
fn autoplace_page(geom: &SymbolGeom, at: Point, mirrored: bool, rot: u32, fields: &[&FieldSpec], page_just: &[Option<(TextJustify, TextVAlign)>], force: Option<(Side, i64)>, manual: Option<&Surroundings>) -> Vec<((f64, f64), TextJustify, TextVAlign)> {
    let prefs = autoplace_prefs();
    let metrics: Vec<Measured> = fields.iter().map(|f| measure(f)).collect();
    let sizes: Vec<(i64, i64)> = metrics
        .iter()
        .map(|m| {
            let (x0, y0, x1, y1) = text_box_iu(&m.text, m.size_iu, m.pen_iu, HJustify::Left, VJustify::Center);
            (x1 - x0, y1 - y0)
        })
        .collect();
    let fbox_w = sizes.iter().map(|s| s.0).max().unwrap_or(0);
    // `computeFBoxSize( aDynamic = true )`: each row its height rounded up to 50 mil, or its height and `FIELD_PADDING` when not aligned to the grid
    let fbox_h: i64 = sizes.iter().map(|s| if prefs.align_to_grid { round_n(s.1, GRID_IU, true) } else { s.1 + FIELD_PADDING }).sum();

    // r2 C-M4: `AUTOPLACER` skips a symbol's invisible pins (`pinsOnSide`, `getPinsBox`: `if( !each_pin->IsVisible() && !m_is_power_symbol ) continue;`), and
    // its body box (`GetBodyBoundingBox`, pins left out) still has the root of every visible pin ("the roots of the pins are always included")
    let shown_pins: Vec<&crate::symgeom::PinGeom> = geom.pins.iter().filter(|p| !p.hidden || geom.power).collect();
    let mut body = geom.body;
    for p in geom.pins.iter().filter(|p| !p.hidden) {
        let root = (p.tip.0 + p.orient.dir().0 * p.length, p.tip.1 + p.orient.dir().1 * p.length);
        body = Some(body.map_or(Rect::point(root), |b| b.merge_point(root)));
    }
    let body = body.unwrap_or(Rect::point((at.x.as_f64(), at.y.as_f64())));
    let (bx, by, bw, bh) = (iu(body.x0), iu(body.y0), iu(body.w()), iu(body.h()));
    let center = (bx + bw / 2, by + bh / 2);

    // the pins on each side, and the box of each side's pins
    let st = SymbolGeom::pin_style();
    let count = |s: Side| shown_pins.iter().filter(|p| pin_side(p.orient) == s).count();
    let mut order = [(Side::Right, count(Side::Right)), (Side::Top, count(Side::Top)), (Side::Left, count(Side::Left)), (Side::Bottom, count(Side::Bottom))];
    // `getPreferredSides`: "For power symbols, we generally want the label at the top first" (`m_is_power_symbol = !DoNetList()`), by the orientation's
    // angle (r2 C-M3); otherwise `h_mirrored` swaps right and left, and a long thin one prefers the top and bottom
    if geom.power {
        match rot % 360_000 {
            0 => {
                order.swap(0, 1);
                order.swap(1, 3);
            }
            90_000 => {
                order.swap(0, 2);
                order.swap(1, 2);
            }
            180_000 => order.swap(0, 3),
            270_000 => order.swap(1, 2),
            _ => {}
        }
    } else {
        if mirrored {
            order.swap(0, 2);
        }
        if bh > 0 && (bw as f64) / (bh as f64) > 3.0 {
            order.swap(0, 1);
            order.swap(1, 3);
        }
    }
    // `fieldBoxPlacement`: where the box the fields fill goes when they are on `side`, `push` grid steps further out
    let field_box_origin = |side: Side, npins: usize, push: i64| -> (i64, i64) {
        let sv = side.vec();
        let mut offs_x = (bw + fbox_w) / 2;
        let mut offs_y = (bh + fbox_h) / 2;
        if sv.0 != 0 {
            offs_x += HPADDING;
        } else if sv.1 != 0 {
            offs_y += VPADDING;
        }
        let fc = (center.0 + sv.0 * (offs_x + push * GRID_IU), center.1 + sv.1 * (offs_y + push * GRID_IU));
        let (mut fx, mut fy) = (fc.0 - fbox_w / 2, fc.1 - fbox_h / 2);
        if npins > 0 {
            let mut pins_box: Option<Rect> = None;
            for p in shown_pins.iter().filter(|p| pin_side(p.orient) == side) {
                let b = pin_bbox(p.tip, p.orient, p.length, &p.name, &p.number, &st, &st, &geom.texts);
                pins_box = Some(pins_box.map_or(b, |acc| acc.merge(b)));
            }
            if let Some(pb) = pins_box {
                if matches!(side, Side::Top | Side::Bottom) {
                    fx = iu(pb.x1) + HPADDING * 2 + push * GRID_IU;
                } else {
                    fy = iu(pb.y0) - (fbox_h + VPADDING * 2) - push * GRID_IU;
                }
            }
        }
        (fx, fy)
    };
    let fbox_at = |side: Side, npins: usize| -> IuBox {
        let (x, y) = field_box_origin(side, npins, 0);
        [x, y, x + fbox_w, y + fbox_h]
    };

    // `chooseSideForFields`: the most preferred side with no pins, else the most preferred of those with the fewest. In manual mode the sides that
    // collide with something are the last resort.
    let chosen = match force {
        Some((s, _)) => (s, count(s)),
        None => {
            let mut sides: Vec<(Side, usize)> = order.iter().rev().copied().collect();
            let mut fallback: (Side, u64) = (Side::Right, u64::MAX);
            if let Some(env) = manual {
                // `getCollidingSides`
                let mut colliding: Vec<(Side, Collision)> = Vec::new();
                for side in [Side::Right, Side::Top, Side::Left, Side::Bottom] {
                    let b = fbox_at(side, count(side));
                    let mut collision: Option<Collision> = None;
                    if let Some(area) = env.drawable {
                        let a = iu_box(area);
                        if !(a[0] <= b[0] && a[1] <= b[1] && b[2] <= a[2] && b[3] <= a[3]) {
                            collision = Some(Collision::Objects);
                        }
                    }
                    for c in env.colliders.iter().filter(|c| boxes_intersect(iu_box(c.rect), b)) {
                        collision = match c.wire {
                            Some((y0, y1)) if side.vec().0 == 0 => {
                                if y0 == y1 && collision != Some(Collision::Objects) {
                                    Some(Collision::HWires)
                                } else {
                                    Some(Collision::Objects)
                                }
                            }
                            _ => Some(Collision::Objects),
                        };
                    }
                    if let Some(c) = collision {
                        colliding.push((side, c));
                    }
                }
                fallback = choose_side_filtered(&mut sides, &colliding, Collision::Objects, fallback);
                fallback = choose_side_filtered(&mut sides, &colliding, Collision::HWires, fallback);
            }
            if let Some(&(s, _)) = sides.iter().rev().find(|(_, n)| *n == 0) {
                (s, 0)
            } else {
                for &(s, n) in sides.iter() {
                    if (n as u64) <= fallback.1 {
                        fallback = (s, n as u64);
                    }
                }
                (fallback.0, fallback.1.min(usize::MAX as u64) as usize)
            }
        }
    };
    let (side, npins) = chosen;
    let sv = side.vec();
    let push = force.map(|(_, p)| p).unwrap_or(0);

    let (fx, mut fy) = field_box_origin(side, npins, push);

    // `fitFieldsBetweenWires` (manual mode): above or below the symbol, between horizontal wires on the 100 mil grid
    let mut dynamic = true;
    if let Some(env) = manual {
        if matches!(side, Side::Top | Side::Bottom) {
            let b = [fx, fy, fx + fbox_w, fy + fbox_h];
            let hits: Vec<&Collider> = env.colliders.iter().filter(|c| boxes_intersect(iu_box(c.rect), b)).collect();
            if !hits.is_empty() {
                let mut offset = 0i64;
                let mut fits = true;
                for c in &hits {
                    let Some((y0, y1)) = c.wire else {
                        fits = false;
                        break;
                    };
                    if y0 != y1 {
                        fits = false;
                        break;
                    }
                    let this = (3 * WIRE_V_SPACING / 2) - ((y0.get() / eda_model::units::SCH_IU_NM) % WIRE_V_SPACING);
                    if offset == 0 {
                        offset = this;
                    } else if offset != this {
                        fits = false;
                        break;
                    }
                }
                if fits {
                    fy = round_n(fy, WIRE_V_SPACING, side == Side::Bottom);
                    dynamic = false;
                }
            }
        }
    }

    // move the fields
    let h_just = if npins > 0 {
        if matches!(side, Side::Top | Side::Bottom) {
            TextJustify::Left
        } else {
            TextJustify::Center
        }
    } else {
        match sv.0 {
            1 => TextJustify::Left,
            -1 => TextJustify::Right,
            _ => TextJustify::Center,
        }
    };
    let mut acc = fy;
    let mut out = Vec::new();
    for (i, &(_, h)) in sizes.iter().enumerate() {
        // `if( m_allow_rejustify ) justifyField( .. )`: the side's justification and centred vertically; else the field's own
        let (hj, vj) = if prefs.allow_rejustify { (h_just, TextVAlign::Center) } else { page_just.get(i).copied().flatten().unwrap_or((h_just, TextVAlign::Center)) };
        // `fieldHPlacement`
        let mut x = match hj {
            TextJustify::Left => fx,
            TextJustify::Center => fx + fbox_w / 2,
            TextJustify::Right => fx + fbox_w,
        };
        // `fieldVPlacement`
        let (padding, height) = if !dynamic {
            (WIRE_V_SPACING / 2, WIRE_V_SPACING / 2)
        } else if prefs.align_to_grid {
            (round_n(h, GRID_IU, true) - h, h)
        } else {
            (FIELD_PADDING, h)
        };
        let mut y = acc + padding / 2 + height / 2;
        acc += padding + height;
        if prefs.align_to_grid {
            if sv.0 != 0 {
                x = round_n(x, GRID_IU, sv.0 >= 0);
            }
            if sv.1 != 0 {
                y = round_n(y, GRID_IU, sv.1 >= 0);
            }
        }
        out.push((((x * eda_model::units::SCH_IU_NM) as f64, (y * eda_model::units::SCH_IU_NM) as f64), hj, vj));
    }
    out
}

/// The justification a field with the placement's own (`h`, `v`, in the item's frame) shows on the sheet once Autoplace Fields has turned it to read horizontally
/// (`SetTextAngle( m_field_angle )` and `IsHorizJustifyFlipped` / `IsVertJustifyFlipped`): what `fieldHPlacement` places it by when it keeps its justification.
fn page_justify(at: Point, rot: u32, mirrored: bool, width: f64, h: TextJustify, v: TextVAlign) -> (TextJustify, TextVAlign) {
    let stored_vertical = Lin::of_symbol(rot, mirrored).swaps_axes();
    let p = FieldPlacement { angle: if stored_vertical { 90_000 } else { 0 }, h, v, ..FieldPlacement::at_origin("") };
    let f = page_field(at, rot, mirrored, width, &p, "");
    let hj = match f.h {
        HJustify::Left => TextJustify::Left,
        HJustify::Center => TextJustify::Center,
        HJustify::Right => TextJustify::Right,
    };
    let vj = match f.v {
        VJustify::Top => TextVAlign::Top,
        VJustify::Center => TextVAlign::Center,
        VJustify::Bottom => TextVAlign::Bottom,
    };
    (hj, vj)
}

/// The placements Autoplace Fields gives a symbol's fields, in the symbol's own frame: one per spec, in order. A hidden field takes the
/// reference's place.
pub fn autoplace_symbol(sym: &SymbolInstance, geom: &SymbolGeom, specs: &[FieldSpec]) -> Vec<FieldPlacement> {
    place_fields(sym, geom, specs, &[], None, None)
}

/// [`autoplace_symbol`] in the manual mode the Autoplace Fields command runs (`AUTOPLACE_MANUAL`): the fields keep clear of `around`. A field
/// that does not allow autoplacement keeps the placement `kept` has for it.
pub fn autoplace_symbol_manual(sym: &SymbolInstance, geom: &SymbolGeom, specs: &[FieldSpec], kept: &[FieldPlacement], around: &Surroundings) -> Vec<FieldPlacement> {
    place_fields(sym, geom, specs, kept, None, Some(around))
}

/// The placements of the fields named by `specs`: the fields that are shown and allow it are placed, a field that does not allow it keeps its
/// placement in `kept`, a hidden one takes the first placed one's place.
fn place_fields(sym: &SymbolInstance, geom: &SymbolGeom, specs: &[FieldSpec], kept: &[FieldPlacement], force: Option<(Side, i64)>, manual: Option<&Surroundings>) -> Vec<FieldPlacement> {
    // `m_is_power_symbol = !schSymbol->IsInNetlist()`, `m_isInNetlist = !ref.StartsWith( wxT( "#" ) )`: a `#LOGO` is placed as a power symbol is (r3 C3-L4)
    if sym.id.starts_with('#') != geom.power {
        let mut g = geom.clone();
        g.power = sym.id.starts_with('#');
        return place_fields_of(sym.at, sym.rot, sym.mirrored, sym.mirror_y, &g, specs, kept, force, manual);
    }
    place_fields_of(sym.at, sym.rot, sym.mirrored, sym.mirror_y, geom, specs, kept, force, manual)
}

/// [`place_fields`] of a symbol at `at`, turned and mirrored so.
#[allow(clippy::too_many_arguments)]
fn place_fields_of(at: Point, sym_rot: u32, sym_mirrored: bool, sym_mirror_y: bool, geom: &SymbolGeom, specs: &[FieldSpec], kept: &[FieldPlacement], force: Option<(Side, i64)>, manual: Option<&Surroundings>) -> Vec<FieldPlacement> {
    // `AUTOPLACER` takes `GetFields( m_fields, aVisibleOnly = true )`, which skips a field that is hidden or has no text
    // (`if( !field.IsVisible() || field.GetText().IsEmpty() ) continue;`): an empty field takes no row of the box
    let movable: Vec<&FieldSpec> = specs.iter().filter(|s| s.visible && s.can_autoplace && !s.text.is_empty()).collect();
    let (rot, mirrored) = crate::symgeom::kicad_turn(sym_rot, sym_mirrored, sym_mirror_y);
    // `getPreferredSides`' `h_mirrored`: `GetOrientation()` has `SYM_MIRROR_X` at 0 or 180 degrees, which of the twelve orientations (the first that
    // gives the matrix) is the one that flips top and bottom alone -- a half turn and a left-right mirror, folded
    let h_mirrored = (rot, mirrored) == (180_000, true);
    let page_just: Vec<Option<(TextJustify, TextVAlign)>> = movable.iter().map(|s| s.just.map(|(h, v)| page_justify(at, rot, mirrored, geom.width, h, v))).collect();
    let placed = autoplace_page(geom, at, h_mirrored, rot, &movable, &page_just, force, manual);
    let style = |mut p: FieldPlacement, spec: &FieldSpec| {
        p.size_nm = spec.size_nm;
        p.bold = spec.bold;
        p.italic = spec.italic;
        p.name_shown = spec.name_shown;
        p.no_autoplace = !spec.can_autoplace;
        p
    };
    let mut by_name = std::collections::BTreeMap::new();
    for (spec, (anchor, h, v)) in movable.iter().zip(placed) {
        by_name.insert(spec.name.clone(), style(local_placement(at, rot, mirrored, geom.width, &spec.name, anchor, h, v, true), spec));
    }
    let first = movable.first().and_then(|s| by_name.get(&s.name)).cloned();
    specs
        .iter()
        .map(|s| {
            if let Some(p) = by_name.get(&s.name) {
                return p.clone();
            }
            if s.visible && !s.can_autoplace {
                if let Some(p) = kept.iter().find(|p| p.name == s.name) {
                    return style(p.clone(), s);
                }
            }
            let mut p = first.clone().or_else(|| kept.iter().find(|p| p.name == s.name).cloned()).unwrap_or(FieldPlacement { h: TextJustify::Left, visible: false, ..FieldPlacement::at_origin(&s.name) });
            p.name = s.name.clone();
            p.visible = s.visible;
            style(p, s)
        })
        .collect()
}

/// How far (in 50 mil steps) the fields are pushed out from a side they are tried on when the symbol's own sides have no room.
const MAX_FIELD_PUSH: i64 = 4;

/// Every way the fields of a symbol can be placed, the one Autoplace Fields gives first, then each side in KiCad's order of preference,
/// then each pushed further out.
pub fn placement_candidates(sym: &SymbolInstance, geom: &SymbolGeom, specs: &[FieldSpec]) -> Vec<Vec<FieldPlacement>> {
    let mut out = vec![place_fields(sym, geom, specs, &[], None, None)];
    for push in 0..=MAX_FIELD_PUSH {
        for side in [Side::Right, Side::Top, Side::Left, Side::Bottom] {
            let c = place_fields(sym, geom, specs, &[], Some((side, push)), None);
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

/// The placements of a symbol's fields, in the order of `specs`: the ones the section keeps for it, else Autoplace Fields'.
pub fn symbol_placements(sch: &SchematicSection, sym: &SymbolInstance, geom: &SymbolGeom, specs: &[FieldSpec]) -> Vec<FieldPlacement> {
    let stored = sch.field_layout.get(&field_key(&sym.id, sym.unit));
    let complete = stored.is_some_and(|s| specs.iter().all(|sp| s.iter().any(|p| p.name == sp.name)));
    let auto = if complete { Vec::new() } else { autoplace_symbol(sym, geom, &specs_styled(specs.to_vec(), stored.map(|s| s.as_slice()))) };
    specs
        .iter()
        .map(|spec| stored.and_then(|s| s.iter().find(|p| p.name == spec.name)).or_else(|| auto.iter().find(|p| p.name == spec.name)).cloned().expect("every spec has a placement"))
        .collect()
}

/// The fields of a placed symbol on the sheet: the placements the section keeps for it, else Autoplace Fields', the specs' texts, in order.
pub fn symbol_fields(sch: &SchematicSection, sym: &SymbolInstance, part: Option<&Part>, resolved: Option<&LibSymbol>, geom: &SymbolGeom) -> Vec<PageField> {
    let specs = symbol_specs_in(sch, sym, part, resolved.map(|r| r.datasheet.as_str()).unwrap_or(""));
    let placements = symbol_placements(sch, sym, geom, &specs);
    let (rot, mirrored) = crate::symgeom::kicad_turn(sym.rot, sym.mirrored, sym.mirror_y);
    specs.iter().zip(placements.iter()).map(|(spec, p)| page_field(sym.at, rot, mirrored, geom.width, p, &spec.text)).collect()
}

/// The Reference and Value of a symbol (the fields that are shown) where the section keeps their placements; `None` for a symbol it keeps none
/// for (a drawing from before fields had places of their own).
pub fn stored_visible_fields(sch: &SchematicSection, sym: &SymbolInstance, part: &Part, resolved: Option<&LibSymbol>) -> Option<Vec<PageField>> {
    // A sheet read from a KiCad file keeps the places of its symbols' user-defined fields and no others (its symbols are placed by their own origin, which the
    // field geometry here is not measured from): its Reference and Value are not where these would put them.
    if sch.imported_from_kicad || !sch.field_layout.contains_key(&field_key(&sym.id, sym.unit)) {
        return None;
    }
    let mut sym = sym.clone();
    if sym.lib_id.is_empty() {
        sym.lib_id = format!("eda:{}", sym.id);
    }
    let geom = SymbolGeom::of_in(sch, &sym, part, resolved);
    Some(symbol_fields(sch, &sym, Some(part), resolved, &geom).into_iter().filter(|f| f.visible && !f.text.is_empty()).collect())
}

/// The box a shown field's text takes on the sheet, in millimetres.
pub fn field_box_mm(f: &PageField) -> crate::geometry::TextBox {
    let r = field_rect(f);
    crate::geometry::TextBox { x0: r.x0.mm(), y0: r.y0.mm(), x1: r.x1.mm(), y1: r.y1.mm() }
}

/// The box a field's text takes on the sheet as eeschema measures it (`SCH_FIELD::GetBoundingBox`), whole nanometres: the text as it is shown, in its own
/// size and pen, justified against its anchor, turned a quarter when it runs up the sheet.
pub fn field_rect(f: &PageField) -> crate::hier::kit::Rect {
    crate::hier::kit::text_rect_styled(&f.shown_text(), f.at, &f.style(), f.vertical)
}

// -------------------------------------------------------------------------------------------------- power symbols

/// Where a power symbol's Value is: Autoplace Fields', as for any symbol (`SCH_DRAWING_TOOLS::PlaceSymbol` and a turn run `AutoplaceFields( screen,
/// AUTOPLACE_AUTO )`, r2 C-M3), with the power case of `AUTOPLACER::getPreferredSides` ("we generally want the label at the top first": top, bottom,
/// left, right unturned), its hidden pin counted (`pinsOnSide`) and the 50 mil grid: 5.08 mm below a ground symbol, above a supply, 3.81 mm to the left of a
/// supply turned a quarter (KiCad's QA schematics' `(fields_autoplaced yes)` power symbols). A PWR_FLAG's Value is shown, as its library has it. The
/// symbol's origin is taken to be its pin (every power library symbol has its pin there).
pub fn power_value_placement(ps: &PowerSymbol, lib_id: &str) -> FieldPlacement {
    let Some(lib) = eda_model::symbol::builtin(lib_id) else { return FieldPlacement::at_origin("Value") };
    let geom = SymbolGeom::of_origin_symbol(ps.at, ps.rot, &lib);
    let specs = [FieldSpec::new("Value", ps.net.clone(), true)];
    place_fields_of(ps.at, ps.rot, false, false, &geom, &specs, &[], None, None).into_iter().next().unwrap_or_else(|| FieldPlacement::at_origin("Value"))
}

/// The user-defined fields of a power symbol (`SchExtras::power_props`: Symbol Properties' rows after the mandatory ones), as specs in their order: the text, and
/// whether the field is shown and italic as the power symbol keeps them; the rest of the look is the stored placement's.
pub fn power_user_specs(sch: &SchematicSection, ps: &PowerSymbol) -> Vec<FieldSpec> {
    sch.extras.power_props.get(&ps.id).map(|p| p.fields.iter().filter(|f| !is_standard_field(&f.name)).map(|f| FieldSpec { italic: f.italic, ..FieldSpec::new(&f.name, f.text.clone(), f.visible) }).collect()).unwrap_or_default()
}

/// Autoplace Fields of a power symbol over `specs` (`SCH_SYMBOL::AutoplaceFields`, the power case of `AUTOPLACER::getPreferredSides`): the placements in the
/// order of `specs`; a hidden field, or one with no text, takes the first placed field's place, as [`place_fields_of`] gives it.
pub fn power_autoplaced(ps: &PowerSymbol, specs: &[FieldSpec]) -> Vec<FieldPlacement> {
    let Some(lib) = eda_model::symbol::builtin(&ps.lib_id) else { return specs.iter().map(|s| FieldPlacement { visible: s.visible, ..FieldPlacement::at_origin(&s.name) }).collect() };
    let geom = SymbolGeom::of_origin_symbol(ps.at, ps.rot, &lib);
    place_fields_of(ps.at, ps.rot, false, false, &geom, specs, &[], None, None)
}

/// The placements of a power symbol's fields in its own frame (origin at its pin), with the text each shows: the Reference, hidden, the Value, the net it
/// asserts, and its user-defined fields (`SchExtras::power_props`). What the `.kicad_sch` file keeps for a power symbol it writes turned. A user field the sheet
/// keeps no placement for is where Autoplace Fields puts it beside the Value (`DIALOG_SYMBOL_PROPERTIES`' OK runs `AutoplaceFields` on a symbol whose fields are
/// autoplaced, as a placed power symbol's are: `PlaceSymbol`'s `AUTOPLACE_AUTO`); it is shown and italic as the power symbol keeps it (UI-LEFT-2 SS7: the user
/// fields were written at the anchor and never drawn).
pub fn power_placements(sch: &SchematicSection, ps: &PowerSymbol) -> Vec<(FieldPlacement, String)> {
    let stored = sch.field_layout.get(&ps.id);
    let stored_of = |name: &str| stored.and_then(|s| s.iter().find(|p| p.name == name)).cloned();
    let users = power_user_specs(sch, ps);
    let value = stored_of("Value").unwrap_or_else(|| power_value_placement(ps, &ps.lib_id));
    let reference = stored_of("Reference").unwrap_or(FieldPlacement { visible: false, ..FieldPlacement::at_origin("Reference") });
    if users.is_empty() {
        return vec![(reference, ps.id.clone()), (value, ps.net.clone())];
    }
    // Autoplace Fields over the Value as it is shown and the user fields (`AUTOPLACER` stacks every shown field), each styled as the sheet keeps it
    let styled = |sp: FieldSpec| match stored_of(&sp.name) {
        Some(p) => FieldSpec { visible: sp.visible, italic: sp.italic, ..sp.styled_by(&p) },
        None => sp,
    };
    let mut specs = vec![FieldSpec::new("Value", ps.net.clone(), true).styled_by(&value)];
    specs.extend(users.into_iter().map(styled));
    let auto = power_autoplaced(ps, &specs);
    let mut out = vec![(reference, ps.id.clone())];
    for (sp, home) in specs.iter().zip(auto) {
        let mut p = stored_of(&sp.name).unwrap_or(home);
        p.name = sp.name.clone();
        p.visible = sp.visible;
        if sp.name != "Value" {
            p.italic = sp.italic;
        }
        out.push((p, sp.text.clone()));
    }
    out
}

/// The fields of a power symbol on the sheet: its Value (the net it asserts) where the placements put it, its Reference hidden.
pub fn power_fields(sch: &SchematicSection, ps: &PowerSymbol) -> Vec<PageField> {
    power_placements(sch, ps).iter().map(|(p, text)| page_field(ps.at, ps.rot, false, 0.0, p, text)).collect()
}

// ------------------------------------------------------------------------------------------------------ sheets

/// `SCH_SHEET::AutoplaceFields`: the name above the sheet's top-left corner, the file below its bottom-left, both left-justified, a
/// margin of half the text from the border (the name) or two fifths (the file).
pub fn sheet_placements(sheet: &SheetInstance) -> Vec<FieldPlacement> {
    let border = 762 + 4; // half the 6 mil pen, plus 4 internal units
    let name_margin = ((border + (DEFAULT_TEXT_SIZE_IU as f64 * 0.5).round() as i64) * eda_model::units::SCH_IU_NM) as f64;
    let file_margin = ((border + (DEFAULT_TEXT_SIZE_IU as f64 * 0.4).round() as i64) * eda_model::units::SCH_IU_NM) as f64;
    vec![
        FieldPlacement { dy: -Nm::kiround(name_margin), h: TextJustify::Left, v: TextVAlign::Bottom, ..FieldPlacement::at_origin("Sheetname") },
        FieldPlacement { dy: sheet.size.1 + Nm::kiround(file_margin), h: TextJustify::Left, v: TextVAlign::Top, ..FieldPlacement::at_origin("Sheetfile") },
    ]
}

/// The sheet's Sheetname and Sheetfile fields on `sch`, a screen beside the root (or one whose sheets already name their files as it does: the writer's).
pub fn sheet_fields(sch: &SchematicSection, sheet: &SheetInstance) -> Vec<PageField> {
    sheet_fields_on(sch, sheet, "")
}

/// [`sheet_fields`] on the screen `placing_key`: the Sheetfile is the file's own text, the screen's key as that screen names it
/// (`eda_model::sheet_list::sheet_file_text`, `SCH_SHEET::GetFileName`), not the key from the root's folder.
pub fn sheet_fields_on(sch: &SchematicSection, sheet: &SheetInstance, placing_key: &str) -> Vec<PageField> {
    let stored = sch.field_layout.get(&sheet.id);
    let auto = sheet_placements(sheet);
    let file = eda_model::sheet_list::sheet_file_text(placing_key, &sheet.file);
    [("Sheetname", sheet.name.as_str()), ("Sheetfile", file.as_str())]
        .iter()
        .map(|(name, text)| {
            let p = stored.and_then(|s| s.iter().find(|p| p.name == *name)).or_else(|| auto.iter().find(|p| p.name == *name)).cloned().expect("a placement for each sheet field");
            page_field(sheet.at, 0, false, 0.0, &p, text)
        })
        .collect()
}

/// A sheet's user fields on the page (`SCH_SHEET::GetFields()` past Sheetname and Sheetfile), in their order: each where Sheet Properties put it
/// (`SchExtras::sheet_field_places`: the offset from the sheet's corner, the angle, the justification; none is a new field's place, the corner, centred,
/// horizontal) with its own size, bold, italic, shown name and visibility (`SchExtras::sheet_fields`). UI-LEFT-2 SS15.
pub fn sheet_user_fields(sch: &SchematicSection, sheet: &SheetInstance) -> Vec<PageField> {
    let places = sch.extras.sheet_field_places.get(&sheet.id);
    sch.extras
        .sheet_fields
        .get(&sheet.id)
        .into_iter()
        .flatten()
        .map(|f| {
            let at = places.and_then(|p| p.get(&f.name)).copied().unwrap_or_default();
            let p = FieldPlacement { dx: at.dx, dy: at.dy, angle: at.angle, h: at.h, v: at.v, visible: f.visible, size_nm: f.size_nm, bold: f.bold, italic: f.italic, name_shown: f.name_shown, ..FieldPlacement::at_origin(&f.name) };
            page_field(sheet.at, 0, false, 0.0, &p, &f.text)
        })
        .collect()
}

/// How much of `a` lies inside `b` (square nanometres), the edges trimmed by a hair so boxes that only touch are not counted.
fn overlap_area(a: crate::hier::kit::Rect, b: crate::hier::kit::Rect) -> i128 {
    const HAIR: Nm = Nm::new(30_000);
    let w = (a.x1 - HAIR).min(b.x1 - HAIR) - (a.x0 + HAIR).max(b.x0 + HAIR);
    let h = (a.y1 - HAIR).min(b.y1 - HAIR) - (a.y0 + HAIR).max(b.y0 + HAIR);
    if w > Nm::ZERO && h > Nm::ZERO {
        w.area(h)
    } else {
        0
    }
}

/// A symbol whose fields are waiting to be placed: each way of placing them, and the boxes the way it is at now has.
struct Pending {
    key: String,
    /// where the owner is and how it is turned and mirrored: (at, rot, mirrored, mirror_y)
    place: (Point, u32, bool, bool),
    geom: SymbolGeom,
    specs: Vec<FieldSpec>,
    candidates: Vec<Vec<FieldPlacement>>,
    pick: usize,
    /// the owner's own obstacle, which its fields do not avoid (a power symbol's: its glyph with its Value where Autoplace Fields puts it)
    own: Option<crate::hier::kit::Rect>,
}

impl Pending {
    /// The boxes of the visible fields placed as candidate `c` has them.
    fn boxes(&self, c: usize) -> Vec<crate::hier::kit::Rect> {
        self.specs
            .iter()
            .zip(self.candidates[c].iter())
            .filter(|(spec, p)| spec.visible && p.visible && !spec.text.is_empty())
            .map(|(spec, p)| {
                let (at, rot, mirrored, mirror_y) = self.place;
                let (rot, mirrored) = crate::symgeom::kicad_turn(rot, mirrored, mirror_y);
                let f = page_field(at, rot, mirrored, self.geom.width, p, &spec.text);
                field_rect(&f)
            })
            .collect()
    }
}

/// Give every symbol, power symbol and sheet of a section that has no placements the ones KiCad's Autoplace Fields would: what a
/// derivation stores, so the drawing carries its own field geometry. Items that already have an entry keep it. Where those fields would
/// run over something drawn on the sheet (a wire that passes the symbol, a label, the next symbol), the fields take the nearest other
/// place that is free: another side of the symbol, further out.
pub fn fill_layout(sch: &mut SchematicSection, model: &eda_model::ConstraintModel) {
    let mut add: Vec<(String, Vec<FieldPlacement>)> = Vec::new();
    let mut pending: Vec<Pending> = Vec::new();
    // the fields of the symbols that keep theirs are drawn where they are
    let mut fixed: Vec<crate::hier::kit::Rect> = Vec::new();
    for sym in &sch.symbols {
        let key = field_key(&sym.id, sym.unit);
        let Some(part) = model.part(&sym.id) else { continue };
        let lib_id = if sym.lib_id.is_empty() { format!("eda:{}", sym.id) } else { sym.lib_id.clone() };
        let resolved = model.real_symbol_in_style(&lib_id, part, sch.body_style_of(sym));
        let mut sym = sym.clone();
        sym.lib_id = lib_id;
        let geom = SymbolGeom::of_in(sch, &sym, part, resolved.as_ref());
        if sch.field_layout.contains_key(&key) {
            for f in symbol_fields(sch, &sym, Some(part), resolved.as_ref(), &geom) {
                if f.visible && !f.text.is_empty() {
                    fixed.push(field_rect(&f));
                }
            }
            continue;
        }
        let specs = symbol_specs_in(sch, &sym, Some(part), resolved.as_ref().map(|r| r.datasheet.as_str()).unwrap_or(""));
        let candidates = placement_candidates(&sym, &geom, &specs);
        pending.push(Pending { key, place: (sym.at, sym.rot, sym.mirrored, sym.mirror_y), geom, specs, candidates, pick: 0, own: None });
    }
    // A power symbol's Value: where Autoplace Fields puts it ([`power_value_placement`]), else, where that runs over something the derivation drew next
    // to it, the nearest other side that is free, as for a symbol's fields. A derivation's flag shows no Value: standing on a pin's end beside the rail's
    // own symbol it says nothing about the net, and its Value would run over that symbol (a derivation's choice, as a user hides a field; KiCad's library
    // shows it, and so does a flag placed in the studio).
    for ps in &sch.power_symbols {
        if sch.field_layout.contains_key(&ps.id) {
            continue;
        }
        let flag = ps.lib_id.ends_with(":PWR_FLAG");
        let Some(lib) = eda_model::symbol::builtin(&ps.lib_id).filter(|_| !flag) else {
            let mut placed: Vec<FieldPlacement> = power_placements(sch, ps).into_iter().map(|(p, _)| p).collect();
            for p in placed.iter_mut().filter(|p| p.name == "Value") {
                p.visible = !flag;
            }
            add.push((ps.id.clone(), placed));
            continue;
        };
        let geom = SymbolGeom::of_origin_symbol(ps.at, ps.rot, &lib);
        let specs = vec![FieldSpec::new("Reference", ps.id.clone(), false), FieldSpec::new("Value", ps.net.clone(), true)];
        let mut candidates = vec![place_fields_of(ps.at, ps.rot, false, false, &geom, &specs, &[], None, None)];
        for push in 0..=MAX_FIELD_PUSH {
            for side in [Side::Top, Side::Bottom, Side::Left, Side::Right] {
                let mut c = place_fields_of(ps.at, ps.rot, false, false, &geom, &specs, &[], Some((side, push)), None);
                // the Reference stays hidden at the pin
                c[0] = FieldPlacement { visible: false, ..FieldPlacement::at_origin("Reference") };
                if !candidates.contains(&c) {
                    candidates.push(c);
                }
            }
        }
        candidates[0][0] = FieldPlacement { visible: false, ..FieldPlacement::at_origin("Reference") };
        pending.push(Pending { key: ps.id.clone(), place: (ps.at, ps.rot, false, false), geom, specs, candidates, pick: 0, own: Some(crate::hier::kit::power_rect(ps.at, ps.rot, &ps.net, &ps.lib_id)) });
    }
    if !pending.is_empty() {
        let obstacles = crate::obstacles::of_section(sch, model);
        let cost = |boxes: &[crate::hier::kit::Rect], others: &[crate::hier::kit::Rect], own: Option<crate::hier::kit::Rect>| -> i128 {
            boxes.iter().map(|b| obstacles.iter().filter(|o| Some(o.rect) != own).map(|o| overlap_area(*b, o.rect)).sum::<i128>() + others.iter().map(|o| overlap_area(*b, *o)).sum::<i128>()).sum()
        };
        for i in 0..pending.len() {
            // the boxes of every other symbol's fields, where they are for now
            let others: Vec<crate::hier::kit::Rect> = fixed.iter().copied().chain(pending.iter().enumerate().filter(|(j, _)| *j != i).flat_map(|(_, p)| p.boxes(p.pick))).collect();
            let mut best = (cost(&pending[i].boxes(0), &others, pending[i].own), 0usize);
            if best.0 > 0 {
                for c in 1..pending[i].candidates.len() {
                    let k = cost(&pending[i].boxes(c), &others, pending[i].own);
                    if k < best.0 {
                        best = (k, c);
                        if k == 0 {
                            break;
                        }
                    }
                }
            }
            pending[i].pick = best.1;
        }
    }
    for p in pending {
        add.push((p.key, p.candidates[p.pick].clone()));
    }
    for sheet in &sch.sheets {
        if !sheet.id.is_empty() && !sch.field_layout.contains_key(&sheet.id) {
            add.push((sheet.id.clone(), sheet_placements(sheet)));
        }
    }
    // the fields a derivation places are where Autoplace Fields put them (`SCH_SYMBOL::AutoplaceFields( AUTOPLACE_AUTO )` when a symbol is placed): a
    // later turn of the symbol, or an edit of a field's text, places them again
    for (key, _) in &add {
        sch.extras.fields_autoplaced.entry(key.clone()).or_insert(eda_model::sch_extras::AutoplaceAlgo::Auto);
    }
    sch.field_layout.extend(add);
}

#[allow(dead_code)]
fn text_style_for(f: &PageField) -> TextStyle {
    TextStyle::new(f.h, f.v)
}

#[cfg(test)]
mod tests;
