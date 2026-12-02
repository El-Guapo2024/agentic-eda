//! File > Import > Specctra Session... (`pcbnew.EditorControl.importSpecctraSession`): [`Cmd::Specctra`](crate::Cmd::Specctra), the routing an outside autorouter wrote
//! back in a session file put on the board in place of the routing it had.
//!
//! `PCB_EDIT_FRAME::ImportSpecctraSession` (`pcbnew/specctra_import_export/specctra_import.cpp`) clears the undo list first ("todo: use undo/redo feature"), reads the file
//! (`LoadSESSION`) and runs `SPECCTRA_DB::FromSESSION` on the board, which deletes every track, arc and via that is not locked, moves the footprints the session's
//! placement names, adds the session's wires and vias, and deletes the DRC markers. Here it is one command, so one undo step that brings the old routing back. The session
//! travels in the command as text: a browser gives the page a file's contents and not its path.
//!
//! What the session holds is read by KiCad itself where it can be (`kicad-cli api-server`'s `ImportSpecctraSession`, the importer the CLI and the studio set:
//! [`set_session_importer`]), else by our own port, `eda_kicad::specctra::session::from_session` (INACTIVE but as that fallback), against the board as KiCad reads
//! it; this module only applies it to the design:
//! * the tracks and vias that are not in [`DrawingsSection::locked_ids`](eda_model::ir::DrawingsSection) go, netless ones too (`RemoveAll( { PCB_TRACE_T } )`), and a
//!   locked one stays (it was exported `(type fix)`, so the session does not bring it back);
//! * a footprint the placement names takes the session's position, side and orientation (`FOOTPRINT::SetPosition`, `Flip`, `SetOrientation`);
//! * every segment, arc and via of the session is added, `(type fix)` ones locked, and a via that is not a through via keeps its type (`DrawingsSection::via_extras`).
//!
//! The DRC markers `DeleteMARKERs` deletes are kicad-cli's report here, which is never stored: the next DRC run reports the new routing. Differs: the board's DRC
//! exclusions (`DrawingsSection::drc_exclusions`) are kept, where KiCad's `DeleteMARKERs()` deletes the excluded markers too, so its next save forgets them.
//!
//! Every track and via of the session is a new item, as KiCad makes them (`new PCB_TRACK`, `new PCB_VIA` with default padstack settings): a segment that comes back
//! unchanged gets its old content id, but not the old item's group, tuning pattern or via settings.

use super::Board;
use eda_kicad::specctra::session::SessionImport;
use eda_model::ir::{Design, DrawingsSection, RoutingSection};
use eda_model::ConstraintModel;
use std::sync::OnceLock;

/// An importer of a session that `Cmd::Specctra` asks before our own port: `(session text, file name, design, model)` to what the import puts on the board,
/// `None` when it cannot (then our port of `FromSESSION` reads the session, `eda_kicad::specctra::session::from_session`), `Some(Err(words))` when KiCad refused
/// the file. The CLI and the studio set KiCad's own (`kicad-cli api-server`'s `ImportSpecctraSession`, `eda_kicad_engine::api::specctra`); this crate cannot
/// reach kicad-cli itself.
pub type SessionImporter = fn(&str, &str, &Design, &ConstraintModel) -> Option<Result<SessionImport, String>>;

static IMPORTER: OnceLock<SessionImporter> = OnceLock::new();

/// Set the importer [`SessionImporter`] names, once per process (a second call is ignored).
pub fn set_session_importer(importer: SessionImporter) {
    let _ = IMPORTER.set(importer);
}

/// The session read against the board: by the importer set, else (none set, or it cannot) by our own port.
fn read_session(session: &str, source: &str, design: &Design, model: &ConstraintModel) -> Result<SessionImport, String> {
    if let Some(r) = IMPORTER.get().and_then(|f| f(session, source, design, model)) {
        return r;
    }
    // INACTIVE (2026-10-28) but as this fallback: a kicad-cli without api-server, or one whose server has no ImportSpecctraSession.
    eda_kicad::specctra::session::from_session(session, source, design, model)
}

thread_local! {
    /// The warning of the last session our own port read on this thread (`FromSESSION`'s "%d session item(s) were skipped ..."), for the caller to take with the reply,
    /// as the importer set keeps KiCad's own. Per thread: the command and its reply are made on the request's thread.
    static PORT_WARNING: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Take the warning of the last session import this thread applied with our own port (`None` when it skipped nothing, or KiCad's importer read it).
pub fn take_session_warning() -> Option<String> {
    PORT_WARNING.with(|w| w.borrow_mut().take())
}
use eda_model::via_extra::{ViaExtra, ViaKind};
use eda_model::CheckResult;

impl<'a> Board<'a> {
    /// `Cmd::Specctra`: see the module doc. `name` is the file the session came from, for the messages.
    pub(crate) fn import_specctra_session(&mut self, session: &str, name: &str) -> Result<(), Vec<CheckResult>> {
        let source = if name.is_empty() { "session" } else { name };
        let import = read_session(session, source, &self.design, self.model).map_err(|e| vec![CheckResult::fail("ops_specctra_session", source, e)])?;
        let mut skipped = import.skipped;

        let locked: std::collections::BTreeSet<String> = self.design.drawings.as_ref().map(|d| d.locked_ids.iter().cloned().collect()).unwrap_or_default();

        // The footprints of the session's placement (one turned over keeps its pads' uuids, `FOOTPRINT::Flip`: `crate::pad_uuids`).
        let turned: Vec<&str> = import.placements.iter().filter(|p| self.design.placement.as_ref().and_then(|pl| pl.footprints.iter().find(|f| f.id == p.reference)).is_some_and(|f| f.side != p.side)).map(|p| p.reference.as_str()).collect();
        let pad_uuids = self.pad_uuids_now(turned);
        for place in &import.placements {
            let Some(fp) = self.design.placement.as_mut().and_then(|p| p.footprints.iter_mut().find(|f| f.id == place.reference)) else {
                // `FindFootprintByReference` found it on the board the session was read against; a part the design has not placed has no footprint to move: skipped and
                // counted, as KiCad 25ec2335 skips a reference it cannot find (`++m_skippedCount; continue;`)
                skipped += 1;
                continue;
            };
            fp.at = place.at;
            fp.rot = place.rot;
            let flipped = fp.side != place.side;
            fp.side = place.side;
            if flipped {
                self.turn_footprint_children_over(&place.reference);
            }
        }

        self.keep_pad_uuids(pad_uuids);

        // Delete the old tracks and vias but keep the locked ones.
        let rt: &mut RoutingSection = self.routing_mut();
        // Every track and via of the session is a new object (`FromSESSION`: `new PCB_TRACK`, `new PCB_VIA` with default settings, after `group->RemoveItem( track )`
        // of the old ones): an id the content gives back for an unchanged segment is not the old item, so what was said of the old one goes with it.
        let gone: std::collections::BTreeSet<String> = rt.tracks.iter().map(|t| t.id.clone()).chain(rt.vias.iter().map(|v| v.id.clone())).filter(|id| !locked.contains(id)).collect();
        rt.tracks.retain(|t| locked.contains(&t.id));
        rt.vias.retain(|v| locked.contains(&v.id));
        let kept_tracks = rt.tracks.len();
        let kept_vias = rt.vias.len();
        rt.tracks.extend(import.tracks.iter().map(|(t, _)| t.clone()));
        rt.vias.extend(import.vias.iter().map(|v| v.via.clone()));
        rt.assign_missing_ids();
        let new_track_ids: Vec<(String, bool)> = rt.tracks[kept_tracks..].iter().zip(&import.tracks).map(|(t, (_, l))| (t.id.clone(), *l)).collect();
        let new_via_ids: Vec<(String, ViaKind, bool)> = rt.vias[kept_vias..].iter().zip(&import.vias).map(|(v, s)| (v.id.clone(), s.kind, s.locked)).collect();
        let via_ids: std::collections::BTreeSet<String> = rt.vias.iter().map(|v| v.id.clone()).collect();
        let track_ids: std::collections::BTreeSet<String> = rt.tracks.iter().map(|t| t.id.clone()).collect();
        self.sort_routing();

        let dr: &mut DrawingsSection = self.drawings_mut();
        // What was said of a via that is gone goes with it, and so do the old items' places in groups and tuning patterns.
        dr.via_extras.retain(|e| via_ids.contains(&e.id) && !gone.contains(&e.id));
        for g in dr.groups.iter_mut() {
            g.member_ids.retain(|m| !gone.contains(m));
        }
        loop {
            let empty: Vec<String> = dr.groups.iter().filter(|g| g.member_ids.is_empty()).map(|g| g.id.clone()).collect();
            if empty.is_empty() {
                break;
            }
            dr.groups.retain(|g| !g.member_ids.is_empty());
            for g in dr.groups.iter_mut() {
                g.member_ids.retain(|m| !empty.contains(m));
            }
        }
        for p in dr.tuning_patterns.iter_mut() {
            p.member_ids.retain(|m| !gone.contains(m));
        }
        dr.tuning_patterns.retain(|p| !p.member_ids.is_empty());
        for (id, kind, _) in &new_via_ids {
            if *kind != ViaKind::Through {
                dr.via_extras.retain(|e| &e.id != id);
                dr.via_extras.push(ViaExtra { id: id.clone(), kind: *kind, tokens: vec![] });
            }
        }
        // A lock of a track or via that is gone goes too (`locked_ids` is cross-kind: a footprint's or a zone's stays).
        let is_routing_id = |id: &str| id.starts_with("trk_") || id.starts_with("via_");
        dr.locked_ids.retain(|id| !is_routing_id(id) || track_ids.contains(id) || via_ids.contains(id));
        for (id, _) in new_track_ids.iter().filter(|(_, l)| *l) {
            dr.locked_ids.push(id.clone());
        }
        for (id, _, _) in new_via_ids.iter().filter(|(_, _, l)| *l) {
            dr.locked_ids.push(id.clone());
        }
        dr.locked_ids.sort();
        dr.locked_ids.dedup();
        // `ReportWarning( .. "%d session item(s) were skipped due to unresolved reference, layer, or padstack." )` once, at the end
        PORT_WARNING.with(|w| *w.borrow_mut() = eda_kicad::specctra::session::skipped_warning(skipped));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use eda_model::units::mm;
    use crate::{Board, Cmd};
    use eda_model::ir::{Design, DrawingsSection, Point, Side};
    use eda_model::via_extra::{ViaExtra, ViaKind};
    use eda_model::{ConstraintModel, Net, Part, Pin, PinKind};
    use serde_json::json;

    fn model() -> ConstraintModel {
        let pin = |n: &str| Pin { number: n.into(), name: None, kind: PinKind::Passive };
        let r1 = Part { reference: "R1".into(), mpn: None, lcsc: None, value: Some("10k".into()), package: Some("0603".into()), footprint: Some("0603".into()), pins: vec![pin("1"), pin("2")], body_nm: None, symbol: None, datasheet: None, edge: None };
        ConstraintModel { parts: vec![r1], nets: vec![Net { name: "VCC".into(), pins: vec!["R1.1".into()] }, Net { name: "GND".into(), pins: vec!["R1.2".into()] }], ..Default::default() }
    }

    /// R1 on a 40 mm board, a track that is locked, one that is not, and a blind via (as the board's file said) that is not locked.
    fn design() -> Design {
        let mut d: Design = serde_json::from_value(json!({
            "schema": 1,
            "provenance": { "engine_version": "0", "intent_hash": "x", "seed": 0 },
            "placement": { "outline": [{ "x": 0, "y": 0 }, { "x": 40000, "y": 0 }, { "x": 40000, "y": 40000 }, { "x": 0, "y": 40000 }], "footprints": [{ "id": "R1", "at": { "x": 20000, "y": 20000 }, "rot": 0, "side": "top" }] },
            "routing": {
                "tracks": [
                    { "net": "VCC", "layer": "F.Cu", "width": 250, "pts": [{ "x": 19200, "y": 20000 }, { "x": 12000, "y": 20000 }] },
                    { "net": "GND", "layer": "F.Cu", "width": 250, "pts": [{ "x": 20800, "y": 20000 }, { "x": 30000, "y": 20000 }] }
                ],
                "vias": [{ "net": "VCC", "at": { "x": 12000, "y": 20000 }, "drill": 300, "diameter": 600, "from_layer": "F.Cu", "to_layer": "B.Cu" }]
            }
        }))
        .unwrap();
        d.assign_missing_ids();
        let rt = d.routing.as_ref().unwrap();
        let locked = rt.tracks.iter().find(|t| t.net == "GND").unwrap().id.clone();
        let via = rt.vias[0].id.clone();
        d.drawings = Some(DrawingsSection { locked_ids: vec![locked], via_extras: vec![ViaExtra { id: via, kind: ViaKind::Blind, tokens: vec![] }], ..Default::default() });
        d
    }

    const SESSION: &str = "(session r.ses (base_design r.dsn)
  (placement (resolution um 10) (component R0603 (place R1 250000 -200000 back 90)))
  (routes (resolution um 10)
    (library_out (padstack \"Via[0-1]_800:400_um\" (shape (circle F.Cu 8000)) (shape (circle B.Cu 8000)) (attach off)))
    (network_out
      (net VCC (wire (path F.Cu 2500 242000 -200000 242000 -150000 200000 -150000)) (via \"Via[0-1]_800:400_um\" 200000 -150000))
      (net GND (wire (path B.Cu 2500 258000 -200000 300000 -200000) (type fix))))))
";

    /// `FromSESSION`: the unlocked tracks and vias go, the locked one stays, the session's come in (a `(type fix)` wire locked), what was said of a via that went goes with
    /// it, and the footprint the placement names is moved, turned over and turned.
    #[test]
    fn a_session_replaces_the_unlocked_routing_and_moves_the_footprints_it_places() {
        let m = model();
        let before = design();
        let locked_before = before.drawings.as_ref().unwrap().locked_ids.clone();
        let mut b = Board::new(before, &m, mm(0.1), mm(0.3));
        let cmd = Cmd::Specctra { session: SESSION.into(), name: "r.ses".into() };
        assert!(cmd.imports_session() && !cmd.spans_both_editors());
        b.apply(&cmd).unwrap();
        let d = b.design();
        let rt = d.routing.as_ref().unwrap();
        let dr = d.drawings.as_ref().unwrap();
        assert!(rt.tracks.iter().any(|t| t.id == locked_before[0]), "the locked track stays");
        assert!(!rt.tracks.iter().any(|t| t.pts.contains(&Point { x: mm(12.0), y: mm(20.0) })), "the unlocked one is gone");
        let vcc: Vec<_> = rt.tracks.iter().filter(|t| t.net == "VCC").map(|t| (t.pts.clone(), t.width)).collect();
        assert_eq!(vcc.len(), 2, "the session's path is two segments");
        assert!(vcc.iter().all(|(_, w)| *w == mm(0.25)));
        assert_eq!(rt.vias.len(), 1);
        assert_eq!((rt.vias[0].at, rt.vias[0].diameter, rt.vias[0].drill), (Point { x: mm(20.0), y: mm(15.0) }, mm(0.8), mm(0.4)));
        assert!(dr.via_extras.is_empty(), "the blind via went, and the new one is a through via");
        let gnd_new = rt.tracks.iter().find(|t| t.layer == "B.Cu").expect("the fixed GND wire");
        assert!(dr.locked_ids.contains(&gnd_new.id) && dr.locked_ids.contains(&locked_before[0]), "{:?}", dr.locked_ids);
        let fp = &d.placement.as_ref().unwrap().footprints[0];
        // KiCad's orientation is 90 + 180 on the back; a footprint made here is written with a half turn in its orientation (KiCad's frame of a flipped
        // footprint, `eda_kicad::pcb::write_footprint`), so the studio's own turn is 180 - 270
        assert_eq!((fp.at, fp.side, fp.rot), (Point { x: mm(25.0), y: mm(20.0) }, Side::Bottom, 270_000));
    }

    /// D2 (r2-editors-exports): the session's routing is new items (`FromSESSION`: `new PCB_TRACK`, `new PCB_VIA`), even where a segment comes back unchanged and so
    /// gets its old content id: it is in no group and has none of the old via's settings.
    #[test]
    fn the_sessions_routing_is_new_items_in_no_group_and_with_no_old_via_settings() {
        let m = model();
        let mut d = design();
        let rt = d.routing.as_ref().unwrap();
        let vcc = rt.tracks.iter().find(|t| t.net == "VCC").unwrap().id.clone();
        let via = rt.vias[0].id.clone();
        let dr = d.drawings.as_mut().unwrap();
        dr.groups = vec![eda_model::ir::Group { id: "grp_1".into(), name: String::new(), member_ids: vec![vcc.clone(), "R1".into()], design_block: String::new() }];
        dr.via_extras = vec![ViaExtra { id: via.clone(), kind: ViaKind::Through, tokens: vec!["(tenting (front yes) (back yes))".into()] }];
        let mut b = Board::new(d, &m, mm(0.1), mm(0.3));
        // The echo of the VCC track and the via: the same points, width, drill and size.
        let echo = "(session r.ses (base_design r.dsn)
  (routes (resolution um 10)
    (library_out (padstack \"Via[0-1]_600:300_um\" (shape (circle F.Cu 6000)) (shape (circle B.Cu 6000)) (attach off)))
    (network_out (net VCC (wire (path F.Cu 2500 192000 -200000 120000 -200000)) (via \"Via[0-1]_600:300_um\" 120000 -200000)))))
";
        b.apply(&Cmd::Specctra { session: echo.into(), name: "r.ses".into() }).unwrap();
        let d = b.design();
        assert!(d.routing.as_ref().unwrap().tracks.iter().any(|t| t.id == vcc), "the unchanged segment comes back with its content id");
        let dr = d.drawings.as_ref().unwrap();
        assert_eq!(dr.groups.iter().map(|g| g.member_ids.clone()).collect::<Vec<_>>(), [vec!["R1".to_string()]], "the new track is in no group");
        assert!(dr.via_extras.iter().all(|e| e.tokens.is_empty()), "the old via's tenting is not the new via's: {:?}", dr.via_extras);
    }

    /// A session KiCad would refuse leaves the board as it was, with KiCad's words; an item it cannot resolve -- a wire on a layer the board has not got, the place of a part
    /// the board has not got -- is skipped and counted, and the import says so once (KiCad 25ec2335 `FromSESSION`'s `skipOnError` and `m_skippedCount`).
    #[test]
    fn a_refused_session_changes_nothing_and_an_unresolved_item_is_skipped_and_counted() {
        let m = model();
        let mut b = Board::new(design(), &m, mm(0.1), mm(0.3));
        // outside `skipOnError`: no routes, no library
        let e = b.apply(&Cmd::Specctra { session: "(session r.ses (base_design r.dsn))".into(), name: "r.ses".into() }).unwrap_err();
        assert_eq!(e[0].hint.as_deref(), Some("Session file is missing the \"routes\" section"), "{e:?}");
        assert_eq!(b.design().routing.as_ref().unwrap().tracks.len(), 2);
        let _ = super::take_session_warning();
        // the GND wire on a layer the board has not got, and a place of U9, which it has not got either: both skipped, the rest imported
        let bad = SESSION.replace("(path B.Cu", "(path In3.Cu").replace("(place R1 250000 -200000 back 90)", "(place R1 250000 -200000 back 90) (place U9 1000 1000 front 0)");
        b.apply(&Cmd::Specctra { session: bad, name: "r.ses".into() }).unwrap();
        let rt = b.design().routing.as_ref().unwrap();
        assert_eq!(rt.tracks.iter().filter(|t| t.net == "VCC").count(), 2, "the VCC path came in");
        assert!(!rt.tracks.iter().any(|t| t.layer == "In3.Cu"));
        assert_eq!(super::take_session_warning().as_deref(), Some("2 session item(s) were skipped due to unresolved reference, layer, or padstack."));
        assert_eq!(super::take_session_warning(), None, "taken once");
        // The command is the wire's: `{"op": "specctra", "session": ..}`.
        let c: Cmd = serde_json::from_value(json!({ "op": "specctra", "session": "(session x)" })).unwrap();
        assert_eq!(c, Cmd::Specctra { session: "(session x)".into(), name: String::new() });
    }
    /// `FromSESSION` turns a footprint the session puts on the other side over with `FOOTPRINT::Flip`: its fields go to the other side and a field on a user layer typed
    /// front to its back pair.
    #[test]
    fn a_session_turning_a_footprint_over_turns_its_fields_onto_the_typed_user_layer_pair() {
        use eda_model::fp_edit::{FieldLayout, FootprintEdit, UserField};
        use eda_model::layers::LayerType;
        let mut m = model();
        let ls = &mut m.board.layer_setup;
        ls.types.insert("User.1".into(), LayerType::Front);
        ls.types.insert("User.2".into(), LayerType::Back);
        ls.names.insert("User.1".into(), "F.Notes".into());
        ls.names.insert("User.2".into(), "B.Notes".into());
        let mut d = design();
        let mut e = FootprintEdit::new("R1");
        e.fields = ["F.Fab", "User.1"].iter().enumerate().map(|(i, l)| UserField { name: format!("f{i}"), text: "x".into(), layout: FieldLayout::new(Point { x: mm(0.0), y: mm(0.0) }, l) }).collect();
        d.drawings.as_mut().unwrap().footprint_edits.push(e);
        let mut b = Board::new(d, &m, mm(0.1), mm(0.3));
        b.apply(&Cmd::Specctra { session: SESSION.into(), name: "r.ses".into() }).unwrap();
        let layers: Vec<String> = b.design().footprint_edit("R1").unwrap().fields.iter().map(|f| f.layout.layer.clone()).collect();
        assert_eq!(layers, ["B.Fab", "User.2"]);
    }
}
