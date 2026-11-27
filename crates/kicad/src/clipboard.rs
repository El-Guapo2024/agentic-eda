//! KiCad's PCB clipboard: the text a Copy puts on the system clipboard and a Paste reads back, so a selection travels
//! between this studio and a running KiCad in either direction.
//!
//! Ports `CLIPBOARD_IO` (`pcbnew/kicad_clipboard.cpp` at KiCad 8303b2ad):
//!
//! * `SaveSelection`: one footprint alone is written as a bare `(footprint ..)` with its pad nets taken off, unlocked and
//!   moved so the copy's reference point is the origin; every other selection is written as a `(kicad_pcb ..)` that holds
//!   only the layers and the selected items -- tracks, vias, zones, graphics, text, dimensions, footprints and the groups
//!   among them -- each moved by minus the reference point and unlocked ("locked means locked in place; copied items
//!   therefore can't be locked").
//! * `Parse`: the text is read as a whole board file, or as a single footprint. Nothing else on the clipboard is KiCad's.
//!
//! The item syntax is the one [`crate::pcb`] writes and [`crate::import`] reads (kicad-cli judges that file), so a
//! clipboard from here pastes into KiCad 9 and 10, and a clipboard from KiCad 9 or 10 parses here. One deliberate
//! difference from KiCad 10's own writer: items name their net by code with the net table in the text
//! (`(net 3)` and `(net 3 "GND")`), the form every KiCad since 6 reads, rather than by name (`(net "GND")`, which only
//! KiCad 10 reads). The reader takes both.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use eda_model::barcode::Barcode;
use eda_model::board_text::TextExtra;
use eda_model::ir::{Design, Dimension, FootprintInstance, FootprintZoneOverrides, Group, LabelSide, Millideg, Point, Shape, Side, Text, Track, Via, Zone};
use eda_model::pcb_items::{PcbPoint, RefImage, TextBox};
use eda_model::table::Table;
use eda_model::{CheckResult, ConstraintModel, Footprint};

use crate::fp_fields::FpExtra;
use crate::pcb::{write_footprint, write_layers, write_shape, write_text, write_text_with};
use crate::pcb_items::{write_dimension, write_groups, write_zone, DimensionArgs, ZoneArgs};
use crate::{duid, mm, sexpr_str};

/// What a clipboard holds, in the clipboard's own coordinates (the copy's reference point is the origin) and with ids of
/// its own: they only tie a group to its members.
#[derive(Debug, Clone, Default)]
pub struct Clipboard {
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    pub zones: Vec<Zone>,
    pub shapes: Vec<Shape>,
    /// The style each of `shapes` has (its hatch -- `(fill hatch)` and the others --, its line endings and its net), in the same order.
    pub shape_style: Vec<Option<eda_model::pcb_items::ShapeStyle>>,
    pub texts: Vec<Text>,
    pub dimensions: Vec<Dimension>,
    pub footprints: Vec<ClipFootprint>,
    /// The barcodes, text boxes, reference images and points (`PCB_BARCODE`, `PCB_TEXTBOX`, `PCB_REFERENCE_IMAGE`, `PCB_POINT`), as the text had them.
    pub barcodes: Vec<Barcode>,
    pub text_boxes: Vec<TextBox>,
    pub images: Vec<RefImage>,
    pub points: Vec<PcbPoint>,
    /// The tables (`PCB_TABLE`), with their cells, as the text had them: a copied table, or the table `SaveSelection` makes of copied cells.
    pub tables: Vec<Table>,
    pub groups: Vec<ClipGroup>,
    /// The items the text has locked (`(locked yes)`, `BOARD_ITEM::IsLocked`): `CLIPBOARD_IO::Parse` is the board parser, which keeps a lock, so a board
    /// file brought in by Append Board or Place Design Block keeps its locked items locked (KiCad 8303b2ad `PCB_CONTROL::AppendBoard` and
    /// `placeBoardItems` unlock nothing). A copy the studio or KiCad made holds none: `CLIPBOARD_IO::SaveSelection` writes every copy unlocked.
    pub locked: Vec<ClipRef>,
    /// True when the text was a single bare footprint (`PCB_FOOTPRINT_T` in `PCB_CONTROL::Paste`) rather than a board.
    pub bare_footprint: bool,
    /// The custom properties the text gives its items (`(custom_property ..)`, `EDA_ITEM::m_customProperties`, which the copy constructor copies): the item, a pad's
    /// `NUM` of a footprint (empty for the item itself), and the names and texts.
    pub custom: Vec<(ClipRef, String, BTreeMap<String, String>)>,
}

impl Clipboard {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
            && self.vias.is_empty()
            && self.zones.is_empty()
            && self.shapes.is_empty()
            && self.texts.is_empty()
            && self.dimensions.is_empty()
            && self.footprints.is_empty()
            && self.barcodes.is_empty()
            && self.text_boxes.is_empty()
            && self.images.is_empty()
            && self.points.is_empty()
            && self.tables.is_empty()
    }
}

/// A footprint on the clipboard: its pose, its reference and value, its pads and courtyard, and the net of each pad.
#[derive(Debug, Clone)]
pub struct ClipFootprint {
    /// The reference designator the text carries (a repeat of one inside a single clipboard has already lost the `#n` the
    /// importer gave it).
    pub reference: String,
    pub value: Option<String>,
    /// The footprint's name ("Lib:Name"), as `Part::footprint` names it.
    pub name: String,
    pub at: Point,
    pub rot: Millideg,
    pub side: Side,
    pub label: LabelSide,
    /// The pads and courtyard as the text had them, in this model's frame (`eda_model::Footprint`).
    pub definition: Option<Footprint>,
    /// Pad number -> net name, for the pads the text put on a net.
    pub pad_nets: Vec<(String, String)>,
    /// What the text says about the footprint's fields, attributes and pads beyond the geometry ([`eda_model::fp_edit::FootprintEdit`],
    /// under the copy's own id): the Reference and Value placement, user fields, `(attr ..)`, pad offsets and margins.
    pub edit: Option<eda_model::fp_edit::FootprintEdit>,
    /// What the text set for how zones connect to the footprint and to its pads (`zone_connect`, the thermal relief and the
    /// clearance of the pads and of the footprint), as the board edit that gives the pasted footprint the same ones
    /// (`DrawingsSection::zone_overrides`; the `id` is the reference the text carried). `None` when it set none.
    pub zone_overrides: Option<FootprintZoneOverrides>,
    /// What the text said of the footprint that the model has no field for (`DrawingsSection::footprint_extras`: the layers of its pads, no courtyard, the name it had with no
    /// library, the tokens it carries), under the id the importer gave it: the pasted copy has them too.
    pub extra: Option<eda_model::ir::FootprintExtra>,
}

/// A group on the clipboard: its name, its members and the design block it is linked to (`(lib_id ..)`, empty for none).
#[derive(Debug, Clone)]
pub struct ClipGroup {
    pub name: String,
    pub members: Vec<ClipRef>,
    pub design_block: String,
}

/// One member of a [`ClipGroup`]: the position of an item in the matching list of the [`Clipboard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipRef {
    Track(usize),
    Via(usize),
    Zone(usize),
    Shape(usize),
    Text(usize),
    Dimension(usize),
    Footprint(usize),
    Barcode(usize),
    TextBox(usize),
    Image(usize),
    Table(usize),
    /// A group inside the group (`PCB_GROUP` is an item like any other): the position in [`Clipboard::groups`]. Inner groups are
    /// listed before the groups that hold them.
    Group(usize),
}

fn fail(check: &str, what: &str, msg: impl Into<String>) -> Vec<CheckResult> {
    vec![CheckResult::fail(check, what, msg)]
}

// ---------------------------------------------------------------- selection

/// The items a copy names, borrowed from the board, with each group's members pulled in (`DeepClone`).
#[derive(Default)]
struct Picked<'a> {
    footprints: Vec<&'a FootprintInstance>,
    tracks: Vec<&'a Track>,
    vias: Vec<&'a Via>,
    zones: Vec<&'a Zone>,
    shapes: Vec<&'a Shape>,
    texts: Vec<&'a Text>,
    dimensions: Vec<&'a Dimension>,
    /// A footprint's field, as the free text `SaveSelection` makes of it (`copy = new PCB_TEXT( m_board )` with the field's text, position, layer,
    /// attributes and draw rotation).
    fields: Vec<(Text, TextExtra)>,
    barcodes: Vec<&'a Barcode>,
    text_boxes: Vec<&'a TextBox>,
    images: Vec<&'a RefImage>,
    points: Vec<&'a PcbPoint>,
    tables: Vec<&'a Table>,
    /// Cells copied without their table (`<table>:<row>:<col>`), by table: `SaveSelection` promotes a cell to a clone of its table (`promotedTables`) and
    /// then keeps only the selected cells (`deleteUnselectedCells`).
    cells: Vec<(&'a Table, BTreeSet<(usize, usize)>)>,
    /// Pads copied on their own (`REF.NUM[#k]`): `SaveSelection` puts each in a new footprint of its own ("Create a parent footprint to own the
    /// copied item").
    pads: Vec<String>,
    groups: Vec<&'a Group>,
}

impl<'a> Picked<'a> {
    fn total(&self) -> usize {
        self.footprints.len()
            + self.tracks.len()
            + self.vias.len()
            + self.zones.len()
            + self.shapes.len()
            + self.texts.len()
            + self.dimensions.len()
            + self.fields.len()
            + self.barcodes.len()
            + self.text_boxes.len()
            + self.images.len()
            + self.points.len()
            + self.tables.len()
            + self.cells.len()
            + self.pads.len()
    }

    /// Files `id` under its kind. `false` when the board has nothing under that id.
    fn add_item(&mut self, design: &'a Design, model: &ConstraintModel, id: &str, seen: &mut BTreeSet<String>) -> bool {
        if !seen.insert(id.to_string()) {
            return true;
        }
        let dr = design.drawings.as_ref();
        if let Some(f) = design.placement.as_ref().and_then(|p| p.footprints.iter().find(|f| f.id == id)) {
            self.footprints.push(f);
        } else if let Some(t) = design.routing.as_ref().and_then(|r| r.tracks.iter().find(|t| t.id == id)) {
            self.tracks.push(t);
        } else if let Some(v) = design.routing.as_ref().and_then(|r| r.vias.iter().find(|v| v.id == id)) {
            self.vias.push(v);
        } else if let Some(z) = design.routing.as_ref().and_then(|r| r.zones.iter().find(|z| z.id == id)) {
            self.zones.push(z);
        } else if let Some(s) = design.drawings.as_ref().and_then(|d| d.shapes.iter().find(|s| s.id() == id)) {
            self.shapes.push(s);
        } else if let Some(t) = design.drawings.as_ref().and_then(|d| d.texts.iter().find(|t| t.id == id)) {
            self.texts.push(t);
        } else if let Some(d) = design.drawings.as_ref().and_then(|d| d.dimensions.iter().find(|d| d.id == id)) {
            self.dimensions.push(d);
        } else if let Some(b) = dr.and_then(|d| d.barcodes.iter().find(|b| b.id == id)) {
            self.barcodes.push(b);
        } else if let Some(t) = dr.and_then(|d| d.board_items.text_boxes.iter().find(|t| t.id == id)) {
            self.text_boxes.push(t);
        } else if let Some(i) = dr.and_then(|d| d.board_items.images.iter().find(|i| i.id == id)) {
            self.images.push(i);
        } else if let Some(p) = dr.and_then(|d| d.board_items.points.iter().find(|p| p.id == id)) {
            self.points.push(p);
        } else if let Some(t) = dr.and_then(|d| d.tables.iter().find(|t| t.id == id)) {
            self.tables.push(t);
        } else if let Some((t, row, col)) = eda_model::table::parse_cell_item_id(id).and_then(|(tid, r, c)| dr.and_then(|d| d.tables.iter().find(|t| t.id == tid)).filter(|t| t.cell(r, c).is_some()).map(|t| (t, r, c))) {
            match self.cells.iter_mut().find(|(k, _)| k.id == t.id) {
                Some((_, sel)) => {
                    sel.insert((row, col));
                }
                None => self.cells.push((t, BTreeSet::from([(row, col)]))),
            }
        } else if lone_pad(design, model, id).is_some() {
            self.pads.push(id.to_string());
        } else if let Some(field) = field_as_text(design, model, id) {
            self.fields.push(field);
        } else {
            seen.remove(id);
            return false;
        }
        true
    }

    /// A group and everything below it: its items, and the groups it holds with theirs.
    fn add_group(&mut self, design: &'a Design, model: &ConstraintModel, g: &'a Group, seen: &mut BTreeSet<String>) {
        if !seen.insert(g.id.clone()) {
            return;
        }
        self.groups.push(g);
        for m in &g.member_ids {
            match design.drawings.as_ref().and_then(|d| d.group(m)) {
                Some(inner) => self.add_group(design, model, inner, seen),
                None => {
                    self.add_item(design, model, m, seen);
                }
            }
        }
    }

    fn resolve(design: &'a Design, model: &ConstraintModel, ids: &[String]) -> Result<Picked<'a>, Vec<CheckResult>> {
        let mut out = Picked::default();
        let mut seen = BTreeSet::new();
        for id in ids {
            if let Some(g) = design.drawings.as_ref().and_then(|d| d.group(id)) {
                out.add_group(design, model, g, &mut seen);
            } else if !out.add_item(design, model, id, &mut seen) {
                return Err(fail("clipboard.unknown_item", id, "no item of the board has this id"));
            }
        }
        Ok(out)
    }
}

/// The pad `id` of a placed footprint, copied on its own: `SaveSelection`'s `if( copy->Type() == PCB_FIELD_T || copy->Type() == PCB_PAD_T )` makes a new
/// `FOOTPRINT` at the pad's position and adds the pad to it. Here that footprint keeps the reference, orientation and side of the one the pad is on (KiCad's
/// is a fresh one, unnamed, at 0 degrees on the front, the pad keeping its own angle and layers: the same copper on the board) and has no library name, so
/// a paste makes a footprint of that one pad. The pad keeps its edit (as the only pad edit) and its net. Returns the part with no footprint name, the
/// one-pad footprint, its pose (at the pad), and the pad's edit.
fn lone_pad(design: &Design, model: &ConstraintModel, id: &str) -> Option<(eda_model::Part, Footprint, FootprintInstance, eda_model::fp_edit::FootprintEdit)> {
    use eda_model::fp_edit::{pad_index, parse_pad_id, FootprintEdit};
    let (reference, number, nth) = parse_pad_id(id)?;
    let fp = design.placement.as_ref()?.footprints.iter().find(|f| f.id == reference)?;
    let part = model.part(&reference)?;
    let footprint = model.footprint_of(part)?;
    let mut pad = footprint.pads.get(pad_index(&footprint, &number, nth)?)?.clone();
    let at = eda_model::footprint::to_board(fp, pad.at);
    pad.at = (eda_model::ir::Nm::ZERO, eda_model::ir::Nm::ZERO);
    let one = Footprint { name: String::new(), pads: vec![pad], courtyard: None, courtyard_outlines: vec![], model: None, models3d: vec![], art: Default::default(), library: None };
    let mut edit = FootprintEdit::new(&reference);
    edit.pads = design.footprint_edit(&reference).into_iter().flat_map(|e| e.pads.iter()).filter(|p| p.number == number && p.nth.max(1) == nth.max(1)).map(|p| eda_model::fp_edit::PadEdit { nth: 1, ..p.clone() }).collect();
    let part = eda_model::Part { footprint: Some(String::new()), package: None, ..part.clone() };
    Some((part, one, FootprintInstance { at, ..fp.clone() }, edit))
}

/// The field `id` (`REF:Reference`, `REF:Value`, `REF:<name>`) of a placed footprint as the free text `CLIPBOARD_IO::SaveSelection` writes for it: a
/// `PCB_TEXT` with the field's position, layer, text attributes and text, turned by `GetDrawRotation()` (a kept-upright field's angle brought into
/// (-90, 90]), `${VALUE}` and `${REFERENCE}` replaced by the footprint's value and reference. (Hidden fields come over shown: `Text` has no visibility.)
fn field_as_text(design: &Design, model: &ConstraintModel, id: &str) -> Option<(Text, TextExtra)> {
    use eda_model::fp_edit::{effective_reference, effective_value, parse_field_id};
    let (reference, name) = parse_field_id(id)?;
    let fp = design.placement.as_ref()?.footprints.iter().find(|f| f.id == reference)?;
    let part = model.part(reference)?;
    let value = part.value.clone().unwrap_or_else(|| reference.to_string());
    let (layout, text) = match name {
        "Reference" => {
            let footprint = model.footprint_of(part)?;
            let l = effective_reference(design, fp, &footprint);
            let t = l.shown(reference).to_string();
            (l, t)
        }
        "Value" => {
            let l = effective_value(design, fp);
            let t = l.shown(&value).to_string();
            (l, t)
        }
        other => {
            let f = design.footprint_edit(reference)?.fields.iter().find(|f| f.name == other)?;
            (f.layout.clone(), f.text.clone())
        }
    };
    let text = match text.as_str() {
        "${VALUE}" => value,
        "${REFERENCE}" => reference.to_string(),
        _ => text,
    };
    let mut angle = layout.board_angle(fp);
    if layout.keep_upright {
        // `while( rotation > ANGLE_90 ) rotation -= ANGLE_180; while( rotation <= -ANGLE_90 ) rotation += ANGLE_180;`
        while angle > 90_000 {
            angle -= 180_000;
        }
        while angle <= -90_000 {
            angle += 180_000;
        }
    }
    let justify = match layout.halign {
        i8::MIN..=-1 => eda_model::ir::TextJustify::Left,
        0 => eda_model::ir::TextJustify::Center,
        _ => eda_model::ir::TextJustify::Right,
    };
    let t = Text {
        id: format!("clipfield:{id}"),
        content: text,
        at: layout.board_position(fp),
        angle: angle.rem_euclid(360_000) as Millideg,
        layer: layout.layer.clone(),
        size_nm: layout.size.1,
        stroke_width: layout.thickness,
        justify,
        mirror: layout.mirror,
    };
    let valign = match layout.valign {
        i8::MIN..=-1 => eda_model::ir::TextVAlign::Top,
        0 => eda_model::ir::TextVAlign::Center,
        _ => eda_model::ir::TextVAlign::Bottom,
    };
    let extra = TextExtra { id: t.id.clone(), width_nm: (layout.size.0 != layout.size.1).then_some(layout.size.0), valign, bold: layout.bold, italic: layout.italic, knockout: layout.knockout, ..Default::default() };
    Some((t, extra))
}

/// A footprint's part and geometry, and its pose moved to `at`.
fn fp_pieces<'m>(model: &'m ConstraintModel, fp: &FootprintInstance, at: Point) -> Result<(&'m eda_model::Part, Footprint, FootprintInstance), Vec<CheckResult>> {
    let part = model.part(&fp.id).ok_or_else(|| fail("clipboard.unknown_part", &fp.id, "footprint id has no matching part in the constraint model"))?;
    let footprint = model.footprint_of(part).ok_or_else(|| fail("clipboard.no_footprint", &fp.id, "part has no resolvable footprint geometry"))?;
    Ok((part, footprint, FootprintInstance { at, ..fp.clone() }))
}

// ------------------------------------------------------------------- export

/// `CLIPBOARD_IO::SaveSelection`: the text of a Copy of `ids` (placed parts' references and track, via, zone, shape, text,
/// dimension and group ids), with `reference` as the point the copy is measured from -- the point a Paste will put back on
/// the cursor.
pub fn export_pcb_clipboard(design: &Design, model: &ConstraintModel, ids: &[String], reference: Point) -> Result<String, Vec<CheckResult>> {
    export_pcb_clipboard_with(design, model, ids, reference, None)
}

/// [`export_pcb_clipboard`] with the board's zone fills: a copied zone is written with its current fill, moved with it, and `(fill yes ..)` when it is filled
/// (`PCB_IO_KICAD_SEXPR::format( const ZONE* )` writes the `(filled_polygon ..)` whatever the control flags, R6-Z1), so a paste carries the fill.
pub fn export_pcb_clipboard_with(design: &Design, model: &ConstraintModel, ids: &[String], reference: Point, fills: Option<&crate::zone_fills::KicadFills>) -> Result<String, Vec<CheckResult>> {
    // The items' custom properties go with them (`CLIPBOARD_IO::SaveSelection` writes clones, `FormatCustomProperties`): into the forms of the uuids they were written as
    // (`crate::custom_props_io`), a pad's by the uuid map its footprint's writing keeps.
    let custom = design.drawings.as_ref().map(|d| &d.custom_properties).filter(|c| !c.is_empty());
    let own_map = custom.is_some() && crate::uuid_map_snapshot().is_none();
    if own_map {
        crate::start_uuid_map();
    }
    let r = clipboard_items(design, model, ids, reference, fills);
    let map = if own_map { Some(crate::take_uuid_map()) } else { custom.and_then(|_| crate::uuid_map_snapshot()) };
    let (mut out, written) = r?;
    if let Some(custom) = custom {
        let at = |out: &str, u: &str| out.find(&format!("(uuid {})", sexpr_str(u))).unwrap_or(usize::MAX);
        let mut uuid_of: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        for id in custom.keys() {
            let mut best: Option<String> = written.get(id).and_then(|v| v.first().cloned());
            if best.is_none() {
                for (u, our) in map.iter().flatten() {
                    if our == id && best.as_ref().is_none_or(|b| at(&out, u) < at(&out, b)) {
                        best = Some(u.clone());
                    }
                }
            }
            if best.is_none() && design.drawings.as_ref().is_some_and(|d| d.is_group(id)) {
                best = Some(duid(&format!("clip:group:{id}")));
            }
            if let Some(u) = best {
                uuid_of.insert(id.clone(), u);
            }
        }
        crate::custom_props_io::inject(&mut out, custom, &uuid_of);
    }
    Ok(out)
}

/// [`export_pcb_clipboard_with`]'s text, the custom properties aside, and the uuids each item was written as.
fn clipboard_items(design: &Design, model: &ConstraintModel, ids: &[String], reference: Point, fills: Option<&crate::zone_fills::KicadFills>) -> Result<(String, BTreeMap<String, Vec<String>>), Vec<CheckResult>> {
    let picked = Picked::resolve(design, model, ids)?;
    if picked.total() == 0 {
        return Err(fail("clipboard.empty", "copy", "nothing to copy: none of the items is a footprint, track, via, zone, graphic, text or dimension"));
    }
    let (dx, dy) = (-reference.x, -reference.y);
    let mv = |p: Point| Point { x: p.x + dx, y: p.y + dy };
    let fp_pieces = |fp: &FootprintInstance| fp_pieces(model, fp, mv(fp.at));
    // A footprint's own zones (`Zone::parent_footprint`), moved with it, written inside it as `format( FOOTPRINT )` writes its `Zones()` (`CLIPBOARD_IO::SaveSelection` copies
    // the footprint whole: UI-LEFT PP14), a copper one on its net of `nets` (none on a footprint alone).
    let own_zones = |id: &str, nets: &BTreeMap<&str, usize>| -> String {
        let mut text = String::new();
        for z in design.routing.iter().flat_map(|r| r.zones.iter()).filter(|z| z.parent_footprint.as_deref() == Some(id)) {
            let mut moved = z.clone();
            moved.outline = z.outline.iter().map(|p| mv(*p)).collect();
            moved.holes = z.holes.iter().map(|h| h.iter().map(|p| mv(*p)).collect()).collect();
            let n = if z.is_rule_area { 0 } else { nets.get(z.net.as_str()).copied().unwrap_or(0) };
            let uuid = duid(&format!("clip:zone:{}", z.id));
            write_zone(&mut text, &moved, &ZoneArgs { net: n, locked: false, uuid: &uuid, fills: &[], filled: false, enabled_layers: None, thieving: None, arc_rings: None, layer_props: None, teardrop_as_read: false });
        }
        text
    };

    // A footprint on its own: bare, its pads on no net (`for( PAD* pad : newFootprint.Pads() ) pad->SetNetCode( 0 )`).
    // `aSelected.Size() == 1 && aSelected.Front()->Type() == PCB_FOOTPRINT_T`: a selected group is a `PCB_GROUP_T`, so a group of one footprint takes the board branch
    if picked.total() == 1 && picked.footprints.len() == 1 && picked.groups.is_empty() {
        let (part, footprint, moved) = fp_pieces(picked.footprints[0])?;
        let mut out = String::new();
        let zones = own_zones(&moved.id, &BTreeMap::new());
        let uuid = write_footprint(&mut out, &moved, part, &footprint, &BTreeMap::new(), model, design, false, &zones, &FpExtra::of(design, &moved.id, &footprint), &Default::default());
        return Ok((out, BTreeMap::from([(moved.id.clone(), vec![uuid])])));
    }

    // Net names the items use, numbered from 1 in name order -- the table the text carries.
    let mut names: BTreeSet<&str> = BTreeSet::new();
    names.extend(picked.tracks.iter().map(|t| t.net.as_str()));
    names.extend(picked.vias.iter().map(|v| v.net.as_str()));
    names.extend(picked.zones.iter().filter(|z| !z.is_rule_area).map(|z| z.net.as_str()));
    for fp in &picked.footprints {
        let prefix = format!("{}.", fp.id);
        for n in &model.nets {
            if n.pins.iter().any(|p| p.starts_with(&prefix)) {
                names.insert(n.name.as_str());
            }
        }
    }
    for id in &picked.pads {
        // the pad's own pin (`REF.NUM`)
        let pin = id.split('#').next().unwrap_or(id);
        names.extend(model.nets.iter().filter(|n| n.pins.iter().any(|p| p == pin)).map(|n| n.name.as_str()));
    }
    names.remove("");
    let net_num: BTreeMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (*n, i + 1)).collect();
    let net_n = |name: &str| net_num.get(name).copied().unwrap_or(0);

    let mut out = String::new();
    writeln!(out, "(kicad_pcb").unwrap();
    writeln!(out, "\t(version 20241229)").unwrap();
    writeln!(out, "\t(generator \"pcbnew\")").unwrap();
    writeln!(out, "\t(generator_version \"9.0\")").unwrap();
    write_layers(&mut out, &model.board.layers, &model.board.layer_setup);
    writeln!(out, "\t(net 0 \"\")").unwrap();
    for (name, n) in &net_num {
        writeln!(out, "\t(net {n} {})", sexpr_str(name)).unwrap();
    }

    // Our item id -> the uuids it was written as, for the groups' `(members ..)`.
    let mut written: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for fp in &picked.footprints {
        let (part, footprint, moved) = fp_pieces(fp)?;
        let zones = own_zones(&moved.id, &net_num);
        let uuid = write_footprint(&mut out, &moved, part, &footprint, &net_num, model, design, false, &zones, &FpExtra::of(design, &moved.id, &footprint), &Default::default());
        written.entry(fp.id.clone()).or_default().push(uuid);
    }
    for id in &picked.pads {
        let Some((part, one, pose, edit)) = lone_pad(design, model, id) else { continue };
        let moved = FootprintInstance { at: mv(pose.at), ..pose };
        // The footprint the pad is on says nothing of this one (its uuid, holes, mask and zone settings are the whole footprint's).
        let mut bare = design.clone();
        if let Some(d) = bare.drawings.as_mut() {
            d.footprint_extras.retain(|e| e.id != moved.id);
            d.footprint_edits.retain(|e| e.id != moved.id);
            d.zone_overrides.retain(|z| z.id != moved.id);
        }
        let extra = FpExtra { edit: Some(&edit), attrs: bare.effective_attrs(&moved.id, &one), own: None };
        write_footprint(&mut out, &moved, &part, &one, &net_num, model, &bare, false, "", &extra, &Default::default());
    }
    for t in &picked.tracks {
        let (n, w, layer) = (net_n(&t.net), mm(t.width), sexpr_str(&t.layer));
        if let Some((start, mid, end)) = t.arc() {
            let (s, m, e) = (mv(start), mv(mid), mv(end));
            let uuid = duid(&format!("clip:arc:{}", t.id));
            writeln!(out, "\t(arc (start {} {}) (mid {} {}) (end {} {}) (width {w}) (layer {layer}) (net {n}) (uuid \"{uuid}\"))", mm(s.x), mm(s.y), mm(m.x), mm(m.y), mm(e.x), mm(e.y)).unwrap();
            written.entry(t.id.clone()).or_default().push(uuid);
            continue;
        }
        for (j, pair) in t.pts.windows(2).enumerate() {
            let (a, b) = (mv(pair[0]), mv(pair[1]));
            let uuid = duid(&format!("clip:segment:{}:{j}", t.id));
            writeln!(out, "\t(segment (start {} {}) (end {} {}) (width {w}) (layer {layer}) (net {n}) (uuid \"{uuid}\"))", mm(a.x), mm(a.y), mm(b.x), mm(b.y)).unwrap();
            written.entry(t.id.clone()).or_default().push(uuid);
        }
    }
    for v in &picked.vias {
        let at = mv(v.at);
        let uuid = duid(&format!("clip:via:{}", v.id));
        writeln!(out, "\t(via (at {} {}) (size {}) (drill {}) (layers {} {}) (net {}) (uuid \"{uuid}\"))", mm(at.x), mm(at.y), mm(v.diameter), mm(v.drill), sexpr_str(&v.from_layer), sexpr_str(&v.to_layer), net_n(&v.net)).unwrap();
        written.entry(v.id.clone()).or_default().push(uuid);
    }
    for z in &picked.zones {
        let mut moved = (*z).clone();
        moved.outline = z.outline.iter().map(|p| mv(*p)).collect();
        moved.holes = z.holes.iter().map(|h| h.iter().map(|p| mv(*p)).collect()).collect();
        let n = if z.is_rule_area { 0 } else { net_n(&z.net) };
        let uuid = duid(&format!("clip:zone:{}", z.id));
        // the zone's current fill, moved as the zone is (`ZONE::Move` of a copy), and its `IsFilled`
        let current = fills.and_then(|k| k.current(z));
        let layer_fills: Vec<(String, Vec<crate::zone_fills::KicadRing>)> = match &current {
            Some(e) => z.layer_set().into_iter().map(|layer| (layer.to_string(), e.layers.get(layer).map(|rings| rings.iter().map(|r| crate::zone_fills::KicadRing { island: r.island, pts: r.pts.iter().map(|p| [p[0] + dx.get(), p[1] + dy.get()]).collect() }).collect()).unwrap_or_default())).collect(),
            None => Vec::new(),
        };
        let filled = current.as_ref().is_some_and(|e| !e.unfilled);
        write_zone(&mut out, &moved, &ZoneArgs { net: n, locked: false, uuid: &uuid, fills: &layer_fills, filled, enabled_layers: None, thieving: None, arc_rings: None, layer_props: None, teardrop_as_read: false });
        written.entry(z.id.clone()).or_default().push(uuid);
    }
    for s in &picked.shapes {
        let mut moved = (*s).clone();
        moved.translate(dx, dy);
        // a polygon's holes move with it (UI-LEFT-2 PP10)
        let mut style = design.drawings.as_ref().and_then(|d| d.board_items.style_of(s.id())).cloned();
        if let Some(st) = style.as_mut() {
            for p in st.holes.iter_mut().flatten() {
                *p = eda_model::ir::Point { x: p.x + dx, y: p.y + dy };
            }
        }
        let uuid = write_shape(&mut out, &moved, false, style.as_ref(), 0);
        // `write_shape` seeds its uuid by the shape's own id, which is what a group's members name.
        written.entry(s.id().to_string()).or_default().push(uuid);
    }
    for t in &picked.texts {
        let mut moved = (*t).clone();
        moved.at = mv(t.at);
        let uuid = write_text(&mut out, &moved, false);
        written.entry(t.id.clone()).or_default().push(uuid);
    }
    for d in &picked.dimensions {
        let mut moved = (*d).clone();
        eda_connectivity::dimension::translate_dimension(&mut moved, dx, dy);
        let geom = eda_connectivity::dimension::compute_dimension_geometry(&moved);
        let uuid = duid(&format!("clip:dimension:{}", d.id));
        let text_uuid = duid(&format!("clip:dimension:{}:text", d.id));
        write_dimension(&mut out, &moved, &DimensionArgs { uuid: &uuid, text_uuid: &text_uuid, locked: false, text: &geom.text, text_at: (geom.text_at.x, geom.text_at.y), text_angle_millideg: geom.text_angle });
        written.entry(d.id.clone()).or_default().push(uuid);
    }
    // Groups last, as KiCad writes them: a group names its members by uuid, and the parser resolves them once every item is read.
    for (t, extra) in &picked.fields {
        let mut moved = t.clone();
        moved.at = mv(t.at);
        let extra = (!extra.is_default()).then_some(extra);
        write_text_with(&mut out, &moved, false, extra);
    }
    for b in &picked.barcodes {
        let mut moved = (*b).clone();
        moved.at = mv(b.at);
        let uuid = crate::barcode_io::write(&mut out, &moved, false);
        written.entry(b.id.clone()).or_default().push(uuid);
    }
    // Text boxes, reference images and points (a point is in no group: `IsGroupableType`), each moved by minus the reference point.
    let mut items = eda_model::pcb_items::BoardItems::default();
    for t in &picked.text_boxes {
        let mut moved = (*t).clone();
        moved.start = mv(t.start);
        moved.end = mv(t.end);
        for q in moved.pts.iter_mut() {
            *q = mv(*q);
        }
        items.text_boxes.push(moved);
    }
    for i in &picked.images {
        let mut moved = (*i).clone();
        moved.at = mv(i.at);
        items.images.push(moved);
    }
    for q in &picked.points {
        let mut moved = (*q).clone();
        moved.at = mv(q.at);
        items.points.push(moved);
    }
    crate::pcb_items_io::write_all(&mut out, &items, &|_| false, &mut written);
    for t in &picked.tables {
        let mut moved = (*t).clone();
        moved.translate(dx, dy);
        let uuid = crate::pcb_table::write(&mut out, &moved, false);
        written.entry(t.id.clone()).or_default().push(uuid);
    }
    for (t, sel) in &picked.cells {
        // a cell of a table copied whole is in that table already (`parentIsPromoted` the other way round: the table is the item)
        if picked.tables.iter().any(|w| w.id == t.id) {
            continue;
        }
        let mut moved = t.selected_block(sel);
        moved.translate(dx, dy);
        let uuid = crate::pcb_table::write(&mut out, &moved, false);
        written.entry(t.id.clone()).or_default().push(uuid);
    }
    write_groups(&mut out, &picked.groups, &written, &|g| duid(&format!("clip:group:{}", g.id)), &|_| false);
    writeln!(out, ")").unwrap();
    Ok((out, written))
}

// -------------------------------------------------------------------- parse

/// The zones of a clipboard text with the fills it holds of each (R6-Z1, [`crate::zone_fills::entry_of_pasted_zone`]): the zones as
/// [`parse_pcb_clipboard`] reads them (with their uuids) and every `(filled_polygon ..)` of the text.
pub fn pcb_clipboard_zone_fills(text: &str) -> (Vec<eda_model::ir::Zone>, Vec<crate::zone_fills::ScannedFill>) {
    let zones = parse_pcb_clipboard(text).map(|c| c.zones).unwrap_or_default();
    (zones, crate::zone_fills::scan_zone_fills(text))
}

/// `CLIPBOARD_IO::Parse`: the items of a clipboard text -- a whole `(kicad_pcb ..)`, or one `(footprint ..)`.
pub fn parse_pcb_clipboard(text: &str) -> Result<Clipboard, Vec<CheckResult>> {
    let body = text.trim_start_matches('\u{feff}').trim();
    let bare = body.starts_with("(footprint") || body.starts_with("(module");
    let wrapped = if bare {
        // A footprint alone: put it on a board that has nothing else, as `PCB_IO_KICAD_SEXPR::Parse` hands it back without one. One that KiCad 10
        // placed with a `(transform ...)` gets a header of its own format (`fp_transform`).
        let version = if body.contains("(transform") { crate::fp_transform::FIRST_FP_AFFINE_TRANSFORM } else { 20241229 };
        format!("(kicad_pcb (version {version}) (generator \"pcbnew\") {body})")
    } else if body.starts_with("(kicad_pcb") {
        body.to_string()
    } else {
        return Err(fail("clipboard.not_kicad", "paste", "the clipboard does not hold KiCad PCB items"));
    };
    let (design, model, _notes) = crate::import::import_kicad_pcb(&wrapped)?;

    let mut clip = Clipboard { bare_footprint: bare, ..Default::default() };
    if let Some(rt) = &design.routing {
        clip.tracks = rt.tracks.clone();
        clip.vias = rt.vias.clone();
        clip.zones = rt.zones.clone();
    }
    if let Some(dr) = &design.drawings {
        clip.shapes = dr.shapes.clone();
        clip.shape_style = dr.shapes.iter().map(|s| dr.board_items.style_of(s.id()).cloned()).collect();
        clip.texts = dr.texts.clone();
        clip.dimensions = dr.dimensions.clone();
        clip.barcodes = dr.barcodes.clone();
        clip.text_boxes = dr.board_items.text_boxes.clone();
        clip.images = dr.board_items.images.clone();
        clip.points = dr.board_items.points.clone();
        clip.tables = dr.tables.clone();
    }
    let mut fp_index: BTreeMap<String, usize> = BTreeMap::new();
    for fp in design.placement.iter().flat_map(|p| p.footprints.iter()) {
        let part = model.part(&fp.id);
        let prefix = format!("{}.", fp.id);
        let mut pad_nets: Vec<(String, String)> = Vec::new();
        for n in &model.nets {
            for pin in n.pins.iter().filter(|p| p.starts_with(&prefix)) {
                pad_nets.push((pin[prefix.len()..].to_string(), n.name.clone()));
            }
        }
        pad_nets.sort();
        fp_index.insert(fp.id.clone(), clip.footprints.len());
        let definition = part.and_then(|p| model.footprint_of(p));
        let zone_overrides = definition.as_ref().and_then(|d| {
            let numbers: Vec<&str> = d.pads.iter().map(|p| p.number.as_str()).collect();
            design.zone_overrides_of(&fp.id, &d.name, &numbers)
        });
        clip.footprints.push(ClipFootprint {
            // The importer keeps a repeated reference apart with a `#n` suffix; the text had the plain one.
            reference: fp.id.split('#').next().unwrap_or(&fp.id).to_string(),
            value: part.and_then(|p| p.value.clone()),
            name: part.and_then(|p| p.footprint.clone()).unwrap_or_default(),
            at: fp.at,
            rot: fp.rot,
            side: fp.side,
            label: fp.label,
            definition,
            pad_nets,
            edit: design.footprint_edit(&fp.id).cloned(),
            zone_overrides,
            extra: design.drawings.as_ref().and_then(|d| d.footprint_extras.iter().find(|e| e.id == fp.id)).cloned(),
        });
    }
    if let Some(dr) = &design.drawings {
        // The importer lists an inner group before the group that holds it, so a group's position is known by then.
        let mut group_index: BTreeMap<&str, usize> = BTreeMap::new();
        for g in &dr.groups {
            let members: Vec<ClipRef> = g
                .member_ids
                .iter()
                .filter_map(|m| {
                    group_index.get(m.as_str()).copied().map(ClipRef::Group).or_else(|| clip.tracks
                        .iter()
                        .position(|t| &t.id == m)
                        .map(ClipRef::Track)
                        .or_else(|| clip.vias.iter().position(|v| &v.id == m).map(ClipRef::Via))
                        .or_else(|| clip.zones.iter().position(|z| &z.id == m).map(ClipRef::Zone))
                        .or_else(|| clip.shapes.iter().position(|s| s.id() == m).map(ClipRef::Shape))
                        .or_else(|| clip.texts.iter().position(|t| &t.id == m).map(ClipRef::Text))
                        .or_else(|| clip.dimensions.iter().position(|d| &d.id == m).map(ClipRef::Dimension))
                        .or_else(|| clip.barcodes.iter().position(|b| &b.id == m).map(ClipRef::Barcode))
                        .or_else(|| clip.text_boxes.iter().position(|t| &t.id == m).map(ClipRef::TextBox))
                        .or_else(|| clip.images.iter().position(|i| &i.id == m).map(ClipRef::Image))
                        .or_else(|| clip.tables.iter().position(|t| &t.id == m).map(ClipRef::Table))
                        .or_else(|| fp_index.get(m).copied().map(ClipRef::Footprint)))
                })
                .collect();
            group_index.insert(g.id.as_str(), clip.groups.len());
            clip.groups.push(ClipGroup { name: g.name.clone(), members, design_block: g.design_block.clone() });
        }
        for id in &dr.locked_ids {
            let m = id.as_str();
            let r = group_index
                .get(m)
                .copied()
                .map(ClipRef::Group)
                .or_else(|| clip.tracks.iter().position(|t| t.id == m).map(ClipRef::Track))
                .or_else(|| clip.vias.iter().position(|v| v.id == m).map(ClipRef::Via))
                .or_else(|| clip.zones.iter().position(|z| z.id == m).map(ClipRef::Zone))
                .or_else(|| clip.shapes.iter().position(|s| s.id() == m).map(ClipRef::Shape))
                .or_else(|| clip.texts.iter().position(|t| t.id == m).map(ClipRef::Text))
                .or_else(|| clip.dimensions.iter().position(|d| d.id == m).map(ClipRef::Dimension))
                .or_else(|| clip.barcodes.iter().position(|b| b.id == m).map(ClipRef::Barcode))
                .or_else(|| clip.text_boxes.iter().position(|t| t.id == m).map(ClipRef::TextBox))
                .or_else(|| clip.images.iter().position(|i| i.id == m).map(ClipRef::Image))
                .or_else(|| clip.tables.iter().position(|t| t.id == m).map(ClipRef::Table))
                .or_else(|| fp_index.get(m).copied().map(ClipRef::Footprint));
            if let Some(r) = r {
                clip.locked.push(r);
            }
        }
        // the items' custom properties (`(custom_property ..)`, read by the importer by item id), and a footprint's pads' by its `REF.NUM`
        for (id, props) in &dr.custom_properties {
            let m = id.as_str();
            let item = group_index
                .get(m)
                .copied()
                .map(ClipRef::Group)
                .or_else(|| clip.tracks.iter().position(|t| t.id == m).map(ClipRef::Track))
                .or_else(|| clip.vias.iter().position(|v| v.id == m).map(ClipRef::Via))
                .or_else(|| clip.zones.iter().position(|z| z.id == m).map(ClipRef::Zone))
                .or_else(|| clip.shapes.iter().position(|s| s.id() == m).map(ClipRef::Shape))
                .or_else(|| clip.texts.iter().position(|t| t.id == m).map(ClipRef::Text))
                .or_else(|| clip.dimensions.iter().position(|d| d.id == m).map(ClipRef::Dimension))
                .or_else(|| clip.barcodes.iter().position(|b| b.id == m).map(ClipRef::Barcode))
                .or_else(|| clip.text_boxes.iter().position(|t| t.id == m).map(ClipRef::TextBox))
                .or_else(|| clip.images.iter().position(|i| i.id == m).map(ClipRef::Image))
                .or_else(|| clip.tables.iter().position(|t| t.id == m).map(ClipRef::Table))
                .or_else(|| fp_index.get(m).copied().map(ClipRef::Footprint));
            if let Some(r) = item {
                clip.custom.push((r, String::new(), props.clone()));
            } else if let Some((fp, pad)) = fp_index.iter().find_map(|(f, i)| m.strip_prefix(f.as_str()).and_then(|rest| rest.strip_prefix('.')).map(|pad| (*i, pad))) {
                clip.custom.push((ClipRef::Footprint(fp), pad.to_string(), props.clone()));
            }
        }
    }
    if clip.is_empty() {
        return Err(fail("clipboard.empty", "paste", "the KiCad text on the clipboard holds no footprint, track, via, zone, graphic, text, dimension or table"));
    }
    Ok(clip)
}

#[cfg(test)]
mod tests {
    use eda_model::units::Nm;
    use super::*;
    use eda_model::ir::{ArrowDirection, DimensionKind, DimensionTextPosition, DimensionUnits, DimensionUnitsFormat, DrawingsSection, PlacementSection, Provenance, RoutingSection, TextJustify};
    use eda_model::{Net, Part, Pin, PinKind};

    fn p(x: Nm, y: Nm) -> Point {
        Point { x, y }
    }

    fn part(reference: &str, package: &str, nets: usize) -> Part {
        let pins = (1..=nets).map(|n| Pin { number: n.to_string(), name: None, kind: PinKind::Passive }).collect();
        Part { reference: reference.into(), mpn: None, lcsc: None, value: Some(format!("{reference}_val")), package: Some(package.into()), footprint: Some(package.into()), pins, body_nm: None, symbol: None, datasheet: None, edge: None }
    }

    /// A board with a footprint on a net, and one of every other kind of item, a group over three of them.
    fn fixture() -> (Design, ConstraintModel) {
        let model = ConstraintModel {
            parts: vec![part("C1", "0603", 2000), part("C2", "0603", 2000)],
            nets: vec![Net { name: "VIN".into(), pins: vec!["C1.1".into(), "C2.1".into()] }, Net { name: "GND".into(), pins: vec!["C1.2".into(), "C2.2".into()] }],
            ..Default::default()
        };
        let dimension = Dimension {
            id: "dim_a".into(),
            layer: "Dwgs.User".into(),
            kind: DimensionKind::Aligned { height: Nm::from_mm(2.0) },
            start: p(Nm::from_mm(30.0), Nm::from_mm(30.0)),
            end: p(Nm::from_mm(40.0), Nm::from_mm(30.0)),
            prefix: String::new(),
            suffix: String::new(),
            override_text: None,
            units: DimensionUnits::Mm,
            units_format: DimensionUnitsFormat::NoSuffix,
            precision: 2,
            suppress_trailing_zeros: true,
            text_position: DimensionTextPosition::Outside,
            keep_text_aligned: true,
            text_angle: 0,
            text_size_nm: Nm::from_mm(1.0),
            stroke_width: Nm::from_mm(0.15),
            arrow_length: Nm::from_mm(1.0),
            extension_offset: Nm::from_mm(0.3),
            extension_height: Nm::from_mm(0.5),
            arrow_direction: ArrowDirection::Inward,
            text_pos: None,
            text_frame: Default::default(),
            text_effects: Default::default(),
            text_thickness_nm: None,
        };
        let design = Design {
            footprint_library: None,
            sheet_contents: None,
            bus_aliases: vec![],
            symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "t".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: None,
            nets: None,
            placement: Some(PlacementSection {
                outline: vec![],
                footprints: vec![
                    FootprintInstance { id: "C1".into(), at: p(Nm::from_mm(110.0), Nm::from_mm(120.0)), rot: 90_000, side: Side::Top, label: LabelSide::Above },
                    FootprintInstance { id: "C2".into(), at: p(Nm::from_mm(120.0), Nm::from_mm(120.0)), rot: 0, side: Side::Bottom, label: LabelSide::Above },
                ],
                modules: vec![],
            }),
            routing: Some(RoutingSection {
                tracks: vec![
                    Track { id: "trk_a".into(), net: "VIN".into(), pins: vec![], layer: "F.Cu".into(), width: Nm::from_mm(0.25), pts: vec![p(Nm::from_mm(100.0), Nm::from_mm(100.0)), p(Nm::from_mm(110.0), Nm::from_mm(100.0)), p(Nm::from_mm(110.0), Nm::from_mm(105.0))], arc_mid_offset: None },
                    Track::new_arc("GND".into(), "B.Cu".into(), Nm::from_mm(0.3), p(Nm::from_mm(100.0), Nm::from_mm(110.0)), p(Nm::from_mm(105.0), Nm::from_mm(105.0)), p(Nm::from_mm(110.0), Nm::from_mm(110.0))),
                ],
                vias: vec![Via { id: "via_a".into(), net: "VIN".into(), at: p(Nm::from_mm(110.0), Nm::from_mm(105.0)), drill: Nm::from_mm(0.3), diameter: Nm::from_mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }],
                zones: vec![Zone { id: "zone_a".into(), net: "GND".into(), layer: "F.Cu".into(), outline: vec![p(Nm::from_mm(90.0), Nm::from_mm(90.0)), p(Nm::from_mm(95.0), Nm::from_mm(90.0)), p(Nm::from_mm(95.0), Nm::from_mm(95.0)), p(Nm::from_mm(90.0), Nm::from_mm(95.0))], ..Default::default() }],
                track_width_presets: vec![],
                via_presets: vec![],
                diff_pair_presets: vec![],
                teardrop_settings: Default::default(),
            }),
            drawings: Some(DrawingsSection {
                shapes: vec![Shape::Segment { id: "shp_a".into(), layer: "F.SilkS".into(), stroke_width: Nm::from_mm(0.15), filled: false, start: p(Nm::from_mm(100.0), Nm::from_mm(130.0)), end: p(Nm::from_mm(110.0), Nm::from_mm(130.0)) }],
                texts: vec![Text { id: "txt_a".into(), content: "hello".into(), at: p(Nm::from_mm(100.0), Nm::from_mm(140.0)), angle: 90_000, layer: "F.SilkS".into(), size_nm: Nm::from_mm(1.0), stroke_width: Nm::from_mm(0.15), justify: TextJustify::Left, mirror: false }],
                dimensions: vec![dimension],
                groups: vec![Group { id: "grp_a".into(), name: "block".into(), member_ids: vec!["shp_a".into(), "txt_a".into(), "zone_a".into()], design_block: String::new() }],
                locked_ids: vec!["trk_a".into()],
                ..Default::default()
            }),
        };
        let mut design = design;
        design.assign_missing_ids();
        (design, model)
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn arc_track_id(d: &Design) -> String {
        d.routing.as_ref().unwrap().tracks.iter().find(|t| t.arc().is_some()).unwrap().id.clone()
    }

    #[test]
    fn the_corner_smoothing_of_a_zone_travels_with_a_copy() {
        use eda_model::ir::ZoneSmoothing;
        let (mut design, model) = fixture();
        let z = &mut design.routing.as_mut().unwrap().zones[0];
        z.smoothing = ZoneSmoothing::Fillet;
        z.corner_radius = Nm::from_mm(2.0);
        let text = export_pcb_clipboard(&design, &model, &ids(&["zone_a"]), p(Nm::ZERO, Nm::ZERO)).unwrap();
        assert!(text.contains("(smoothing fillet)") && text.contains("(radius 2)"), "{text}");
        let clip = parse_pcb_clipboard(&text).unwrap();
        assert_eq!((clip.zones[0].smoothing, clip.zones[0].corner_radius), (ZoneSmoothing::Fillet, Nm::from_mm(2.0)));
    }

    #[test]
    fn how_zones_connect_to_a_footprint_and_its_pads_travels_with_a_copy() {
        use eda_model::ir::{FootprintZoneFacts, PadConnection, PadZoneOverride};
        let (mut design, model) = fixture();
        design.drawings.as_mut().unwrap().zone_overrides.push(eda_model::ir::FootprintZoneOverrides {
            id: "C1".into(),
            footprint: Some(FootprintZoneFacts { zone_connection: Some(PadConnection::None), clearance: Some(Nm::from_mm(0.9)) }),
            pads: vec![PadZoneOverride { number: "2".into(), zone_connection: Some(PadConnection::Full), thermal_gap: Some(Nm::from_mm(0.4)), thermal_spoke_width: Some(Nm::from_mm(0.3)), thermal_spoke_angle_mdeg: Some(30_000), clearance: Some(Nm::from_mm(0.6)) }],
        });
        // A footprint on its own, and the same one inside a board fragment: the text says the same, and the paste reads it back.
        for names in [ids(&["C1"]), ids(&["C1", "zone_a"])] {
            let text = export_pcb_clipboard(&design, &model, &names, p(Nm::from_mm(110.0), Nm::from_mm(120.0))).unwrap();
            assert!(text.contains("(zone_connect 0)") && text.contains("(clearance 0.9)"), "the footprint's own: {text}");
            assert!(text.contains("(zone_connect 2)") && text.contains("(thermal_gap 0.4)") && text.contains("(thermal_bridge_width 0.3)") && text.contains("(thermal_bridge_angle 30)"), "the pad's: {text}");
            let clip = parse_pcb_clipboard(&text).unwrap();
            let edit = clip.footprints[0].zone_overrides.as_ref().expect("the paste reads them back");
            assert_eq!(edit.footprint, Some(FootprintZoneFacts { zone_connection: Some(PadConnection::None), clearance: Some(Nm::from_mm(0.9)) }));
            assert_eq!(edit.pads.len(), 1, "{:?}", edit.pads);
            assert_eq!((edit.pads[0].number.as_str(), edit.pads[0].zone_connection, edit.pads[0].thermal_gap, edit.pads[0].thermal_spoke_width, edit.pads[0].thermal_spoke_angle_mdeg, edit.pads[0].clearance), ("2", Some(PadConnection::Full), Some(Nm::from_mm(0.4)), Some(Nm::from_mm(0.3)), Some(30_000), Some(Nm::from_mm(0.6))));
        }
        // C2 sets nothing, and its copy says so.
        let clip = parse_pcb_clipboard(&export_pcb_clipboard(&design, &model, &ids(&["C2"]), p(Nm::ZERO, Nm::ZERO)).unwrap()).unwrap();
        assert!(clip.footprints[0].zone_overrides.is_none());
    }

    #[test]
    fn a_copy_is_a_board_fragment_measured_from_the_reference_point() {
        let (design, model) = fixture();
        let arc = arc_track_id(&design);
        let text = export_pcb_clipboard(&design, &model, &ids(&["trk_a", arc.as_str(), "via_a", "zone_a", "shp_a", "txt_a", "dim_a"]), p(Nm::from_mm(100.0), Nm::from_mm(100.0))).unwrap();
        assert!(text.starts_with("(kicad_pcb"), "{text}");
        assert!(text.contains("(segment (start 0 0) (end 10 0) (width 0.25) (layer \"F.Cu\") (net 2)"), "{text}");
        assert!(text.contains("(arc (start 0 10) (mid 5 5) (end 10 10) (width 0.3) (layer \"B.Cu\") (net 1)"), "{text}");
        assert!(text.contains("(net 1 \"GND\")") && text.contains("(net 2 \"VIN\")"), "the nets the items use, by name");
        assert!(!text.contains("(locked"), "a copied item cannot be locked: {text}");
        assert!(text.contains("(layers") && text.contains("\"F.Cu\""), "{text}");
        assert!(!text.contains("(general") && !text.contains("(setup") && !text.contains("Edge.Cuts\") (uuid"), "only the items and the layers travel: {text}");
    }

    #[test]
    fn what_a_copy_wrote_pastes_back_as_the_same_items_at_the_origin() {
        let (design, model) = fixture();
        let arc = arc_track_id(&design);
        let text = export_pcb_clipboard(&design, &model, &ids(&["trk_a", arc.as_str(), "via_a", "zone_a", "shp_a", "txt_a", "dim_a", "C1", "C2", "grp_a"]), p(Nm::from_mm(100.0), Nm::from_mm(100.0))).unwrap();
        let clip = parse_pcb_clipboard(&text).unwrap();

        // The polyline track came back as its two segments, the arc as an arc.
        assert_eq!(clip.tracks.iter().filter(|t| t.net == "VIN").map(|t| t.pts.clone()).collect::<Vec<_>>().len(), 2);
        assert!(clip.tracks.iter().any(|t| t.arc().is_some() && t.net == "GND" && t.layer == "B.Cu" && t.pts[0] == p(Nm::ZERO, Nm::from_mm(10.0))), "{:?}", clip.tracks);
        assert_eq!(clip.vias.len(), 1);
        assert_eq!((clip.vias[0].at, clip.vias[0].net.as_str(), clip.vias[0].from_layer.as_str()), (p(Nm::from_mm(10.0), Nm::from_mm(5.0)), "VIN", "F.Cu"));
        assert_eq!((clip.zones.len(), clip.zones[0].net.as_str(), clip.zones[0].outline[0]), (1, "GND", p(Nm::from_mm(-10.0), Nm::from_mm(-10.0))));
        assert_eq!(clip.shapes[0].points(), vec![p(Nm::ZERO, Nm::from_mm(30.0)), p(Nm::from_mm(10.0), Nm::from_mm(30.0))]);
        assert_eq!((clip.texts[0].content.as_str(), clip.texts[0].at, clip.texts[0].angle), ("hello", p(Nm::ZERO, Nm::from_mm(40.0)), 90_000));
        assert_eq!((clip.dimensions[0].start, clip.dimensions[0].end), (p(Nm::from_mm(-70.0), Nm::from_mm(-70.0)), p(Nm::from_mm(-60.0), Nm::from_mm(-70.0))));

        assert_eq!(clip.footprints.len(), 2);
        let c1 = clip.footprints.iter().find(|f| f.reference == "C1").unwrap();
        assert_eq!((c1.at, c1.rot, c1.side), (p(Nm::from_mm(10.0), Nm::from_mm(20.0)), 90_000, Side::Top));
        assert_eq!(c1.pad_nets, vec![("1".to_string(), "VIN".to_string()), ("2".to_string(), "GND".to_string())]);
        assert!(c1.definition.as_ref().is_some_and(|d| d.pads.len() == 2), "{c1:?}");
        let c2 = clip.footprints.iter().find(|f| f.reference == "C2").unwrap();
        assert_eq!((c2.at, c2.side), (p(Nm::from_mm(20.0), Nm::from_mm(20.0)), Side::Bottom));

        // The group named three items, and still does.
        assert_eq!(clip.groups.len(), 1);
        assert_eq!(clip.groups[0].name, "block");
        let kinds: Vec<&str> = clip.groups[0].members.iter().map(|m| match m { ClipRef::Shape(_) => "shape", ClipRef::Text(_) => "text", ClipRef::Zone(_) => "zone", _ => "other" }).collect();
        assert_eq!(kinds.len(), 3);
        assert!(kinds.contains(&"shape") && kinds.contains(&"text") && kinds.contains(&"zone"), "{kinds:?}");
    }

    #[test]
    fn a_group_that_holds_a_group_copies_and_pastes_back_nested() {
        let (mut design, model) = fixture();
        let dr = design.drawings.as_mut().unwrap();
        dr.groups = vec![
            Group { id: "grp_outer".into(), name: "outer".into(), member_ids: vec!["grp_inner".into(), "txt_a".into()], design_block: String::new() },
            Group { id: "grp_inner".into(), name: "inner".into(), member_ids: vec!["shp_a".into(), "zone_a".into()], design_block: String::new() },
        ];
        // Copying the outer group takes the inner group and what is in it along (`PCB_GROUP::DeepClone`).
        let text = export_pcb_clipboard(&design, &model, &ids(&["grp_outer"]), p(Nm::from_mm(100.0), Nm::from_mm(100.0))).unwrap();
        assert_eq!(text.matches("\t(group ").count(), 2, "{text}");
        let clip = parse_pcb_clipboard(&text).unwrap();
        assert_eq!((clip.shapes.len(), clip.texts.len(), clip.zones.len()), (1, 1, 1), "the inner group's items travel too");
        assert_eq!(clip.groups.len(), 2);
        let inner = clip.groups.iter().position(|g| g.name == "inner").unwrap();
        let outer = clip.groups.iter().position(|g| g.name == "outer").unwrap();
        assert!(inner < outer, "an inner group is listed before the group that holds it");
        assert!(clip.groups[outer].members.contains(&ClipRef::Group(inner)), "{:?}", clip.groups[outer].members);
        assert_eq!(clip.groups[outer].members.len(), 2);
        assert_eq!(clip.groups[inner].members.len(), 2);
    }

    #[test]
    fn a_group_of_one_footprint_copies_as_a_board_with_its_group() {
        // `aSelected.Front()->Type()` is `PCB_GROUP_T`: the board branch, the group and the pads' nets kept
        let (mut design, model) = fixture();
        design.drawings.as_mut().unwrap().groups = vec![Group { id: "grp_one".into(), name: "one".into(), member_ids: vec!["C1".into()], design_block: String::new() }];
        let text = export_pcb_clipboard(&design, &model, &ids(&["grp_one"]), p(Nm::from_mm(110.0), Nm::from_mm(120.0))).unwrap();
        assert!(text.starts_with("(kicad_pcb"), "{text}");
        assert!(text.contains("(group") && text.contains("(net "), "{text}");
    }

    #[test]
    fn copied_cells_are_a_table_of_the_selected_block() {
        let (mut design, model) = fixture();
        let mut t = Table::new_grid("F.SilkS", p(Nm::from_mm(50.0), Nm::from_mm(50.0)), 3, 3, Nm::from_mm(10.0), Nm::from_mm(5.0), Nm::from_mm(0.1));
        t.id = "tbl_a".into();
        t.col_widths = vec![Nm::from_mm(10.0), Nm::from_mm(20.0), Nm::from_mm(30.0)];
        for (i, c) in t.cells.iter_mut().enumerate() {
            c.text = format!("c{i}");
        }
        design.drawings.as_mut().unwrap().tables.push(t);
        // the cells of the middle row, columns 1 and 2
        let text = export_pcb_clipboard(&design, &model, &ids(&["tbl_a:1:1", "tbl_a:1:2"]), p(Nm::ZERO, Nm::ZERO)).unwrap();
        assert!(text.contains("(table (column_count 2)"), "{text}");
        assert!(text.contains("(column_widths 20 30) (row_heights 5)"), "{text}");
        assert!(text.contains("\"c4\"") && text.contains("\"c5\"") && !text.contains("\"c0\"") && !text.contains("\"c3\""), "{text}");
        assert_eq!(text.matches("(table_cell").count(), 2, "{text}");
        assert!(text.contains("(start 60 55)"), "the table starts at the first cell's corner: {text}");
        // a cell of a table copied whole adds nothing
        let text = export_pcb_clipboard(&design, &model, &ids(&["tbl_a", "tbl_a:0:0"]), p(Nm::ZERO, Nm::ZERO)).unwrap();
        assert_eq!(text.matches("(table_cell").count(), 9, "{text}");
    }

    #[test]
    fn a_footprint_copied_alone_is_bare_and_has_its_pads_on_no_net() {
        let (design, model) = fixture();
        let text = export_pcb_clipboard(&design, &model, &ids(&["C1"]), p(Nm::from_mm(110.0), Nm::from_mm(120.0))).unwrap();
        assert!(text.trim_start().starts_with("(footprint"), "{text}");
        assert!(!text.contains("(net "), "a lone footprint travels without its nets: {text}");
        assert!(text.contains("(at 0 0 -90)"), "moved so its anchor is the origin: {text}");
        let clip = parse_pcb_clipboard(&text).unwrap();
        assert!(clip.bare_footprint);
        assert_eq!(clip.footprints.len(), 1);
        assert_eq!((clip.footprints[0].reference.as_str(), clip.footprints[0].at, clip.footprints[0].rot), ("C1", p(Nm::ZERO, Nm::ZERO), 90_000));
        assert!(clip.footprints[0].pad_nets.is_empty());
    }

    #[test]
    fn a_footprint_copied_in_kicad_10_99_reads_with_its_transform_and_its_own_zone() {
        // KiCad 10.99 (file version 20260616 on) writes a footprint's place as `(transform ...)` and the footprint's own zones in its library frame.
        let text = r#"(footprint "Test:KO" (layer "F.Cu") (uuid "44444444-4444-4444-8444-444444444444")
            (transform (translate 0 0) (rotate -90) (scale 1 1))
            (property "Reference" "U9" (at 0 -2 0) (layer "F.SilkS") (uuid "55555555-5555-4555-8555-555555555555") (effects (font (size 1 1) (thickness 0.15))))
            (pad "1" smd rect (at -1 0 -90) (size 0.5 0.6) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "66666666-6666-4666-8666-666666666666"))
            (zone (net 0) (net_name "") (layer "F.Cu") (uuid "77777777-7777-4777-8777-777777777777") (hatch edge 0.5)
                (connect_pads (clearance 0)) (min_thickness 0.25) (filled_areas_thickness no)
                (keepout (tracks not_allowed) (vias not_allowed) (pads allowed) (copperpour not_allowed) (footprints allowed))
                (fill (thermal_gap 0.5) (thermal_bridge_width 0.5))
                (polygon (pts (xy 1 0) (xy 2 0) (xy 2 1) (xy 1 1)))))"#;
        let clip = parse_pcb_clipboard(text).unwrap();
        assert!(clip.bare_footprint);
        assert_eq!((clip.footprints[0].reference.as_str(), clip.footprints[0].at, clip.footprints[0].rot), ("U9", p(Nm::ZERO, Nm::ZERO), 90_000));
        // `RotatePoint` by -90 takes the library point (x, y) to (-y, x) on the board.
        let zone = clip.zones.iter().find(|z| z.parent_footprint.as_deref() == Some("U9")).expect("the footprint's zone");
        assert_eq!(zone.outline, vec![p(Nm::ZERO, Nm::from_mm(1.0)), p(Nm::ZERO, Nm::from_mm(2.0)), p(Nm::from_mm(-1.0), Nm::from_mm(2.0)), p(Nm::from_mm(-1.0), Nm::from_mm(1.0))]);
    }

    #[test]
    fn kicad_tens_own_clipboard_with_nets_by_name_reads_too() {
        // What `CLIPBOARD_IO::SaveSelection` writes at KiCad 10: no net table, `(net "name")` on each item.
        let text = r#"(kicad_pcb (version 20260410) (generator "pcbnew") (generator_version "10.0")
            (layers (0 "F.Cu" signal) (31 "B.Cu" signal) (37 "F.SilkS" user))
            (segment (start 1 2) (end 6 2) (width 0.2) (layer "F.Cu") (net "Net-(R1-Pad1)") (uuid "11111111-1111-4111-8111-111111111111"))
            (via (at 6 2) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net "Net-(R1-Pad1)") (uuid "22222222-2222-4222-8222-222222222222"))
            (gr_text "note" (at 3 4 0) (layer "F.SilkS") (uuid "33333333-3333-4333-8333-333333333333") (effects (font (size 1 1) (thickness 0.15))))
        )"#;
        let clip = parse_pcb_clipboard(text).unwrap();
        assert_eq!((clip.tracks.len(), clip.tracks[0].net.as_str(), clip.tracks[0].pts.clone()), (1, "Net-(R1-Pad1)", vec![p(Nm::from_mm(1.0), Nm::from_mm(2.0)), p(Nm::from_mm(6.0), Nm::from_mm(2.0))]));
        assert_eq!((clip.vias.len(), clip.vias[0].net.as_str()), (1, "Net-(R1-Pad1)"));
        assert_eq!(clip.texts[0].content, "note");
    }

    #[test]
    fn text_that_is_not_kicad_items_is_refused() {
        assert_eq!(parse_pcb_clipboard("hello world").unwrap_err()[0].check, "clipboard.not_kicad");
        assert_eq!(parse_pcb_clipboard("(kicad_sch (version 1))").unwrap_err()[0].check, "clipboard.not_kicad");
        assert_eq!(parse_pcb_clipboard("(kicad_pcb (version 20241229) (layers (0 \"F.Cu\" signal)))").unwrap_err()[0].check, "clipboard.empty", "a board with nothing in it has nothing to paste");
        assert_eq!(export_pcb_clipboard(&fixture().0, &fixture().1, &ids(&["nope"]), p(Nm::ZERO, Nm::ZERO)).unwrap_err()[0].check, "clipboard.unknown_item");
    }
}
