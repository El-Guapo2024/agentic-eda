//! Footprints on the board as editable objects: the text of their fields, their attributes and the edits of their pads.
//!
//! KiCad keeps all of this on the `FOOTPRINT` itself -- the Reference and Value `PCB_FIELD`s, any user fields, the attribute
//! bits (`FP_SMD`, `FP_DNP` ...), the `PAD`s' own shape, hole and margins. Here a placed footprint is a pose (`FootprintInstance`)
//! of a part whose pads come from a library definition shared by every instance, so what one instance changes is an *edit*
//! laid over it: [`FootprintEdit`], one per footprint, in `DrawingsSection::footprint_edits` (the same "design.json wins over
//! the frozen intent" arrangement as `board_parts` and `rules`). An edit that was never made is absent, and the footprint is
//! written the way it always was.
//!
//! # Field geometry
//!
//! A field's position and angle are stored **in the footprint's own frame**, the frame its pads are in (`Pad::at`): the
//! footprint as seen from the top, un-rotated, so moving, turning and flipping a footprint need no change here (KiCad moves
//! the fields along with it; this model never has to). Only the layer is absolute (`F.SilkS`, `B.Fab` ...) and the mirror flag
//! belongs to the side, so a flip turns the layer over and toggles the flag, as `PCB_TEXT::Flip` does. The `.kicad_pcb` stores a
//! field's position relative to its footprint but un-rotated by the footprint's orientation, with its angle absolute
//! (`PCB_IO_KICAD_SEXPR::format( PCB_TEXT )`); [`FieldLayout::file_position`] and [`FieldLayout::file_angle_deg`] are the way
//! across, and `eda_kicad`'s importer takes the same way back.
//!
//! # Pad edits
//!
//! A [`PadEdit`] changes one pad of one footprint (the k-th pad that carries a number, as the studio names it `REF.NUM#k`):
//! the shape, size, hole, offset, corner radius, a trapezoid's delta, a chamfered rectangle's ratio and corners, a custom pad's
//! basic shapes and the mask/paste margins of `dialog_pad_properties.cpp`. The pad's own clearance and
//! its zone connection, thermal relief gap, spoke width and angle are the zone filler's overlay (`DrawingsSection::zone_overrides`,
//! `Cmd::SetPadZoneOverrides`), not repeated here: a pad has one clearance.
//! [`patched_footprint`] lays the edits on a library footprint; `ConstraintModel::instance_footprints` carries the result so
//! every reader of `footprint_of` (the gates, the router, the exports) sees the pad as edited. What the engine's [`Pad`] has no
//! field for (the margins) is read from the edit by the `.kicad_pcb` writer.
//!
//! # 3D models
//!
//! [`FootprintEdit::models3d`] is the footprint's whole list of `(model ...)` entries when the 3D Models tab of Footprint Properties set it ([`crate::fp_models`]); [`edited_footprint`]
//! lays it over the library footprint beside the pad edits. `None` is the footprint's own list, which an update from the library brings.

use crate::footprint::{to_board, Footprint, Model3d, Pad, PadCustom, PadKind, PadShape};
use crate::ir::{ChamferCorners, Design, FootprintInstance, LabelSide, Millideg, Point, Side, Nm};
use serde::{Deserialize, Serialize};

/// The mandatory fields' names, as `PCB_FIELD::GetCanonicalName` gives them.
pub const REFERENCE: &str = "Reference";
pub const VALUE: &str = "Value";

fn d_true() -> bool {
    true
}
fn d_one() -> u32 {
    1
}
fn is_one(n: &u32) -> bool {
    *n == 1
}
fn is_zero(n: &i64) -> bool {
    *n == 0
}
fn is_zero_i8(n: &i8) -> bool {
    *n == 0
}
fn is_false(b: &bool) -> bool {
    !*b
}
fn is_true(b: &bool) -> bool {
    *b
}

/// One field of a footprint as laid out on the board: a `PCB_FIELD`'s `EDA_TEXT` attributes (`PCB_FIELDS_GRID_TABLE`'s columns
/// and the text rows of the Properties panel). See the module doc for the frame `at` and `angle` are in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldLayout {
    /// The text's anchor, in the footprint's own frame (the frame of `Pad::at`), nm.
    pub at: Point,
    /// The text's angle in that frame, millidegrees, counter-clockwise on the screen as KiCad's text angles are. On a bottom-side
    /// footprint the frame is mirrored, and so is the sense of the angle: see [`FieldLayout::file_angle_deg`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub angle: i64,
    /// `(width, height)` of a glyph, nm (`GetTextWidth`, `GetTextHeight`).
    #[serde(deserialize_with = "crate::units::de")]
    pub size: (Nm, Nm),
    /// Stroke width, nm; 0 is KiCad's auto thickness (no `(thickness ..)` written).
    #[serde(default)]
    #[serde(deserialize_with = "crate::units::de")]
    pub thickness: Nm,
    /// The layer the text is drawn on: `F.SilkS`, `B.Fab`, `Cmts.User` ... absolute, not relative to the footprint's side.
    pub layer: String,
    /// "Show" (`PCB_FIELD::IsVisible`); a hidden field is written `(hide yes)`.
    #[serde(default = "d_true", skip_serializing_if = "is_true")]
    pub visible: bool,
    /// Horizontal justification: `-1` left, `0` centre, `1` right.
    #[serde(default, skip_serializing_if = "is_zero_i8")]
    pub halign: i8,
    /// Vertical justification: `-1` top, `0` centre, `1` bottom.
    #[serde(default, skip_serializing_if = "is_zero_i8")]
    pub valign: i8,
    /// "Mirrored" (`EDA_TEXT::IsMirrored`): the glyphs are drawn mirrored, as text on a back layer is.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mirror: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    /// "Keep upright" (`PCB_TEXT::IsKeepUpright`): written as `(unlocked yes)` when off.
    #[serde(default = "d_true", skip_serializing_if = "is_true")]
    pub keep_upright: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub knockout: bool,
    /// The text shown, when it is not the footprint's reference (Reference field) or the part's value (Value field). Set on a
    /// copy that keeps the original's reference (Create Array's "Keep original reference designators"): its id is unique,
    /// the text it shows is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `(font (face ..))`: the outline font the field is set in (`EDA_TEXT::GetFontName`); `None` is KiCad's stroke font ("KiCad Font"), the only one
    /// the studio draws. Set by Edit Text & Graphics Properties' Font (`DIALOG_GLOBAL_EDIT_TEXT_AND_GRAPHICS::processItem`'s `SetFont`), read and written
    /// with the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face: Option<String>,
}

impl FieldLayout {
    /// A field with KiCad's text defaults (`BOARD_DESIGN_SETTINGS` for silkscreen: 1 mm, 0.15 mm), at `at` on `layer`.
    pub fn new(at: Point, layer: &str) -> Self {
        FieldLayout {
            at,
            angle: 0,
            size: (Nm::new(1_000_000), Nm::new(1_000_000)),
            thickness: Nm::new(150_000),
            layer: layer.to_string(),
            visible: true,
            halign: 0,
            valign: 0,
            mirror: layer.starts_with("B."),
            bold: false,
            italic: false,
            keep_upright: true,
            knockout: false,
            text: None,
            face: None,
        }
    }

    /// `+1` for a top-side footprint, `-1` for a bottom-side one: the sense of angles in its frame.
    fn sense(side: Side) -> i64 {
        if side == Side::Bottom {
            -1
        } else {
            1
        }
    }

    /// The anchor as the `.kicad_pcb` stores it: relative to the footprint, un-rotated, in the file's frame, which does not mirror
    /// a bottom-side footprint (so x is negated, as a pad's is).
    pub fn file_position(&self, side: Side) -> (Nm, Nm) {
        (if side == Side::Bottom { -self.at.x } else { self.at.x }, self.at.y)
    }

    /// The angle as the `.kicad_pcb` stores it: absolute, in degrees, counter-clockwise. `fp_rot` is the footprint's `rot`
    /// (clockwise millidegrees); its file angle is `-fp_rot`. A bottom-side footprint's frame is mirrored, so the field's own
    /// angle turns the other way (the same sense flip `pad_file_angle` applies to a pad's own rotation).
    pub fn file_angle_deg(&self, side: Side, fp_rot: Millideg) -> f64 {
        norm_deg((Self::sense(side) * self.angle - fp_rot as i64) as f64 / 1000.0)
    }

    /// Inverse of [`FieldLayout::file_position`] and [`FieldLayout::file_angle_deg`]: the layout's `at` and `angle` for a field
    /// the file puts at `(x, y)` with absolute `angle_deg`.
    pub fn set_from_file(&mut self, side: Side, fp_rot: Millideg, x: Nm, y: Nm, angle_deg: f64) {
        self.at = Point { x: if side == Side::Bottom { -x } else { x }, y };
        let abs = (angle_deg * 1000.0).round() as i64;
        self.angle = (Self::sense(side) * (abs + fp_rot as i64)).rem_euclid(360_000);
    }

    /// Where the anchor is on the board.
    pub fn board_position(&self, fp: &FootprintInstance) -> Point {
        to_board(fp, (self.at.x, self.at.y))
    }

    /// The text's absolute angle on the board, millidegrees counter-clockwise in `[0, 360000)` (`PCB_TEXT::GetTextAngle`).
    pub fn board_angle(&self, fp: &FootprintInstance) -> i64 {
        (Self::sense(fp.side) * self.angle - fp.rot as i64).rem_euclid(360_000)
    }

    /// Put the anchor at `pos` on the board and turn the text to the absolute angle `abs_angle` (millidegrees, counter-clockwise):
    /// what moving or turning the field on its own (`EDIT_TOOL` over a selected `PCB_FIELD`) comes to.
    pub fn set_from_board(&mut self, fp: &FootprintInstance, pos: Point, abs_angle: i64) {
        self.at = local_of(fp, pos);
        self.angle = (Self::sense(fp.side) * (abs_angle + fp.rot as i64)).rem_euclid(360_000);
    }

    /// The shown text, `own` unless this layout carries a text of its own.
    pub fn shown<'a>(&'a self, own: &'a str) -> &'a str {
        self.text.as_deref().unwrap_or(own)
    }
}

fn norm_deg(d: f64) -> f64 {
    let m = d.rem_euclid(360.0);
    if (m - 360.0).abs() < 1e-9 {
        0.0
    } else {
        m
    }
}

/// The inverse of [`to_board`]: the footprint-frame point that lands on `p` on the board.
pub fn local_of(fp: &FootprintInstance, p: Point) -> Point {
    let rad = (fp.rot as f64) / 1000.0 * std::f64::consts::PI / 180.0;
    let (sin, cos) = rad.sin_cos();
    let (dx, dy) = ((p.x - fp.at.x).as_f64(), (p.y - fp.at.y).as_f64());
    let lx = dx * cos + dy * sin;
    let ly = -dx * sin + dy * cos;
    let mirror = if fp.side == Side::Bottom { -1.0 } else { 1.0 };
    Point { x: Nm::kiround(lx * mirror), y: Nm::kiround(ly) }
}

/// A user field (`FIELD_T::USER`): a name, a value and the layout of the text. Their order is their `m_ordinal`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserField {
    pub name: String,
    pub text: String,
    pub layout: FieldLayout,
}

/// The "Component Type" choice of the Footprint Properties dialog (`m_componentType`): through-hole, SMD, or unspecified (a
/// footprint with neither `FP_THROUGH_HOLE` nor `FP_SMD`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FootprintKind {
    #[default]
    Unspecified,
    Smd,
    ThroughHole,
}

/// `FOOTPRINT::m_attributes` as the Footprint Properties dialog edits it, plus `AllowMissingCourtyard`. Written as `(attr ..)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintAttrs {
    #[serde(default)]
    pub kind: FootprintKind,
    /// `FP_BOARD_ONLY`: "Not in schematic" -- a footprint with no symbol (a mounting hole, a fiducial, a logo).
    #[serde(default)]
    pub board_only: bool,
    /// `FP_EXCLUDE_FROM_POS_FILES`: left out of the position (pick-and-place) files.
    #[serde(default)]
    pub exclude_from_pos_files: bool,
    /// `FP_EXCLUDE_FROM_BOM`: left out of the bill of materials.
    #[serde(default)]
    pub exclude_from_bom: bool,
    /// `FP_DNP`: "Do not populate".
    #[serde(default)]
    pub dnp: bool,
    /// `AllowMissingCourtyard` ("Exempt from courtyard requirement").
    #[serde(default)]
    pub allow_missing_courtyard: bool,
}

impl FootprintAttrs {
    /// The attributes of a footprint nothing was edited on: its type follows its pads, as the footprints of KiCad's libraries
    /// carry them (`GetLikelyAttribute`: any hole makes it through-hole, else any pad makes it SMD); the BOM and DNP flags follow
    /// the schematic symbol (`BOARD_NETLIST_UPDATER`), which is where the board gets them until they are edited here.
    ///
    /// A footprint a library file stands behind (`Footprint::library`) has that file's `(attr ..)`: KiCad's board footprint is the library's clone
    /// (`BOARD_NETLIST_UPDATER::addNewFootprint`), so its type, "Not in schematic", "Exclude from position files" and "Exempt from courtyard requirement" are the
    /// library's. `BOARD_NETLIST_UPDATER::updateFootprintParameters` then sets DNP and "Exclude from BOM" from the symbol; here the symbol's flag is added to the
    /// library's (a library footprint excluded from the BOM -- a net tie, a fiducial -- stays excluded under a symbol that is not), where KiCad would clear it.
    pub fn derived(footprint: &Footprint, dnp: bool, exclude_from_bom: bool) -> Self {
        if let Some(a) = footprint.library.as_deref().and_then(|l| l.attributes) {
            let kind = if a.smd {
                FootprintKind::Smd
            } else if a.through_hole {
                FootprintKind::ThroughHole
            } else {
                FootprintKind::Unspecified
            };
            return FootprintAttrs {
                kind,
                board_only: a.board_only,
                exclude_from_pos_files: a.exclude_from_position_files,
                exclude_from_bom: exclude_from_bom || a.exclude_from_bom,
                dnp: dnp || a.dnp,
                allow_missing_courtyard: a.allow_missing_courtyard,
            };
        }
        let kind = if footprint.pads.iter().any(|p| p.kind == PadKind::ThroughHole) {
            FootprintKind::ThroughHole
        } else if footprint.pads.iter().any(|p| p.kind == PadKind::Smd) {
            FootprintKind::Smd
        } else {
            FootprintKind::Unspecified
        };
        FootprintAttrs { kind, board_only: false, exclude_from_pos_files: false, exclude_from_bom, dnp, allow_missing_courtyard: false }
    }
}

/// How a pad's hole is drilled after an edit: a round hole, or an oblong one (`PAD_DRILL_SHAPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoleShape {
    Round,
    Oblong,
}

/// Changes to one pad of one footprint. A field left `None` is the pad as the library has it. See the module doc.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PadEdit {
    /// The pad's number, and which of the pads that share it this is (1-based): the studio's `REF.NUM#k`.
    pub number: String,
    #[serde(default = "d_one", skip_serializing_if = "is_one")]
    pub nth: u32,
    /// Pad type: surface mount, through-hole (plated) or non-plated hole (`PAD_ATTRIB`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PadKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<PadShape>,
    /// `(width, height)`, un-rotated, nm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub size: Option<(Nm, Nm)>,
    /// A round hole's diameter, nm. Mutually exclusive with `drill_slot`; either one given replaces the library pad's hole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub drill: Option<Nm>,
    /// An oblong hole's `(width, height)`, nm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub drill_slot: Option<(Nm, Nm)>,
    /// `PAD::SetFPRelativePosition`: the pad's position in its footprint's own frame (`Pad::at`), nm -- a pad moved on its own with "Allow free pads"
    /// (`PCBNEW_SETTINGS::m_AllowFreePads`: "pads can be moved with respect to the rest of the footprint", UI-LEFT-3 R3-7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Point>,
    /// `PAD::SetOffset`: how far the copper shape sits from the pad's position (where the hole is), in the pad's own frame, nm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<Point>,
    /// The pad's own rotation relative to its footprint, millidegrees clockwise (`Pad::rot`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rot: Option<Millideg>,
    /// `PAD::SetRoundRectRadiusRatio`: the corner radius as a fraction of the shorter side, `0..=0.5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roundrect_ratio: Option<f64>,
    /// `PAD::SetLocalSolderMaskMargin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub solder_mask_margin: Option<Nm>,
    /// `PAD::SetLocalSolderPasteMargin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub solder_paste_margin: Option<Nm>,
    /// `PAD::SetLocalSolderPasteMarginRatio`: a fraction of the pad's size (-0.5 is 50% smaller).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solder_paste_margin_ratio: Option<f64>,
    /// `PAD::SetDelta`: a trapezoid's two deltas, nm (KiCad keeps one of them zero); `(0, 0)` takes the delta away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub trapezoid_delta: Option<(Nm, Nm)>,
    /// `PAD::SetChamferRectRatio`: the chamfer as a fraction of the shorter side, `0..=0.5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chamfer_ratio: Option<f64>,
    /// `PAD::SetChamferPositions`: which corners of a chamfered rectangle are cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chamfer_corners: Option<ChamferCorners>,
    /// A custom pad's anchor, clearance option and basic shapes (`PAD::ReplacePrimitives`), replaced whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<PadCustom>,
    /// `PAD::SetPadstack`: the shapes of the pad's other copper layers and what becomes of the layers nothing connects to, replaced whole ([`crate::padstack`]). The
    /// fields above are the pad's front shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<crate::padstack::PadStack>,
    /// `PAD::GetTeardropParams() = ..` (Pad Properties' Teardrops tab, the Properties panel's Teardrops rows): the pad's own teardrop parameters, which govern
    /// its teardrops in place of Board Setup's ([`crate::teardrop_params`]). Written as the pad's `(teardrops ..)`, replacing one a board file gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teardrops: Option<crate::teardrop_params::TeardropParams>,
    /// `PAD::SetProperty` (Pad Properties' "Fabrication property"): the word the file writes, `pad_prop_bga`, `pad_prop_fiducial_loc`, `pad_prop_fiducial_glob`,
    /// `pad_prop_testpoint`, `pad_prop_heatsink`, `pad_prop_castellated`, `pad_prop_mechanical`, `pad_prop_pressfit`, or `pad_prop_none` for none (nothing written).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
    /// `PAD::SetPadToDieLength` ("Pad to die length"), nm; 0 is none (`(die_length ..)` is written only when it is not).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub die_length: Option<Nm>,
    /// `PAD::SetPadToDieDelay` ("Pad to die delay"), in KiCad's time unit, attoseconds (`IU_PER_PS` is 1e6); 0 is none. Written in picoseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub die_delay: Option<i64>,
    /// `PAD::SetPinFunction` (the Properties panel's "Pin Name"): what the board says the pad's pin is called; empty is none. Over the schematic pin's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_function: Option<String>,
    /// `PAD::SetPinType` (the Properties panel's "Pin Type"): the electrical type's canonical name (`passive`, `bidirectional` ..); empty is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_type: Option<String>,
    /// `PAD::SetAttribute( PAD_ATTRIB::CONN )` (the Properties panel's Pad Type "Edge connector", Pad Properties' "Edge Connector"): `Some(true)` makes an SMD pad an
    /// edge connector pad (written `connect`: copper on its side, the mask on both, no paste), `Some(false)` a plain SMD pad again; `None` keeps what the board file
    /// or the library said (`PadMaskInfo::connector`). Only an SMD pad is one ([`PadKind::Smd`]: the model holds an edge connector pad as an SMD pad).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector: Option<bool>,
    /// The pad's backdrill and post-machining (KiCad 10's `PAD::SetBackdrillMode`, `SetBottomBackdrillSize` .., `SetFrontPostMachiningMode` ..; the Properties panel's
    /// "Backdrill Properties" and "Post-machining Properties"), replaced whole: written as the pad's `(backdrill ..)`, `(tertiary_drill ..)`, `(front_post_machining ..)`
    /// and `(back_post_machining ..)` in place of the ones a board file gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drill_props: Option<crate::via_extra::PadDrillProps>,
    /// `PAD::Flip` of the pad alone ("Allow free pads", UI-LEFT-3; `EDIT_TOOL::Flip` keeps a free pad as itself): `Some(true)` puts an SMD pad's copper on the side
    /// opposite its footprint's ([`Pad::opposite_side`]), `Some(false)` on its footprint's side; `None` keeps the library's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opposite_side: Option<bool>,
}

impl PadEdit {
    /// An edit that changes nothing.
    pub fn none(number: &str, nth: u32) -> Self {
        PadEdit { number: number.to_string(), nth, ..Default::default() }
    }

    /// Whether this edit changes anything (an empty one is dropped, not stored).
    pub fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.at.is_none()
            && self.shape.is_none()
            && self.size.is_none()
            && self.drill.is_none()
            && self.drill_slot.is_none()
            && self.offset.is_none()
            && self.rot.is_none()
            && self.roundrect_ratio.is_none()
            && self.solder_mask_margin.is_none()
            && self.solder_paste_margin.is_none()
            && self.solder_paste_margin_ratio.is_none()
            && self.trapezoid_delta.is_none()
            && self.chamfer_ratio.is_none()
            && self.chamfer_corners.is_none()
            && self.custom.is_none()
            && self.stack.is_none()
            && self.teardrops.is_none()
            && self.property.is_none()
            && self.die_length.is_none()
            && self.die_delay.is_none()
            && self.pin_function.is_none()
            && self.pin_type.is_none()
            && self.connector.is_none()
            && self.drill_props.is_none()
            && self.opposite_side.is_none()
    }

    /// Whether this edit changes the pad's geometry the engine knows (shape, size, hole, type, rotation, corner radius, the copper's
    /// offset, a trapezoid's delta, a chamfer, a custom pad's shapes), as opposed to what only the `.kicad_pcb` carries (the margins).
    pub fn changes_engine_pad(&self) -> bool {
        self.kind.is_some()
            || self.at.is_some()
            || self.shape.is_some()
            || self.size.is_some()
            || self.drill.is_some()
            || self.drill_slot.is_some()
            || self.rot.is_some()
            || self.roundrect_ratio.is_some()
            || self.offset.is_some()
            || self.trapezoid_delta.is_some()
            || self.chamfer_ratio.is_some()
            || self.chamfer_corners.is_some()
            || self.custom.is_some()
            || self.stack.is_some()
            || self.opposite_side.is_some()
    }

    /// The same pad, identified: `REF.NUM` for the first pad with the number, `REF.NUM#k` for the k-th (k from 2).
    pub fn pad_id(&self, reference: &str) -> String {
        pad_id(reference, &self.number, self.nth)
    }
}

/// The id of a footprint's field: `REF:Reference`, `REF:Value`, `REF:<user field name>`. A reference holds no `:`, so the first one
/// splits the id.
pub fn field_id(reference: &str, name: &str) -> String {
    format!("{reference}:{name}")
}

/// Split a field id into the footprint's reference and the field's name.
pub fn parse_field_id(id: &str) -> Option<(&str, &str)> {
    let (reference, name) = id.split_once(':')?;
    (!reference.is_empty() && !name.is_empty()).then_some((reference, name))
}

/// The id the studio gives the `nth` pad numbered `number` of footprint `reference`: `REF.NUM`, `REF.NUM#2` ...
pub fn pad_id(reference: &str, number: &str, nth: u32) -> String {
    if nth <= 1 {
        format!("{reference}.{number}")
    } else {
        format!("{reference}.{number}#{nth}")
    }
}

/// Split a pad id into its footprint reference, pad number and `nth`. A reference holds no `.`; the number is whatever follows
/// the first one up to a trailing `#k`.
pub fn parse_pad_id(id: &str) -> Option<(String, String, u32)> {
    let dot = id.find('.')?;
    if dot == 0 {
        return None;
    }
    let (reference, rest) = (&id[..dot], &id[dot + 1..]);
    if let Some(hash) = rest.rfind('#') {
        if let Ok(n) = rest[hash + 1..].parse::<u32>() {
            if n >= 2 {
                return Some((reference.to_string(), rest[..hash].to_string(), n));
            }
        }
    }
    Some((reference.to_string(), rest.to_string(), 1))
}

/// Everything edited on one footprint of the board. See the module doc.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FootprintEdit {
    /// The footprint's reference (`FootprintInstance::id`).
    pub id: String,
    /// The Reference field, when its layout was set or imported; `None` is where the writer has always put it (beside the
    /// courtyard, on the side `FootprintInstance::label` names).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<FieldLayout>,
    /// The Value field, likewise (`None`: 1 mm text on the fabrication layer at the footprint's origin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<FieldLayout>,
    /// The user fields, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<UserField>,
    /// The attributes, when they were set or imported; `None` derives them ([`FootprintAttrs::derived`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attrs: Option<FootprintAttrs>,
    /// Pad edits, sorted by `(number, nth)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pads: Vec<PadEdit>,
    /// The footprint's 3D models, when the 3D Models tab set them: the whole list, in order (`FOOTPRINT::Models()`), in the frame of the footprint on the top side
    /// (`Model3d::flipped_frame` turns it for a bottom-side file). `None` is the list the footprint has from its library or its board; `Some` of an empty list is a
    /// footprint with no 3D model at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models3d: Option<Vec<Model3d>>,
    /// The footprint's Extruded 3D Body, when the 3D Models tab's box set it (`PANEL_FP_PROPERTIES_3D_MODEL::TransferDataFromWindow`): `Some` of a body or of none (the box
    /// off, `ClearExtrudedBody`); `None` is the body the footprint has from its board file ([`crate::ir::FootprintExtra::extruded_body`]). The layer is the top side's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extruded_body: Option<crate::extruded_body::ExtrudedBodyEdit>,
    /// `FOOTPRINT::SetLocalSolderPasteMargin` (Footprint Properties' "Solder paste absolute clearance", the Properties panel's "Solderpaste Margin Override") of a
    /// footprint placed from the intent; a footprint read from a board file keeps its own among its tokens (`FootprintExtra::tokens`). `None` is the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub solder_paste_margin: Option<Nm>,
    /// `FOOTPRINT::SetLocalSolderPasteMarginRatio` ("Solder paste relative clearance"), likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solder_paste_ratio: Option<f64>,
    /// The files the footprint embeds, when the Embedded Files tab set them: the whole list (`FOOTPRINT`'s `EMBEDDED_FILES`; see [`crate::embedded_files`]). `None` is the list the
    /// footprint has from its board file ([`crate::ir::FootprintExtra::embedded`]); `Some` of an empty list is a footprint that embeds nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded: Option<crate::embedded_files::EmbeddedFiles>,
    /// The pads taken off the footprint (`EDIT_TOOL::DeleteItems`' `case PCB_PAD_T` with "Allow free pads": `commit.Remove( pad )`), each by its place in the
    /// footprint before any was taken off -- the library's or the board's copy of it, the order of the board file's pad records (`FootprintExtra::pads`) -- sorted.
    /// [`edited_footprint`] leaves them out before it lays the pad edits on, so the pad edits, the studio's pad ids (`REF.NUM#k`) and every reader that counts the
    /// footprint's pads see the footprint without them. An exchange (Update / Change Footprint) brings them back, as KiCad's new footprint has every pad.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_pads: Vec<RemovedPad>,
}

/// A pad taken off a board footprint ([`FootprintEdit::removed_pads`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovedPad {
    /// Its place in the footprint before any pad was taken off.
    pub index: usize,
    /// Its number, which that place must still hold (a footprint whose pads changed under the edit keeps the pad).
    pub number: String,
}

/// `footprint` without the pads `removed` names ([`FootprintEdit::removed_pads`]): a place the footprint has with the number it names goes, any other is skipped.
pub fn without_removed(footprint: &Footprint, removed: &[RemovedPad]) -> Footprint {
    if removed.is_empty() {
        return footprint.clone();
    }
    let mut out = footprint.clone();
    out.pads = footprint.pads.iter().enumerate().filter(|(i, p)| !removed.iter().any(|r| r.index == *i && r.number == p.number)).map(|(_, p)| p.clone()).collect();
    out
}

/// The place, in the footprint before any pad was taken off, of the `index`-th pad of the footprint without them (`removed` sorted by place).
pub fn base_pad_index(removed: &[RemovedPad], index: usize) -> usize {
    let mut i = index;
    for r in removed {
        if r.index <= i {
            i += 1;
        }
    }
    i
}

impl FootprintEdit {
    pub fn new(id: &str) -> Self {
        FootprintEdit { id: id.to_string(), ..Default::default() }
    }

    /// Whether nothing is edited (the entry is then dropped).
    pub fn is_empty(&self) -> bool {
        self.reference.is_none() && self.value.is_none() && self.fields.is_empty() && self.attrs.is_none() && self.pads.is_empty() && self.models3d.is_none() && self.embedded.is_none() && self.extruded_body.is_none() && self.solder_paste_margin.is_none() && self.solder_paste_ratio.is_none() && self.removed_pads.is_empty()
    }

    /// The edit of the `nth` pad numbered `number`.
    pub fn pad(&self, number: &str, nth: u32) -> Option<&PadEdit> {
        self.pads.iter().find(|p| p.number == number && p.nth == nth)
    }

    /// Replace (or, when `edit` changes nothing, remove) the edit of one pad, keeping the list sorted.
    pub fn set_pad(&mut self, edit: PadEdit) {
        self.pads.retain(|p| !(p.number == edit.number && p.nth == edit.nth));
        if !edit.is_empty() {
            self.pads.push(edit);
            self.pads.sort_by(|a, b| (&a.number, a.nth).cmp(&(&b.number, b.nth)));
        }
    }
}

impl Design {
    /// The edit of footprint `id`, if it has one.
    pub fn footprint_edit(&self, id: &str) -> Option<&FootprintEdit> {
        self.drawings.as_ref()?.footprint_edits.iter().find(|e| e.id == id)
    }

    /// The Extruded 3D Body of footprint `id` (`FOOTPRINT::GetExtrudedBody`): the one the 3D Models tab set, else the one its board file has; `None` for none. Its layer is the
    /// footprint's on the top side ([`crate::extruded_body::ExtrudedBody::flipped`] is the back's).
    pub fn extruded_body(&self, id: &str) -> Option<crate::extruded_body::ExtrudedBody> {
        if let Some(set) = self.footprint_edit(id).and_then(|e| e.extruded_body.as_ref()) {
            return set.body.clone();
        }
        self.drawings.as_ref()?.footprint_extras.iter().find(|e| e.id == id)?.extruded_body.clone()
    }

    /// The `DNP` and `Exclude from BOM` flags of the schematic symbol(s) of `id`: where the board's footprint takes them from
    /// until they are edited on the footprint. A symbol inside a sheet marked Do not populate or Exclude from bill of materials has them too, on the sheet path
    /// that sheet is on: the netlist Update PCB reads says so (`NETLIST_EXPORTER_XML::addSymbolFields`: `symbol->ResolveDNP( &sheet ) || sheet.GetDNP()`,
    /// `ResolveExcludedFromBOM( &sheet ) || sheet.GetExcludedFromBOM()`, `SCH_SHEET_PATH::GetDNP`: any sheet of the path; UI-LEFT-2 SS15).
    pub fn symbol_bom_flags(&self, id: &str) -> (bool, bool) {
        let mut dnp = false;
        let mut no_bom = false;
        let root = self.schematic.as_ref().map(|s| s.symbols.iter()).into_iter().flatten();
        let sheets = self.sheet_contents.iter().flat_map(|c| c.values()).flat_map(|s| s.symbols.iter());
        for sym in root.chain(sheets).filter(|s| s.id == id) {
            dnp |= sym.dnp;
            no_bom |= sym.exclude_from_bom;
        }
        // the sheets' flags, by the sheet paths the reference is on (only walked when a sheet has one of them)
        let flagged = self.schematic.iter().chain(self.sheet_contents.iter().flat_map(|c| c.values())).any(|s| s.extras.sheet_props.values().any(|p| p.dnp || p.exclude_from_bom));
        if flagged && !(dnp && no_bom) {
            for e in crate::sheet_list::walk(self) {
                let Some(screen) = crate::sheet_list::screen_of(self, &e.path) else { continue };
                if screen.symbols.iter().any(|s| crate::sheet_list::reference_under(screen, s, &e.path) == id) {
                    let f = crate::variants::sheet_path_flags(self, &e.path, "");
                    dnp |= f.dnp;
                    no_bom |= f.exclude_from_bom;
                }
            }
        }
        (dnp, no_bom)
    }

    /// Is the part `id` kept off the board: every placed symbol of the reference, on every sheet path, excluded from the board -- by its own attribute or by a
    /// sheet of its path (KiCad 25ec2335 `NETLIST_EXPORTER_XML::makeSymbols`' `forBoard && ( sheet.GetExcludedFromBoard( variant ) ||
    /// symbol->ResolveExcludedFromBoard( &sheet, variant ) )`, the default variant), so the board's netlist does not have it and Update PCB adds no footprint for it
    /// (`BOARD_NETLIST_UPDATER::UpdateNetlist`: a component with `exclude_from_board` is skipped). A reference no sheet places is not.
    pub fn symbol_excluded_from_board(&self, id: &str) -> bool {
        self.symbols_excluded_from_board().contains(id)
    }

    /// Every reference [`Self::symbol_excluded_from_board`] keeps off the board, in one walk of the hierarchy.
    pub fn symbols_excluded_from_board(&self) -> std::collections::BTreeSet<String> {
        let mut kept: std::collections::BTreeMap<String, bool> = std::collections::BTreeMap::new();
        for e in crate::sheet_list::walk(self) {
            let Some(screen) = crate::sheet_list::screen_of(self, &e.path) else { continue };
            let by_sheet = crate::variants::sheet_path_flags(self, &e.path, "").exclude_from_board;
            for s in &screen.symbols {
                let off = kept.entry(crate::sheet_list::reference_under(screen, s, &e.path)).or_insert(true);
                *off &= s.exclude_from_board || by_sheet;
            }
        }
        kept.into_iter().filter(|(_, off)| *off).map(|(r, _)| r).collect()
    }

    /// The attributes a footprint is written with: the edit's, else the derived ones.
    pub fn effective_attrs(&self, id: &str, footprint: &Footprint) -> FootprintAttrs {
        if let Some(a) = self.footprint_edit(id).and_then(|e| e.attrs) {
            return a;
        }
        let (dnp, no_bom) = self.symbol_bom_flags(id);
        FootprintAttrs::derived(footprint, dnp, no_bom)
    }

    /// What a board file said of the `index`-th pad of footprint `id` (`FootprintExtra::pads`, kept in the footprint's pad order), when the footprint still has the
    /// `pad_count` pads it was read with.
    pub fn pad_mask_info(&self, id: &str, index: usize, pad_count: usize) -> Option<&crate::ir::PadMaskInfo> {
        let pads = &self.drawings.as_ref()?.footprint_extras.iter().find(|e| e.id == id)?.pads;
        (pads.len() == pad_count).then(|| pads.get(index)).flatten()
    }

    /// The `index`-th pad's own teardrop parameters (`PAD::GetTeardropParams`), the `nth` with its `number`, of footprint `id` with `pad_count` pads: its edit's, else
    /// the `(teardrops ..)` its board file gave it; `None` when it has none, and Board Setup's block serves it ([`crate::teardrop_params`]).
    pub fn pad_teardrops(&self, id: &str, index: usize, pad_count: usize, number: &str, nth: u32) -> Option<crate::teardrop_params::TeardropParams> {
        if let Some(own) = self.footprint_edit(id).and_then(|e| e.pad(number, nth.max(1))).and_then(|p| p.teardrops) {
            return Some(own);
        }
        crate::teardrop_params::TeardropParams::from_tokens(&self.pad_mask_info(id, index, pad_count)?.tokens)
    }
}

impl Design {
    /// Put the `DNP` and `Exclude from BOM` flags the footprint edits state on the schematic symbols of the same references, on every
    /// screen. The board's footprint and the schematic's symbol are two copies of one fact (KiCad keeps them in step with "Update PCB
    /// from Schematic"); an edit on the footprint reaches the schematic here, so the BOM kicad-cli writes from the schematic honours it.
    pub fn sync_symbol_bom_flags(&mut self, edits: &[FootprintEdit]) {
        let flags: Vec<(&str, FootprintAttrs)> = edits.iter().filter_map(|e| e.attrs.map(|a| (e.id.as_str(), a))).collect();
        if flags.is_empty() {
            return;
        }
        let screens = self.schematic.iter_mut().chain(self.sheet_contents.iter_mut().flat_map(|c| c.values_mut()));
        for screen in screens {
            for sym in screen.symbols.iter_mut() {
                if let Some((_, a)) = flags.iter().find(|(id, _)| *id == sym.id) {
                    sym.dnp = a.dnp;
                    sym.exclude_from_bom = a.exclude_from_bom;
                }
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------------- default layouts

/// Where a footprint's Reference has always been written: beside the courtyard on the side `fp.label` names, 1 mm text on the
/// silkscreen of the footprint's side, absolute angle 0 (so it stays horizontal whatever the footprint's orientation). The
/// numbers are `eda_kicad`'s writer's own, kept so an unedited footprint is written exactly as before.
pub fn default_reference_layout(fp: &FootprintInstance, footprint: &Footprint) -> FieldLayout {
    let (hw, hh) = footprint.courtyard_half();
    let half_w = Nm::new(300_000) * fp.id.chars().count() as i64;
    let (file_x, file_y) = match fp.label {
        LabelSide::Above => (Nm::ZERO, -(hh + Nm::new(700_000))),
        LabelSide::Below => (Nm::ZERO, hh + Nm::new(700_000)),
        LabelSide::Left => (-(hw + Nm::new(200_000) + half_w), Nm::ZERO),
        LabelSide::Right => (hw + Nm::new(200_000) + half_w, Nm::ZERO),
    };
    let layer = if fp.side == Side::Bottom { "B.SilkS" } else { "F.SilkS" };
    let mut l = FieldLayout::new(Point { x: if fp.side == Side::Bottom { -file_x } else { file_x }, y: file_y }, layer);
    l.angle = (FieldLayout::sense(fp.side) * fp.rot as i64).rem_euclid(360_000);
    l
}

/// The Value as the writer has always put it: 1 mm text at the footprint's origin, one text-height below it, on the
/// fabrication layer of the footprint's side.
pub fn default_value_layout(fp: &FootprintInstance) -> FieldLayout {
    let layer = if fp.side == Side::Bottom { "B.Fab" } else { "F.Fab" };
    let mut l = FieldLayout::new(Point { x: Nm::ZERO, y: Nm::new(1_000_000) }, layer);
    l.angle = (FieldLayout::sense(fp.side) * fp.rot as i64).rem_euclid(360_000);
    l
}

/// The text a library footprint's Reference shows unless it says otherwise (`FOOTPRINT::GetReference` of a new footprint: `REF**`).
pub const LIBRARY_REFERENCE_TEXT: &str = "REF**";

/// Where a library footprint's Reference is when it has no layout of its own (a new footprint, a built-in one): `PCB_BASE_FRAME::CreateNewFootprint`'s, from the
/// Footprint Editor's default text items (`footprint_editor_settings.cpp`: `{ "REF**", true, F_SilkS }`) -- the silkscreen's 1 mm text with its 0.1 mm pen
/// (`DEFAULT_SILK_TEXT_SIZE`, `DEFAULT_SILK_TEXT_WIDTH`), half a text height above the origin (`default_pos.y -= GetTextSize( txt_layer ).y / 2`).
pub fn default_library_reference_layout() -> FieldLayout {
    let mut l = FieldLayout::new(Point { x: Nm::ZERO, y: Nm::new(-500_000) }, "F.SilkS");
    l.thickness = Nm::new(100_000);
    l
}

/// Where a library footprint's Value is when it has no layout of its own: `CreateNewFootprint`'s second text item (`{ "", true, F_Fab }`), the fabrication
/// layer's 1 mm text with its 0.15 mm pen (`DEFAULT_TEXT_SIZE`, `DEFAULT_TEXT_WIDTH`), one and a half text heights below the Reference: (0, 1 mm).
pub fn default_library_value_layout() -> FieldLayout {
    FieldLayout::new(Point { x: Nm::ZERO, y: Nm::new(1_000_000) }, "F.Fab")
}

/// The texts `CreateNewFootprint` adds to a new footprint after its two fields (`m_DefaultFPTextItems[2..]`): `{ "${REFERENCE}", true, F_Fab }`, the
/// fabrication layer's 1 mm text, at (0, 2.5 mm).
pub fn new_footprint_texts() -> Vec<crate::ir::Text> {
    vec![crate::ir::Text {
        id: String::new(),
        content: "${REFERENCE}".into(),
        at: Point { x: Nm::ZERO, y: Nm::new(2_500_000) },
        angle: Default::default(),
        layer: "F.Fab".into(),
        size_nm: Nm::new(1_000_000),
        stroke_width: Nm::new(150_000),
        justify: Default::default(),
        mirror: false,
    }]
}

/// Where a library footprint's Datasheet and Description fields are when the file has none of their own: `FOOTPRINT::FOOTPRINT`'s `addField( FIELD_T::DATASHEET,
/// F_Fab, false )` -- hidden, at the origin, on the fabrication layer, in `EDA_TEXT`'s default size (1.27 mm) and its automatic pen (no thickness), which is what
/// kicad-cli writes for them.
pub fn default_library_datasheet_layout() -> FieldLayout {
    let mut l = FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, "F.Fab");
    l.visible = false;
    l.size = (Nm::new(1_270_000), Nm::new(1_270_000));
    l.thickness = Nm::ZERO;
    l
}

/// The layout a new user field of a library footprint starts from (`DIALOG_FOOTPRINT_PROPERTIES_FP_EDITOR::OnAddField`): hidden, at the origin, on the fabrication layer.
pub fn new_library_field_layout() -> FieldLayout {
    let mut l = FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, "F.Fab");
    l.visible = false;
    l
}

/// The layout a new user field starts from (`DIALOG_FOOTPRINT_PROPERTIES::OnAddField`): hidden, at the footprint's origin, on
/// the fabrication layer of its side.
pub fn new_field_layout(fp: &FootprintInstance) -> FieldLayout {
    let layer = if fp.side == Side::Bottom { "B.Fab" } else { "F.Fab" };
    let mut l = FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, layer);
    l.visible = false;
    l.angle = (FieldLayout::sense(fp.side) * fp.rot as i64).rem_euclid(360_000);
    l
}

/// The Reference layout in effect: the edit's, else the default.
pub fn effective_reference(design: &Design, fp: &FootprintInstance, footprint: &Footprint) -> FieldLayout {
    design.footprint_edit(&fp.id).and_then(|e| e.reference.clone()).unwrap_or_else(|| default_reference_layout(fp, footprint))
}

/// The Value layout in effect: the edit's, else the default.
pub fn effective_value(design: &Design, fp: &FootprintInstance) -> FieldLayout {
    design.footprint_edit(&fp.id).and_then(|e| e.value.clone()).unwrap_or_else(|| default_value_layout(fp))
}

// ------------------------------------------------------------------------------------------------------------ pad edits

/// The `nth` (1-based) pad of `footprint` that carries `number`, as an index into `footprint.pads`.
pub fn pad_index(footprint: &Footprint, number: &str, nth: u32) -> Option<usize> {
    footprint.pads.iter().enumerate().filter(|(_, p)| p.number == number).map(|(i, _)| i).nth(nth.max(1) as usize - 1)
}

/// What editing the pad does to the engine's pad: shape, size, hole, type, rotation, corner radius, and the rest of its padstack layer
/// (the copper's offset, a trapezoid's delta, a chamfered rectangle's ratio and corners, a custom pad's shapes). The margins have no
/// place in a [`Pad`]; the writer reads them from the [`PadEdit`].
pub fn apply_pad_edit(pad: &mut Pad, e: &PadEdit) {
    if let Some(k) = e.kind {
        pad.kind = k;
        if k == PadKind::Smd {
            pad.drill = None;
            pad.drill_slot = None;
        }
    }
    if let Some(s) = e.shape {
        pad.shape = s;
    }
    if let Some(sz) = e.size {
        pad.size = sz;
    }
    if e.drill.is_some() || e.drill_slot.is_some() {
        pad.drill = e.drill;
        pad.drill_slot = if e.drill.is_some() { None } else { e.drill_slot };
    }
    if let Some(r) = e.rot {
        pad.rot = r;
    }
    if let Some(at) = e.at {
        pad.at = (at.x, at.y);
    }
    if let Some(o) = e.opposite_side {
        pad.opposite_side = o;
    }
    if let Some(r) = e.roundrect_ratio {
        pad.roundrect_ratio = Some(r);
    }
    if let Some(o) = e.offset {
        pad.ext.offset = (o.x != Nm::ZERO || o.y != Nm::ZERO).then_some((o.x, o.y));
    }
    if let Some(d) = e.trapezoid_delta {
        pad.ext.trapezoid_delta = Some(d).filter(|d| *d != (Nm::ZERO, Nm::ZERO));
    }
    if let Some(r) = e.chamfer_ratio {
        pad.ext.chamfer_ratio = Some(r);
    }
    if let Some(c) = e.chamfer_corners {
        pad.ext.chamfer_corners = c;
    }
    if let Some(c) = &e.custom {
        pad.ext.custom = Some(c.clone());
    }
    // `PAD::SetShape( CIRCLE )` keeps the pad square: KiCad has one size for a circle (and for a custom pad's circular anchor).
    if pad.shape == PadShape::Circle || (pad.shape == PadShape::Custom && pad.ext.custom.as_ref().is_none_or(|c| c.anchor == crate::footprint::PadAnchor::Circle)) {
        pad.size.1 = pad.size.0;
    }
    // A pad turned into a rounded or chamfered rectangle without a ratio takes KiCad's own default.
    if matches!(pad.shape, PadShape::RoundRect | PadShape::ChamferedRect) {
        if pad.roundrect_ratio.is_none() {
            pad.roundrect_ratio = Some(0.25);
        }
    } else {
        pad.roundrect_ratio = None;
    }
    // What belongs to one shape goes with it: a trapezoid's delta, a chamfer's ratio and corners, a custom pad's shapes.
    if pad.shape == PadShape::ChamferedRect {
        if pad.ext.chamfer_ratio.is_none() {
            pad.ext.chamfer_ratio = Some(0.2);
        }
    } else {
        pad.ext.chamfer_ratio = None;
        pad.ext.chamfer_corners = ChamferCorners::default();
    }
    if pad.shape != PadShape::Trapezoid {
        pad.ext.trapezoid_delta = None;
    }
    if pad.shape == PadShape::Custom {
        if pad.ext.custom.is_none() {
            pad.ext.custom = Some(PadCustom::default());
        }
    } else {
        pad.ext.custom = None;
    }
    // The padstack: replaced whole, every layer's shape kept as one shape keeps it (a circle square, a corner ratio, a delta only for a trapezoid ...).
    if let Some(stack) = &e.stack {
        pad.ext.stack = normalized_stack(stack);
    }
}

/// `stack` as a pad keeps it: a normal one has no layers, and each layer's shape is normalized as the pad's own is ([`crate::padstack::PadLayerShape::normalize`]).
pub fn normalized_stack(stack: &crate::padstack::PadStack) -> crate::padstack::PadStack {
    use crate::padstack::PadStackMode;
    let mut out = stack.clone();
    match out.mode {
        PadStackMode::Normal => {
            out.inner = None;
            out.back = None;
            out.layers.clear();
        }
        PadStackMode::FrontInnerBack => out.layers.clear(),
        PadStackMode::Custom => {
            out.inner = None;
            out.back = None;
        }
    }
    for shape in out.inner.iter_mut().chain(out.back.iter_mut()).chain(out.layers.values_mut()) {
        shape.normalize();
    }
    out
}

/// The pad edits that turn `base` into `edited`: for each pad of `edited` (the k-th that carries its number) that `base` has too, the type,
/// shape, size, hole, rotation and corner ratio where they differ. What only one of the two has (a pad, a hole taken away) is left. The
/// inverse of [`patched_footprint`] for those fields: a footprint that comes in from the clipboard with pads that are not the library's own
/// (edited on the board it was copied from) keeps the difference as its own pad edits.
pub fn pad_edits_between(base: &Footprint, edited: &Footprint) -> Vec<PadEdit> {
    let mut seen: std::collections::BTreeMap<&str, u32> = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for pad in &edited.pads {
        let nth = {
            let n = seen.entry(pad.number.as_str()).or_insert(0);
            *n += 1;
            *n
        };
        let Some(i) = pad_index(base, &pad.number, nth) else { continue };
        let was = &base.pads[i];
        let mut e = PadEdit::none(&pad.number, nth);
        if pad.kind != was.kind {
            e.kind = Some(pad.kind);
        }
        if pad.shape != was.shape {
            e.shape = Some(pad.shape);
        }
        if pad.size != was.size {
            e.size = Some(pad.size);
        }
        // A hole is replaced whole (`apply_pad_edit`): given when the pad has one and it is not the library's.
        if (pad.drill != was.drill || pad.drill_slot != was.drill_slot) && (pad.drill.is_some() || pad.drill_slot.is_some()) {
            e.drill = pad.drill;
            e.drill_slot = pad.drill_slot;
        }
        if pad.rot != was.rot {
            e.rot = Some(pad.rot);
        }
        if matches!(pad.shape, PadShape::RoundRect | PadShape::ChamferedRect) && (pad.roundrect_ratio.unwrap_or(0.25) - was.roundrect_ratio.unwrap_or(0.25)).abs() > 1e-4 {
            e.roundrect_ratio = pad.roundrect_ratio.or(Some(0.25));
        }
        if pad.ext.offset != was.ext.offset {
            e.offset = Some(pad.ext.offset.map(|(x, y)| Point { x, y }).unwrap_or_default());
        }
        if pad.shape == PadShape::Trapezoid && pad.ext.trapezoid_delta != was.ext.trapezoid_delta {
            e.trapezoid_delta = Some(pad.ext.trapezoid_delta.unwrap_or((Nm::ZERO, Nm::ZERO)));
        }
        if pad.shape == PadShape::ChamferedRect {
            if (pad.ext.chamfer_ratio.unwrap_or(0.2) - was.ext.chamfer_ratio.unwrap_or(0.2)).abs() > 1e-4 {
                e.chamfer_ratio = pad.ext.chamfer_ratio.or(Some(0.2));
            }
            if pad.ext.chamfer_corners != was.ext.chamfer_corners {
                e.chamfer_corners = Some(pad.ext.chamfer_corners);
            }
        }
        if pad.shape == PadShape::Custom && pad.ext.custom != was.ext.custom {
            e.custom = pad.ext.custom.clone();
        }
        if pad.ext.stack != was.ext.stack {
            e.stack = Some(pad.ext.stack.clone());
        }
        if pad.opposite_side != was.opposite_side {
            e.opposite_side = Some(pad.opposite_side);
        }
        if !e.is_empty() {
            out.push(e);
        }
    }
    out
}

/// The pads of `base` that `edited` has no more ([`FootprintEdit::removed_pads`]): each pad of `edited` is the pad of `base` with its number at its place, else the next
/// one with its number; a pad of `base` none is is taken off. Empty when `edited` has as many pads as `base` or more, or a pad of `edited` is none of `base`'s.
pub fn removed_between(base: &Footprint, edited: &Footprint) -> Vec<RemovedPad> {
    if edited.pads.len() >= base.pads.len() {
        return Vec::new();
    }
    let mut taken = vec![false; base.pads.len()];
    let mut unplaced = Vec::new();
    for p in &edited.pads {
        match base.pads.iter().enumerate().position(|(j, q)| !taken[j] && q.number == p.number && q.at == p.at) {
            Some(j) => taken[j] = true,
            None => unplaced.push(p),
        }
    }
    for p in unplaced {
        let Some(j) = base.pads.iter().enumerate().position(|(j, q)| !taken[j] && q.number == p.number) else { return Vec::new() };
        taken[j] = true;
    }
    taken.iter().enumerate().filter(|(_, t)| !**t).map(|(j, _)| RemovedPad { index: j, number: base.pads[j].number.clone() }).collect()
}

/// `footprint` with the edits laid on its pads. An edit that names a pad the footprint does not have is skipped.
pub fn patched_footprint(footprint: &Footprint, edits: &[PadEdit]) -> Footprint {
    let mut out = footprint.clone();
    for e in edits {
        if let Some(i) = pad_index(footprint, &e.number, e.nth) {
            apply_pad_edit(&mut out.pads[i], e);
        }
    }
    out
}

/// `footprint` as the board has it with `edit` laid on: the pads taken off left out ([`without_removed`]), the pad edits ([`patched_footprint`]) and the list of 3D
/// models the edit sets.
pub fn edited_footprint(footprint: &Footprint, edit: &FootprintEdit) -> Footprint {
    let mut out = patched_footprint(&without_removed(footprint, &edit.removed_pads), &edit.pads);
    if let Some(models) = &edit.models3d {
        crate::fp_models::set_models(&mut out, models);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(side: Side, rot: Millideg) -> FootprintInstance {
        FootprintInstance { id: "R1".into(), at: Point { x: Nm::new(10_000_000), y: Nm::new(20_000_000) }, rot, side, label: LabelSide::Above }
    }

    fn pad(number: &str, at: (Nm, Nm)) -> Pad {
        Pad { number: number.into(), at, size: (Nm::new(600_000), Nm::new(600_000)), shape: PadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None, opposite_side: false, ext: Default::default() }
    }

    #[test]
    fn a_field_goes_across_to_the_file_and_back_on_either_side() {
        for (side, rot) in [(Side::Top, 0), (Side::Top, 90_000), (Side::Bottom, 0), (Side::Bottom, 90_000), (Side::Bottom, 270_000), (Side::Top, 45_000)] {
            let mut l = FieldLayout::new(Point { x: Nm::new(1_500_000), y: Nm::new(-2_000_000) }, "F.SilkS");
            l.angle = 90_000;
            let (x, y) = l.file_position(side);
            let a = l.file_angle_deg(side, rot);
            let mut back = FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, "F.SilkS");
            back.set_from_file(side, rot, x, y, a);
            assert_eq!((back.at, back.angle), (l.at, l.angle), "{side:?} {rot}");
        }
    }

    #[test]
    fn the_file_position_is_unmirrored_for_the_top_side_and_negated_for_the_bottom() {
        let l = FieldLayout::new(Point { x: Nm::new(1_500_000), y: Nm::new(-2_000_000) }, "F.SilkS");
        assert_eq!(l.file_position(Side::Top), (Nm::new(1_500_000), Nm::new(-2_000_000)));
        assert_eq!(l.file_position(Side::Bottom), (Nm::new(-1_500_000), Nm::new(-2_000_000)));
    }

    #[test]
    fn field_ids_split_at_the_first_colon() {
        assert_eq!(field_id("R1", "Reference"), "R1:Reference");
        assert_eq!(parse_field_id("R1:Reference"), Some(("R1", "Reference")));
        assert_eq!(parse_field_id("R1#2:Vendor:code"), Some(("R1#2", "Vendor:code")));
        assert_eq!(parse_field_id("R1"), None);
        assert_eq!(parse_field_id(":x"), None);
        assert_eq!(parse_field_id("R1:"), None);
    }

    #[test]
    fn a_text_turns_with_its_footprint_and_the_board_position_follows_to_board() {
        let mut l = FieldLayout::new(Point { x: Nm::new(1_000_000), y: Nm::ZERO }, "F.SilkS");
        l.angle = 0;
        // a footprint turned 90 degrees clockwise on the screen: the text 1 mm to its right is now 1 mm below it
        let f = fp(Side::Top, 90_000);
        assert_eq!(l.board_position(&f), Point { x: Nm::new(10_000_000), y: Nm::new(21_000_000) });
        // and its angle (counter-clockwise) follows: 0 - 90 degrees
        assert_eq!(l.board_angle(&f), 270_000);
    }

    #[test]
    fn local_of_is_the_inverse_of_to_board() {
        for (side, rot) in [(Side::Top, 0), (Side::Top, 90_000), (Side::Bottom, 0), (Side::Bottom, 270_000), (Side::Bottom, 180_000)] {
            let f = fp(side, rot);
            let local = Point { x: Nm::new(1_234_000), y: Nm::new(-5_678_000) };
            let on_board = to_board(&f, (local.x, local.y));
            assert_eq!(local_of(&f, on_board), local, "{side:?} {rot}");
        }
    }

    #[test]
    fn set_from_board_puts_the_anchor_and_the_angle_where_asked() {
        for (side, rot) in [(Side::Top, 0), (Side::Bottom, 90_000), (Side::Top, 180_000)] {
            let f = fp(side, rot);
            let mut l = FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, "F.SilkS");
            l.set_from_board(&f, Point { x: Nm::new(12_000_000), y: Nm::new(19_000_000) }, 45_000);
            assert_eq!(l.board_position(&f), Point { x: Nm::new(12_000_000), y: Nm::new(19_000_000) });
            assert_eq!(l.board_angle(&f), 45_000);
        }
    }

    #[test]
    fn the_default_reference_is_where_the_writer_has_always_put_it_and_stays_horizontal() {
        let footprint = Footprint { name: "X".into(), pads: vec![pad("1", (Nm::new(-1_000_000), Nm::ZERO)), pad("2", (Nm::new(1_000_000), Nm::ZERO))], courtyard: Some((Nm::new(2_000_000), Nm::new(1_000_000))), courtyard_outlines: vec![], model: None, models3d: vec![], art: Default::default(), library: None };
        for (side, rot) in [(Side::Top, 0), (Side::Top, 90_000), (Side::Bottom, 0), (Side::Bottom, 270_000)] {
            let f = fp(side, rot);
            let l = default_reference_layout(&f, &footprint);
            // above the courtyard: 700 um over the 1000 um half height, in the file's frame
            assert_eq!(l.file_position(side), (Nm::ZERO, Nm::new(-1_700_000)));
            assert_eq!(l.file_angle_deg(side, rot), 0.0, "the file angle stays 0, {side:?} {rot}");
            assert_eq!(l.layer, if side == Side::Bottom { "B.SilkS" } else { "F.SilkS" });
            assert_eq!(l.mirror, side == Side::Bottom);
        }
        let mut left = fp(Side::Bottom, 0);
        left.label = LabelSide::Left;
        let l = default_reference_layout(&left, &footprint);
        let half_w = Nm::new(600_000);
        assert_eq!(l.file_position(Side::Bottom), (-(Nm::new(2_000_000 + 200_000) + half_w), Nm::ZERO));
    }

    #[test]
    fn the_default_value_is_a_millimetre_below_the_origin_on_the_fab_layer() {
        let l = default_value_layout(&fp(Side::Top, 0));
        assert_eq!((l.file_position(Side::Top), l.layer.as_str()), ((Nm::ZERO, Nm::new(1_000_000)), "F.Fab"));
        assert_eq!(default_value_layout(&fp(Side::Bottom, 0)).layer, "B.Fab");
    }

    #[test]
    fn pad_ids_name_the_kth_pad_of_a_number_and_split_back() {
        assert_eq!(pad_id("J1", "3", 1), "J1.3");
        assert_eq!(pad_id("J1", "3", 2), "J1.3#2");
        assert_eq!(parse_pad_id("J1.3"), Some(("J1".into(), "3".into(), 1)));
        assert_eq!(parse_pad_id("J1.3#2"), Some(("J1".into(), "3".into(), 2)));
        assert_eq!(parse_pad_id("J1.A.1#3"), Some(("J1".into(), "A.1".into(), 3)));
        assert_eq!(parse_pad_id("J1"), None);
        assert_eq!(parse_pad_id(".3"), None);
    }

    #[test]
    fn the_pads_a_footprint_lost_are_found_by_number_and_place() {
        let base = Footprint { name: "X".into(), pads: vec![pad("1", (Nm::ZERO, Nm::ZERO)), pad("MP", (Nm::new(-3_000_000), Nm::ZERO)), pad("MP", (Nm::new(3_000_000), Nm::ZERO))], courtyard: None, courtyard_outlines: vec![], model: None, models3d: vec![], art: Default::default(), library: None };
        let mut edited = base.clone();
        edited.pads.remove(1);
        assert_eq!(removed_between(&base, &edited), [RemovedPad { index: 1, number: "MP".into() }], "the first MP, by its place");
        assert_eq!(without_removed(&base, &removed_between(&base, &edited)).pads, edited.pads);
        assert!(removed_between(&base, &base).is_empty());
        let mut other = edited.clone();
        other.pads[0].number = "9".into();
        assert!(removed_between(&base, &other).is_empty(), "a pad the base has not: nothing is said");
    }

    #[test]
    fn an_edit_finds_the_kth_pad_with_a_number_and_changes_what_it_names() {
        let footprint = Footprint { name: "X".into(), pads: vec![pad("1", (Nm::ZERO, Nm::ZERO)), pad("2", (Nm::new(1_000_000), Nm::ZERO)), pad("2", (Nm::new(2_000_000), Nm::ZERO))], courtyard: None, courtyard_outlines: vec![], model: None, models3d: vec![], art: Default::default(), library: None };
        assert_eq!(pad_index(&footprint, "2", 2), Some(2));
        assert_eq!(pad_index(&footprint, "2", 3), None);
        let mut e = PadEdit::none("2", 2);
        e.size = Some((Nm::new(900_000), Nm::new(400_000)));
        e.shape = Some(PadShape::Oval);
        let patched = patched_footprint(&footprint, &[e]);
        assert_eq!(patched.pads[2].size, (Nm::new(900_000), Nm::new(400_000)));
        assert_eq!(patched.pads[2].shape, PadShape::Oval);
        assert_eq!(patched.pads[1].size, (Nm::new(600_000), Nm::new(600_000)), "the other pad with that number is untouched");
        assert_eq!(footprint.pads[2].size, (Nm::new(600_000), Nm::new(600_000)), "the library footprint is not changed");
    }

    #[test]
    fn the_edits_between_two_footprints_are_the_pads_that_differ_and_lay_back_on_the_first() {
        let base = Footprint { name: "X".into(), pads: vec![pad("1", (Nm::ZERO, Nm::ZERO)), pad("2", (Nm::new(1_000_000), Nm::ZERO)), pad("2", (Nm::new(2_000_000), Nm::ZERO))], courtyard: None, courtyard_outlines: vec![], model: None, models3d: vec![], art: Default::default(), library: None };
        let mut edited = base.clone();
        edited.pads[1].shape = PadShape::Oval;
        edited.pads[1].size = (Nm::new(900_000), Nm::new(500_000));
        edited.pads[2].kind = PadKind::ThroughHole;
        edited.pads[2].drill_slot = Some((Nm::new(700_000), Nm::new(1_200_000)));
        edited.pads[0].rot = 90_000;
        let edits = pad_edits_between(&base, &edited);
        assert_eq!(edits.iter().map(|e| (e.number.as_str(), e.nth)).collect::<Vec<_>>(), [("1", 1), ("2", 1), ("2", 2)], "the k-th pad with a number is told apart");
        assert_eq!((edits[0].rot, edits[0].shape), (Some(90_000), None), "only what differs");
        assert_eq!((edits[1].shape, edits[1].size), (Some(PadShape::Oval), Some((Nm::new(900_000), Nm::new(500_000)))));
        assert_eq!((edits[2].kind, edits[2].drill, edits[2].drill_slot), (Some(PadKind::ThroughHole), None, Some((Nm::new(700_000), Nm::new(1_200_000)))));
        assert_eq!(patched_footprint(&base, &edits).pads, edited.pads, "laid on the first footprint they make the second");
        assert!(pad_edits_between(&base, &base).is_empty(), "the same footprint needs no edit");
        // A pad the base lacks, or a hole taken away, is not an edit.
        let mut other = base.clone();
        other.pads.push(pad("3", (Nm::new(3_000_000), Nm::ZERO)));
        assert!(pad_edits_between(&base, &other).is_empty());
    }

    #[test]
    fn a_hole_edit_replaces_the_hole_and_an_smd_pad_has_none() {
        let mut p = pad("1", (Nm::ZERO, Nm::ZERO));
        p.kind = PadKind::ThroughHole;
        p.drill = Some(Nm::new(800_000));
        p.size = (Nm::new(1_600_000), Nm::new(1_600_000));
        p.shape = PadShape::Circle;
        let mut e = PadEdit::none("1", 1);
        e.drill_slot = Some((Nm::new(1_000_000), Nm::new(600_000)));
        apply_pad_edit(&mut p, &e);
        assert_eq!((p.drill, p.drill_slot), (None, Some((Nm::new(1_000_000), Nm::new(600_000)))), "an oblong hole replaces the round one");
        let mut e = PadEdit::none("1", 1);
        e.drill = Some(Nm::new(900_000));
        apply_pad_edit(&mut p, &e);
        assert_eq!((p.drill, p.drill_slot), (Some(Nm::new(900_000)), None));
        let mut e = PadEdit::none("1", 1);
        e.kind = Some(PadKind::Smd);
        apply_pad_edit(&mut p, &e);
        assert_eq!((p.kind, p.drill, p.drill_slot), (PadKind::Smd, None, None));
    }

    #[test]
    fn a_circle_stays_square_and_only_a_rounded_rectangle_keeps_a_ratio() {
        let mut p = pad("1", (Nm::ZERO, Nm::ZERO));
        let mut e = PadEdit::none("1", 1);
        e.shape = Some(PadShape::Circle);
        e.size = Some((Nm::new(900_000), Nm::new(500_000)));
        apply_pad_edit(&mut p, &e);
        assert_eq!(p.size, (Nm::new(900_000), Nm::new(900_000)));
        let mut e = PadEdit::none("1", 1);
        e.shape = Some(PadShape::RoundRect);
        apply_pad_edit(&mut p, &e);
        assert_eq!(p.roundrect_ratio, Some(0.25), "KiCad's default ratio");
        let mut e = PadEdit::none("1", 1);
        e.roundrect_ratio = Some(0.4);
        apply_pad_edit(&mut p, &e);
        assert_eq!(p.roundrect_ratio, Some(0.4));
        let mut e = PadEdit::none("1", 1);
        e.shape = Some(PadShape::Rect);
        apply_pad_edit(&mut p, &e);
        assert_eq!(p.roundrect_ratio, None);
    }

    #[test]
    fn the_derived_attributes_follow_the_pads_and_the_symbol() {
        let smd = Footprint { name: "X".into(), pads: vec![pad("1", (Nm::ZERO, Nm::ZERO))], courtyard: None, courtyard_outlines: vec![], model: None, models3d: vec![], art: Default::default(), library: None };
        let mut th_pad = pad("1", (Nm::ZERO, Nm::ZERO));
        th_pad.kind = PadKind::ThroughHole;
        th_pad.drill = Some(Nm::new(800_000));
        let th = Footprint { name: "Y".into(), pads: vec![pad("2", (Nm::ZERO, Nm::ZERO)), th_pad], courtyard: None, courtyard_outlines: vec![], model: None, models3d: vec![], art: Default::default(), library: None };
        let hole = Footprint { name: "Z".into(), pads: vec![Pad { kind: PadKind::NonPlatedHole, drill: Some(Nm::new(2_000_000)), ..pad("", (Nm::ZERO, Nm::ZERO)) }], courtyard: None, courtyard_outlines: vec![], model: None, models3d: vec![], art: Default::default(), library: None };
        assert_eq!(FootprintAttrs::derived(&smd, false, false).kind, FootprintKind::Smd);
        assert_eq!(FootprintAttrs::derived(&th, false, false).kind, FootprintKind::ThroughHole, "any hole makes it through-hole");
        assert_eq!(FootprintAttrs::derived(&hole, false, false).kind, FootprintKind::Unspecified);
        let a = FootprintAttrs::derived(&smd, true, true);
        assert!(a.dnp && a.exclude_from_bom && !a.board_only && !a.exclude_from_pos_files);
    }

    #[test]
    fn an_edit_with_nothing_in_it_is_empty_and_a_pad_edit_replaces_its_predecessor() {
        let mut e = FootprintEdit::new("R1");
        assert!(e.is_empty());
        let mut p = PadEdit::none("1", 1);
        p.size = Some((Nm::new(700_000), Nm::new(700_000)));
        e.set_pad(p.clone());
        assert!(!e.is_empty() && e.pad("1", 1).is_some());
        p.size = Some((Nm::new(800_000), Nm::new(800_000)));
        e.set_pad(p);
        assert_eq!(e.pads.len(), 1);
        assert_eq!(e.pad("1", 1).unwrap().size, Some((Nm::new(800_000), Nm::new(800_000))));
        e.set_pad(PadEdit::none("1", 1));
        assert!(e.is_empty(), "an edit that changes nothing is dropped");
    }

    #[test]
    fn the_edit_reads_and_writes_json_without_the_defaults() {
        let mut e = FootprintEdit::new("R1");
        e.reference = Some(FieldLayout::new(Point { x: Nm::ZERO, y: Nm::new(-1_700_000) }, "F.SilkS"));
        let text = serde_json::to_string(&e).unwrap();
        assert!(!text.contains("visible") && !text.contains("mirror") && !text.contains("keep_upright"), "{text}");
        let back: FootprintEdit = serde_json::from_str(&text).unwrap();
        assert_eq!(back, e);
        let mut hidden = FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, "B.Fab");
        hidden.visible = false;
        hidden.keep_upright = false;
        let v: FieldLayout = serde_json::from_str(&serde_json::to_string(&hidden).unwrap()).unwrap();
        assert_eq!(v, hidden);
    }
}
