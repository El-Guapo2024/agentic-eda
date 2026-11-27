//! Parts that come out of a library: a symbol's definition kept with the schematic ([`Cmd::EmbedLibSymbol`]) and a footprint put on
//! the board as a part of its own ([`Cmd::PlaceFootprint`]).
//!
//! Neither reads a library: the definition travels with the command (the studio's server fills it in from KiCad's installed
//! libraries), so what a command did replays and undoes the same on a machine without them.

use super::Board;
use eda_model::ir::{BoardPart, FootprintInstance, LabelSide, LibraryFootprint, LibrarySymbol, Point, Side};
use eda_model::{CheckResult, Part};
use std::collections::BTreeSet;

/// The reference prefix KiCad's own libraries and conventions give a footprint of this library or name: the letters a user would number
/// it with (`H1` for a mounting hole, `TP3` for a test point). `REF` where nothing says.
pub fn reference_prefix_for(footprint: &str) -> &'static str {
    let (lib, name) = footprint.split_once(':').unwrap_or(("", footprint));
    let (lib, name) = (lib.to_lowercase(), name.to_lowercase());
    let starts = |p: &str| lib.starts_with(p) || name.starts_with(p);
    if starts("mountinghole") {
        "H"
    } else if starts("testpoint") {
        "TP"
    } else if starts("fiducial") {
        "FID"
    } else if lib.starts_with("resistor") || name.starts_with("r_") {
        "R"
    } else if lib.starts_with("capacitor") || name.starts_with("c_") {
        "C"
    } else if lib.starts_with("inductor") || name.starts_with("l_") {
        "L"
    } else if lib.starts_with("led") || lib.starts_with("diode") || name.starts_with("d_") || name.starts_with("led_") {
        "D"
    } else if lib.starts_with("connector") || lib.starts_with("terminalblock") || lib.starts_with("pinheader") || lib.starts_with("pinsocket") {
        "J"
    } else if lib.starts_with("button_switch") {
        "SW"
    } else if lib.starts_with("crystal") {
        "Y"
    } else if lib.starts_with("fuse") {
        "F"
    } else if lib.starts_with("buzzer") {
        "BZ"
    } else if lib.starts_with("battery") {
        "BT"
    } else if lib.starts_with("relay") {
        "K"
    } else if lib.starts_with("jumper") {
        "JP"
    } else if lib.starts_with("transformer") {
        "T"
    } else if lib.starts_with("package_") || lib.starts_with("module") {
        "U"
    } else {
        "REF"
    }
}

impl Board<'_> {
    /// Every reference a new footprint must not take: the intent's parts, the placed footprints, the board's own parts.
    fn taken_references(&self) -> BTreeSet<String> {
        let mut out: BTreeSet<String> = self.model.parts.iter().map(|p| p.reference.clone()).collect();
        out.extend(self.placement().footprints.iter().map(|f| f.id.clone()));
        if let Some(dr) = &self.design.drawings {
            out.extend(dr.board_parts.iter().map(|b| b.reference.clone()));
        }
        out
    }

    /// [`Cmd::EmbedLibSymbol`].
    pub(crate) fn embed_lib_symbol(&mut self, symbol: &LibrarySymbol) -> Result<(), Vec<CheckResult>> {
        let Some((lib, name)) = symbol.lib_id.split_once(':') else {
            return Err(vec![CheckResult::fail("ops_bad_symbol", &symbol.lib_id, "a library symbol is named Library:Name")]);
        };
        if lib.is_empty() || name.is_empty() {
            return Err(vec![CheckResult::fail("ops_bad_symbol", &symbol.lib_id, "a library symbol is named Library:Name")]);
        }
        // The design's own copy wins (`SCH_EDITOR_CONTROL::Paste` looks in the screen's library symbols first), and so does a definition the intent
        // gives the model: neither is replaced by a library's.
        let kept = self.design.symbol_library.as_ref().is_some_and(|l| l.by_lib_id(&symbol.lib_id).is_some());
        if kept || self.model.symbols.iter().any(|s| s.lib_id == symbol.lib_id) {
            return Ok(());
        }
        let mut entry = symbol.clone();
        entry.published = true;
        entry.unit_count = entry.unit_count.max(1);
        for p in &mut entry.pins {
            p.id.clear();
        }
        let old_ids: Vec<String> = entry.graphics.iter().map(|g| g.id().to_string()).collect();
        for g in &mut entry.graphics {
            g.set_id(String::new());
        }
        entry.assign_missing_ids();
        // what the file keeps beside each graphic by its id -- a text's pen and `(hide yes)`, a line style, a shape's looks -- follows it to its new id (a library
        // symbol placed from a `.kicad_sym` keeps every look `SCH_IO_KICAD_SEXPR_PARSER` read; UI-LEFT-3 S3-5)
        fn rekey<V>(m: &mut std::collections::BTreeMap<String, V>, old: &[String], new: &[String]) {
            for (k, v) in std::mem::take(m) {
                if let Some(i) = old.iter().position(|o| *o == k) {
                    m.insert(new[i].clone(), v);
                }
            }
        }
        let new_ids: Vec<String> = entry.graphics.iter().map(|g| g.id().to_string()).collect();
        rekey(&mut entry.kicad.text_styles, &old_ids, &new_ids);
        rekey(&mut entry.kicad.stroke_types, &old_ids, &new_ids);
        rekey(&mut entry.kicad.graphic_looks, &old_ids, &new_ids);
        let lib = self.symbol_library_mut();
        lib.symbols.push(entry);
        lib.symbols.sort_by(|a, b| a.lib_id.cmp(&b.lib_id));
        Ok(())
    }

    /// [`Cmd::PlaceFootprint`].
    pub(crate) fn place_footprint(&mut self, footprint: &str, at: Point, reference: &str, value: &str, definition: Option<&LibraryFootprint>) -> Result<(), Vec<CheckResult>> {
        let name = footprint.trim();
        if name.is_empty() {
            return Err(vec![CheckResult::fail("ops_bad_footprint", "footprint", "there is no footprint to place")]);
        }
        // The pads must come from somewhere: the model knows the name (the intent's, a library's it resolved, the built-in table), or the command
        // brought the definition.
        let probe = Part { reference: "?".into(), mpn: None, lcsc: None, value: None, package: None, footprint: Some(name.to_string()), symbol: None, datasheet: None, pins: vec![], body_nm: None, edge: None };
        let known = self.model.footprint_of(&probe).is_some();
        if !known && definition.is_none() {
            return Err(vec![CheckResult::fail("ops_unknown_footprint", name, "no footprint with this name is installed or known to the board")]);
        }
        let taken = self.taken_references();
        let reference = if reference.trim().is_empty() {
            let prefix = reference_prefix_for(name);
            (1..).map(|n| format!("{prefix}{n}")).find(|r| !taken.contains(r)).expect("an unbounded range finds a free number")
        } else if taken.contains(reference.trim()) {
            return Err(vec![CheckResult::fail("ops_duplicate_reference", reference, format!("a footprint called '{}' is already on the board", reference.trim()))]);
        } else {
            reference.trim().to_string()
        };
        let value = if value.trim().is_empty() { name.rsplit(':').next().unwrap_or(name).to_string() } else { value.trim().to_string() };
        // (the pads with no copper are the record's, `put_library_record` below: `fp_on_board::with_copper_pads_only`)
        let stored = if known { None } else { definition.map(crate::fp_on_board::with_copper_pads_only) };
        // `at` is where the editor put it, in whole nanometres (`fp->SetPosition( cursorPos )`): the pointer was snapped to the grid on screen, so it is
        // not rounded again to the board's placement step (UI-LEFT P19).

        let dr = self.drawings_mut();
        dr.board_parts.push(BoardPart { reference: reference.clone(), value: Some(value), footprint: name.to_string(), definition: stored.clone(), pad_nets: Vec::new() });
        dr.board_parts.sort_by(|a, b| a.reference.cmp(&b.reference));
        let fps = &mut self.design.placement.as_mut().expect("a Board always carries a placement section").footprints;
        fps.push(FootprintInstance { id: reference.clone(), at, rot: 0, side: Side::Top, label: LabelSide::default() });
        self.sort_footprints();
        self.apply_board_defaults(&reference, name);
        // What the board's footprint has of the library's beyond the engine's footprint (UI-LEFT PP5): KiCad adds the library's footprint whole, so its pads keep their
        // layer sets, die lengths and properties, and it keeps its description, tags, margins, 3D body, dimensions, zones, tables ... The library's is the Footprint
        // Editor's entry where the project edited one, else the one the command brought.
        let lib = self.design.footprint_library.as_ref().and_then(|l| l.by_name(name)).cloned().or_else(|| definition.cloned());
        let target = self.model.footprint_of(&probe).or_else(|| stored.as_ref().map(LibraryFootprint::to_engine_footprint));
        if let (Some(lib), Some(target)) = (lib, target) {
            self.put_library_record(&reference, name, &lib, &target);
        }
        self.apply_board_defaults_to_items(&reference);
        Ok(())
    }

    /// The rest of `FOOTPRINT::ApplyDefaultSettings` (KiCad 25ec2335), on the footprint's own items the board keeps (`FootprintExtra::items`, put there by
    /// `put_library_record`): its text boxes with "Apply board defaults to footprint text" (`PCB_TEXTBOX_T`), its dimensions with "... footprint dimensions"
    /// (`PCB_DIMENSION_BASE::StyleFromSettings`: the text and line of the layer's class and the board's dimension settings) and its barcodes with "... footprint
    /// barcodes" (`PCB_BARCODE::StyleFromSettings`: the layer's text height). UI-LEFT-2 BB8. A footprint put down is on the front, so each item's layer is the
    /// board's.
    fn apply_board_defaults_to_items(&mut self, reference: &str) {
        let f = self.model.board.formatting.clone();
        if !(f.apply_to_fp_text || f.apply_to_fp_dimensions || f.apply_to_fp_barcodes) {
            return;
        }
        let defaults = self.model.board.text_graphics;
        let dr = self.drawings_mut();
        let dim_style = dr.dimension_settings;
        let Some(extra) = dr.footprint_extras.iter_mut().find(|x| x.id == reference) else { return };
        let items = &mut extra.items;
        if f.apply_to_fp_text {
            for t in &mut items.text_boxes {
                let layer = t.layer.clone();
                crate::pcb_global_edit::style_text_box(t, &defaults, &layer);
            }
        }
        if f.apply_to_fp_dimensions {
            for d in &mut items.dimensions {
                let layer = d.layer.clone();
                crate::pcb_global_edit::style_dimension(d, &defaults, &dim_style, &layer, true);
            }
        }
        if f.apply_to_fp_barcodes {
            for b in &mut items.barcodes {
                let layer = b.layer.clone();
                crate::pcb_global_edit::style_barcode(b, &defaults, &layer);
            }
        }
    }

    /// `FOOTPRINT::ApplyDefaultSettings`, which KiCad calls for a footprint it puts on the board: with Text & Graphics > Formatting's boxes ticked, the footprint's fields, its text
    /// and its non-copper shapes take what Board Setup gives their layers' classes (`StyleFromSettings`: the text's size, thickness, slant and upright, mirrored on a back layer; the
    /// shape's line width). The fields are the footprint's Reference and Value, laid out as an unedited footprint lays them out but with the board's text; the text and the shapes are
    /// the ones of the footprint's own copy (`BoardPart::definition`), a footprint the model already knows keeps the art of its library. Its text boxes, dimensions and barcodes are
    /// styled once the board holds them ([`Self::apply_board_defaults_to_items`]).
    fn apply_board_defaults(&mut self, reference: &str, footprint: &str) {
        use eda_model::fp_edit::{default_reference_layout, default_value_layout, FieldLayout, FootprintEdit};
        let f = self.model.board.formatting.clone();
        if !f.applies_any() {
            return;
        }
        let defaults = self.model.board.text_graphics;
        let style = |l: &mut FieldLayout| {
            let (_, h) = defaults.text_size_nm(&l.layer);
            l.size = (h, h);
            l.thickness = defaults.text_thickness_nm(&l.layer);
            let (italic, upright) = defaults.text_italic_upright(&l.layer);
            l.italic = italic;
            l.keep_upright = upright;
            l.mirror = l.layer.starts_with("B.");
        };
        if f.apply_to_fp_fields {
            let probe = Part { reference: "?".into(), mpn: None, lcsc: None, value: None, package: None, footprint: Some(footprint.to_string()), symbol: None, datasheet: None, pins: vec![], body_nm: None, edge: None };
            let engine = self.model.footprint_of(&probe).or_else(|| self.design.drawings.as_ref()?.board_parts.iter().find(|b| b.reference == reference)?.definition.as_ref().map(|d| d.to_engine_footprint()));
            let inst = self.placement().footprints.iter().find(|i| i.id == reference).cloned();
            if let (Some(engine), Some(inst)) = (engine, inst) {
                let (mut r, mut v) = (default_reference_layout(&inst, &engine), default_value_layout(&inst));
                style(&mut r);
                style(&mut v);
                let dr = self.drawings_mut();
                if !dr.footprint_edits.iter().any(|e| e.id == reference) {
                    dr.footprint_edits.push(FootprintEdit::new(reference));
                    dr.footprint_edits.sort_by(|a, b| a.id.cmp(&b.id));
                }
                if let Some(e) = dr.footprint_edits.iter_mut().find(|e| e.id == reference) {
                    e.reference = Some(r);
                    e.value = Some(v);
                }
            }
        }
        if f.apply_to_fp_text || f.apply_to_fp_shapes {
            let dr = self.drawings_mut();
            if let Some(def) = dr.board_parts.iter_mut().find(|b| b.reference == reference).and_then(|b| b.definition.as_mut()) {
                if f.apply_to_fp_text {
                    for t in &mut def.texts {
                        t.size_nm = defaults.text_size_nm(&t.layer).1;
                        t.stroke_width = defaults.text_thickness_nm(&t.layer);
                        t.mirror = t.layer.starts_with("B.");
                    }
                }
                if f.apply_to_fp_shapes {
                    for s in &mut def.graphics {
                        if !s.layer().ends_with(".Cu") {
                            s.set_stroke_width(defaults.line_thickness_nm(s.layer()));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use eda_model::units::mm;
    use eda_model::units::Nm;
    use super::*;
    use crate::Cmd;
    use eda_model::ir::Design;
    use eda_model::ConstraintModel;

    /// A design built from JSON, so these tests do not break when another section is added to `Design`.
    fn board(model: &ConstraintModel) -> Board<'_> {
        let design: Design = serde_json::from_str(
            r#"{"schema":1,"provenance":{"engine_version":"0","intent_hash":"x","seed":0,"stage_hashes":[]},
                "placement":{"outline":[{"x":0,"y":0},{"x":100000,"y":0},{"x":100000,"y":100000},{"x":0,"y":100000}],"footprints":[],"modules":[]}}"#,
        )
        .unwrap();
        Board::new(design, model, mm(0.1), mm(0.3))
    }

    /// `MountingHole_3.2mm_M3.kicad_mod` of KiCad's library, as the file has it.
    const MOUNTING_HOLE: &str = r#"(footprint "MountingHole_3.2mm_M3" (version 20260206) (generator "kicad-footprint-generator") (layer "F.Cu")
        (descr "Mounting Hole 3.2mm, M3, no annular") (tags "mountinghole M3")
        (property "Reference" "REF**" (at 0 -4.15 0) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
        (property "Value" "MountingHole_3.2mm_M3" (at 0 4.15 0) (layer "F.Fab") (effects (font (size 1 1) (thickness 0.15))))
        (attr exclude_from_pos_files exclude_from_bom)
        (fp_circle (center 0 0) (end 3.45 0) (stroke (width 0.05) (type solid)) (fill no) (layer "F.CrtYd"))
        (pad "" np_thru_hole circle (at 0 0) (size 3.2 3.2) (drill 3.2) (layers "*.Cu" "*.Mask")))"#;

    fn hole() -> LibraryFootprint {
        let mut fp = eda_kicad::parse_library_footprint(MOUNTING_HOLE).unwrap().footprint;
        fp.name = "MountingHole:MountingHole_3.2mm_M3".into();
        fp
    }

    #[test]
    fn prefixes_follow_kicads_libraries() {
        for (name, prefix) in [
            ("MountingHole:MountingHole_3.2mm_M3", "H"),
            ("TestPoint:TestPoint_Pad_D1.0mm", "TP"),
            ("Fiducial:Fiducial_1mm_Mask2mm", "FID"),
            ("Resistor_SMD:R_0805_2012Metric", "R"),
            ("Capacitor_SMD:C_0603_1608Metric", "C"),
            ("LED_SMD:LED_0603_1608Metric", "D"),
            ("Connector_PinHeader_2.54mm:PinHeader_1x04_P2.54mm_Vertical", "J"),
            ("Package_SO:SOIC-8_3.9x4.9mm_P1.27mm", "U"),
            ("Something:Else", "REF"),
            ("Bare", "REF"),
        ] {
            assert_eq!(reference_prefix_for(name), prefix, "{name}");
        }
    }

    #[test]
    fn embedding_a_symbol_keeps_it_published_and_never_replaces_one_the_design_has() {
        let model = ConstraintModel::default();
        let mut b = board(&model);
        let mut sym = LibrarySymbol::new_empty("Amplifier_Operational:LM358");
        sym.unit_count = 3;
        sym.description = "Dual op-amp".into();
        b.apply(&Cmd::EmbedLibSymbol { symbol: sym.clone() }).unwrap();
        let lib = b.design().symbol_library.as_ref().unwrap();
        let kept = lib.by_lib_id("Amplifier_Operational:LM358").unwrap();
        assert!(kept.published, "it resolves into the model like any published entry");
        assert_eq!((kept.unit_count, kept.description.as_str()), (3, "Dual op-amp"));
        // the second time is a no-op, even for a different definition
        let mut other = sym.clone();
        other.description = "changed".into();
        b.apply(&Cmd::EmbedLibSymbol { symbol: other }).unwrap();
        assert_eq!(b.design().symbol_library.as_ref().unwrap().symbols.len(), 1);
        assert_eq!(b.design().symbol_library.as_ref().unwrap().by_lib_id("Amplifier_Operational:LM358").unwrap().description, "Dual op-amp");
        // a name without a library is refused
        assert_eq!(b.apply(&Cmd::EmbedLibSymbol { symbol: LibrarySymbol::new_empty("LM358") }).unwrap_err()[0].check, "ops_bad_symbol");
    }

    #[test]
    fn a_definition_the_intent_gives_the_model_is_not_replaced_by_a_librarys() {
        let mut model = ConstraintModel::default();
        model.symbols.push(eda_model::LibSymbol { connectivity: Default::default(), lib_id: "Device:R".into(), graphics: vec![], pins: vec![], power: false, in_bom: true, on_board: true, datasheet: String::new(), description: String::new(), reference_prefix: "R".into(), unit_count: 1, pin_names_hidden: false, pin_numbers_hidden: false, pin_name_offset_mm: 0.0, alternate: None });
        let mut b = board(&model);
        b.apply(&Cmd::EmbedLibSymbol { symbol: LibrarySymbol::new_empty("Device:R") }).unwrap();
        assert!(b.design().symbol_library.is_none(), "the model already resolves Device:R");
    }

    #[test]
    fn a_placed_footprint_is_a_part_of_its_own_with_the_next_free_reference() {
        let model = ConstraintModel::default();
        let mut b = board(&model);
        let place = |b: &mut Board, x: Nm| b.apply(&Cmd::PlaceFootprint { footprint: "MountingHole:MountingHole_3.2mm_M3".into(), at: Point { x, y: mm(5.0) }, reference: String::new(), value: String::new(), definition: Some(hole()) });
        place(&mut b, mm(10.0)).unwrap();
        place(&mut b, mm(20.0)).unwrap();
        let dr = b.design().drawings.as_ref().unwrap();
        assert_eq!(dr.board_parts.iter().map(|p| p.reference.as_str()).collect::<Vec<_>>(), ["H1", "H2"]);
        assert_eq!(dr.board_parts[0].value.as_deref(), Some("MountingHole_3.2mm_M3"), "KiCad's value is the footprint's name");
        assert_eq!(dr.board_parts[0].footprint, "MountingHole:MountingHole_3.2mm_M3");
        assert!(dr.board_parts[0].definition.is_some(), "the pads travel with the part");
        let poses: Vec<(&str, Nm)> = b.design().placement.as_ref().unwrap().footprints.iter().map(|f| (f.id.as_str(), f.at.x)).collect();
        assert_eq!(poses, [("H1", mm(10.0)), ("H2", mm(20.0))]);
        assert!(b.design().placement.as_ref().unwrap().footprints.iter().all(|f| f.rot == 0 && f.side == Side::Top));
        // a footprint with no zone leaves a board with no routing section without one (the routing checks run on a board that has one: under Strict a footprint
        // placed on an unrouted board was refused for every net it left unrouted)
        assert!(b.design().routing.is_none(), "no routing section was made");
        b.apply(&Cmd::MoveItems { ids: vec!["H1".into()], dx: mm(1.0), dy: Nm::ZERO }).unwrap();
        assert!(b.design().routing.is_none());
    }

    /// Text & Graphics > Formatting's "apply board defaults to footprint .." boxes: a footprint put on the board takes the Text & Graphics defaults of its fields', its text's and its
    /// shapes' layers; with the boxes clear (KiCad's start) it keeps what its library says.
    #[test]
    fn a_footprint_put_on_the_board_takes_the_boards_text_and_graphics_defaults_when_formatting_says_so() {
        fn place(model: &ConstraintModel) -> Board<'_> {
            let mut b = board(model);
            let mut def = hole();
            def.graphics.push(eda_model::ir::Shape::Segment { id: String::new(), layer: "F.SilkS".into(), stroke_width: mm(0.12), filled: false, start: Point { x: Nm::ZERO, y: Nm::ZERO }, end: Point { x: mm(1.0), y: Nm::ZERO } });
            def.graphics.push(eda_model::ir::Shape::Segment { id: String::new(), layer: "F.Fab".into(), stroke_width: mm(0.1), filled: false, start: Point { x: Nm::ZERO, y: mm(0.5) }, end: Point { x: mm(1.0), y: mm(0.5) } });
            def.texts.push(eda_model::ir::Text { id: String::new(), content: "note".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, angle: 0, layer: "F.Fab".into(), size_nm: mm(1.0), stroke_width: mm(0.15), justify: Default::default(), mirror: false });
            b.apply(&Cmd::PlaceFootprint { footprint: "MountingHole:MountingHole_3.2mm_M3".into(), at: Point { x: mm(10.0), y: mm(10.0) }, reference: String::new(), value: String::new(), definition: Some(def) }).unwrap();
            b
        }
        let mut model = ConstraintModel::default();
        model.board.text_graphics.silk.text_width_nm = mm(1.2);
        model.board.text_graphics.silk.text_height_nm = mm(1.2);
        model.board.text_graphics.silk.text_thickness_nm = mm(0.2);
        model.board.text_graphics.silk.line_width_nm = mm(0.18);
        model.board.text_graphics.fab.text_height_nm = mm(0.8);
        model.board.text_graphics.fab.text_width_nm = mm(0.8);
        model.board.text_graphics.fab.line_width_nm = mm(0.09);

        // Nothing ticked: the footprint as its library has it, with no edit of its fields (its edit holds the library's attributes, `(attr exclude_from_pos_files
        // exclude_from_bom)`, which its pads do not give: UI-LEFT PP5).
        let b = place(&model);
        let dr = b.design().drawings.as_ref().unwrap();
        let fields_edited = |dr: &eda_model::ir::DrawingsSection| dr.footprint_edits.iter().any(|e| e.reference.is_some() || e.value.is_some() || !e.fields.is_empty());
        assert!(!fields_edited(dr));
        let def = dr.board_parts[0].definition.as_ref().unwrap();
        // the library's attributes are the footprint's (the engine footprint carries them, `Footprint::library`), whether its edit repeats them or not
        let attrs = b.design().effective_attrs("H1", &def.to_engine_footprint());
        assert!(attrs.exclude_from_pos_files && attrs.exclude_from_bom);
        let width_on = |def: &LibraryFootprint, layer: &str| def.graphics.iter().find(|g| g.layer() == layer).map(|g| g.stroke_width());
        assert_eq!((width_on(def, "F.SilkS"), width_on(def, "F.Fab"), def.texts[0].size_nm), (Some(mm(0.12)), Some(mm(0.1)), mm(1.0)));

        // Fields ticked: Reference on the silkscreen and Value on the fabrication layer take their classes' text; the art is left alone.
        model.board.formatting.apply_to_fp_fields = true;
        let b = place(&model);
        let dr = b.design().drawings.as_ref().unwrap();
        let edit = dr.footprint_edits.iter().find(|e| e.id == "H1").expect("an edit of H1's fields");
        let (r, v) = (edit.reference.as_ref().unwrap(), edit.value.as_ref().unwrap());
        assert_eq!((r.layer.as_str(), r.size, r.thickness), ("F.SilkS", (mm(1.2), mm(1.2)), mm(0.2)));
        assert_eq!((v.layer.as_str(), v.size, v.thickness), ("F.Fab", (mm(0.8), mm(0.8)), mm(0.15)), "the Fab class keeps the 0.15 mm thickness it was not given");
        assert_eq!(width_on(dr.board_parts[0].definition.as_ref().unwrap(), "F.SilkS"), Some(mm(0.12)));

        // Text and shapes ticked: the footprint's own copy is restyled, each by its layer's class.
        model.board.formatting = eda_model::setup_pages::FormattingSettings { apply_to_fp_text: true, apply_to_fp_shapes: true, ..Default::default() };
        let b = place(&model);
        let dr = b.design().drawings.as_ref().unwrap();
        assert!(!fields_edited(dr), "the fields were not ticked");
        let def = dr.board_parts[0].definition.as_ref().unwrap();
        assert_eq!((width_on(def, "F.SilkS"), width_on(def, "F.Fab"), width_on(def, "F.CrtYd")), (Some(mm(0.18)), Some(mm(0.09)), Some(mm(0.05))), "each shape by its layer's class; the courtyard's 0.05 mm is the Courtyard class's default");
        assert_eq!((def.texts[0].size_nm, def.texts[0].stroke_width), (mm(0.8), mm(0.15)));
    }

    /// KiCad 25ec2335 `FOOTPRINT::ApplyDefaultSettings`' dimension and barcode boxes (UI-LEFT-2 BB8): a footprint put down with them ticked has its own dimension
    /// styled from the board (`PCB_DIMENSION_BASE::StyleFromSettings`: its layer's text and line, the board's dimension settings) and its barcode's text at its
    /// layer's height (`PCB_BARCODE::StyleFromSettings`); unticked, both stay as the library has them.
    #[test]
    fn a_footprints_dimensions_and_barcodes_take_the_boards_defaults_when_formatting_says_so() {
        fn place(model: &ConstraintModel) -> (eda_model::ir::Dimension, eda_model::barcode::Barcode) {
            let mut b = board(model);
            let mut def = hole();
            def.items.dimensions.push(crate::pcb_transform_tests::dimension("d1", eda_model::ir::DimensionKind::Aligned { height: mm(1.0) }, Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: mm(2.0), y: Nm::ZERO }));
            def.items.barcodes.push(eda_model::barcode::Barcode { id: "b1".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, angle: 0, layer: "F.SilkS".into(), width_nm: mm(2.0), height_nm: mm(2.0), text: "X".into(), text_height_nm: mm(0.5), kind: Default::default(), ecc: Default::default(), show_text: true, knockout: false, margin_x_nm: Nm::ZERO, margin_y_nm: Nm::ZERO });
            b.apply(&Cmd::PlaceFootprint { footprint: "MountingHole:MountingHole_3.2mm_M3".into(), at: Point { x: mm(10.0), y: mm(10.0) }, reference: String::new(), value: String::new(), definition: Some(def) }).unwrap();
            let extra = b.design().drawings.as_ref().unwrap().footprint_extras.iter().find(|e| e.id == "H1").expect("H1's record").clone();
            (extra.items.dimensions[0].clone(), extra.items.barcodes[0].clone())
        }
        let mut model = ConstraintModel::default();
        model.board.text_graphics.others.text_height_nm = mm(1.7);
        model.board.text_graphics.others.text_width_nm = mm(1.7);
        model.board.text_graphics.others.line_width_nm = mm(0.11);
        model.board.text_graphics.silk.text_height_nm = mm(1.3);
        model.board.text_graphics.silk.text_width_nm = mm(1.3);
        let (d, bc) = place(&model);
        assert_eq!((d.text_size_nm, d.stroke_width, d.precision, bc.text_height_nm), (mm(1.0), mm(0.15), 2, mm(0.5)), "nothing ticked: the library's");
        model.board.formatting = eda_model::setup_pages::FormattingSettings { apply_to_fp_dimensions: true, apply_to_fp_barcodes: true, ..Default::default() };
        let (d, bc) = place(&model);
        let settings = eda_model::ir::DimensionSettings::default();
        assert_eq!((d.text_size_nm, d.stroke_width, d.precision, d.units), (mm(1.7), mm(0.11), settings.precision, settings.units), "the Dwgs.User class and the board's dimension settings");
        assert_eq!(bc.text_height_nm, mm(1.3), "the silkscreen class's text height");
    }

    #[test]
    fn a_footprint_nobody_knows_is_refused_and_a_taken_reference_too() {
        let model = ConstraintModel::default();
        let mut b = board(&model);
        let e = b.apply(&Cmd::PlaceFootprint { footprint: "Nowhere:Nothing".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, reference: String::new(), value: String::new(), definition: None }).unwrap_err();
        assert_eq!(e[0].check, "ops_unknown_footprint");
        let e = b.apply(&Cmd::PlaceFootprint { footprint: "".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, reference: String::new(), value: String::new(), definition: None }).unwrap_err();
        assert_eq!(e[0].check, "ops_bad_footprint");
        b.apply(&Cmd::PlaceFootprint { footprint: "MountingHole:MH".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, reference: "MH1".into(), value: "M3".into(), definition: Some(hole()) }).unwrap();
        let e = b.apply(&Cmd::PlaceFootprint { footprint: "MountingHole:MH".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, reference: "MH1".into(), value: String::new(), definition: Some(hole()) }).unwrap_err();
        assert_eq!(e[0].check, "ops_duplicate_reference");
        assert_eq!(b.design().drawings.as_ref().unwrap().board_parts.len(), 1, "a refused command changes nothing");
        assert_eq!(b.design().drawings.as_ref().unwrap().board_parts[0].value.as_deref(), Some("M3"));
    }
}
