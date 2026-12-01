//! A board footprint's pads on no copper layer (`PAD::IsAperturePad`: paste windows, mask openings), wherever the board holds them, in one form.
//!
//! The board holds them two ways: a library footprint put on the board from the schematic has its library's ([`eda_model::footprint::LibraryFootprintFacts::aperture_pads`],
//! in the footprint's own frame), and a footprint whose record holds its pads with no copper (a board file's, `FootprintExtra::aux_pads`, or the library's record an
//! exchange or Place Footprint gave it) has them as the file's text, in the frame of the side and turn they were read for (`FootprintExtra::courtyard_bottom`,
//! `aux_pads_rot`, `library_frame`). [`record_aperture_pads`] reads the record's into the footprint's frame, so that the writer can flip them with the footprint
//! (`FOOTPRINT::Flip` flips every pad) and the Footprint Editor's copy of the board footprint can show them; [`record_aux_pads`] writes them back into the record's
//! frame (Update Footprint on Board). [`board_aperture_pads`] is the ones the board writes for a footprint, from whichever of the two is in effect.

use eda_model::footprint::{AperturePad, Footprint};
use eda_model::ir::{Design, FootprintAuxPad, FootprintExtra, FootprintInstance, LibraryFootprint, LibraryPad, Nm, PadMaskInfo, Point, Side};

use crate::sexpr;

/// A pad on no copper of a board footprint: the pad in the footprint's own frame (as a top-side footprint at no turn has it, [`AperturePad`]), its net (empty for
/// none) and the uuid the board gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardAperturePad {
    pub pad: AperturePad,
    pub net: String,
    pub uuid: Option<String>,
}

/// The frame `e`'s pads with no copper are written in: the side they were read for, the footprint's turn in the file then, and whether the footprint's frame is half a
/// turn from the file's on that side (a back footprint read in the library's frame: `pcb::write_footprint`'s `turn`).
fn aux_frame(e: &FootprintExtra) -> (Side, u32, bool) {
    let side = if e.courtyard_bottom { Side::Bottom } else { Side::Top };
    (side, e.aux_pads_rot, side == Side::Bottom && e.library_frame)
}

/// The record's pads with no copper ([`FootprintExtra::aux_pads`]) in the footprint's own frame, with their nets and uuids. A text this reader cannot place (no
/// `(at ..)` or `(size ..)`) is not among them: it is [`record_unplaced_aux_pads`]'s.
pub fn record_aperture_pads(e: &FootprintExtra) -> Vec<BoardAperturePad> {
    let (side, rot, turn) = aux_frame(e);
    e.aux_pads.iter().filter_map(|aux| placed(aux, side, rot, turn)).collect()
}

/// The record's pads with no copper this reader cannot place ([`record_aperture_pads`] leaves them out): kept as the file had them -- written so on either side and
/// kept by Update Footprint on Board -- rather than lost.
pub fn record_unplaced_aux_pads(e: &FootprintExtra) -> Vec<FootprintAuxPad> {
    let (side, rot, turn) = aux_frame(e);
    e.aux_pads.iter().filter(|aux| placed(aux, side, rot, turn).is_none()).cloned().collect()
}

fn placed(aux: &FootprintAuxPad, side: Side, rot: u32, turn: bool) -> Option<BoardAperturePad> {
    let tree = sexpr::parse(&aux.text).ok()?;
    let pad = tree.as_list()?;
    let mut ap = crate::import::aperture_pad_on(pad, side, rot)?;
    if turn {
        crate::pcb::half_turn_aperture_pad(&mut ap.pad);
    }
    let uuid = sexpr::find(pad, "uuid").or_else(|| sexpr::find(pad, "tstamp")).and_then(|u| sexpr::txt(u, 1)).map(str::to_string);
    Some(BoardAperturePad { pad: ap, net: aux.net.clone(), uuid })
}

/// The order of the record's pads with no copper ([`FootprintExtra::aux_pads`]) by their places `aperture:<k>` (a group's member, Update Footprint on Board's
/// `FootprintExtra::child_uuids`): the ones this reader can place first, in record order -- as Ctrl+E's copy holds them ([`record_aperture_pads`]) and Update
/// Footprint on Board writes them back ([`record_aux_pads`]) -- then the ones it cannot ([`record_unplaced_aux_pads`]), in record order. The writer, the reader of a
/// file's groups and the editor's copy number them alike.
pub fn record_aperture_order(e: &FootprintExtra) -> Vec<usize> {
    let (side, rot, turn) = aux_frame(e);
    let placeable: Vec<bool> = e.aux_pads.iter().map(|aux| placed(aux, side, rot, turn).is_some()).collect();
    (0..e.aux_pads.len()).filter(|&i| placeable[i]).chain((0..e.aux_pads.len()).filter(|&i| !placeable[i])).collect()
}

/// The uuid a record's pad text `text` has (`(uuid ..)`, or the `(tstamp ..)` of an older file).
pub fn text_uuid(text: &str) -> Option<String> {
    let tree = sexpr::parse(text).ok()?;
    let l = tree.as_list()?;
    sexpr::find(l, "uuid").or_else(|| sexpr::find(l, "tstamp")).and_then(|u| sexpr::txt(u, 1)).map(str::to_string)
}

/// `text` (one form a record keeps as the file had it, or several) with each `(uuid ..)` and `(tstamp ..)` in it given the uuid `new` makes of the old one.
pub fn replace_text_uuids(text: &str, mut new: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((k, n)) = ["(uuid ", "(tstamp "].iter().filter_map(|t| rest.find(t).map(|k| (k, t.len()))).min() {
        let body = &rest[k + n..];
        let end = body.find(')').unwrap_or(body.len());
        let old = body[..end].trim().trim_matches('"');
        out.push_str(&rest[..k + n]);
        out.push_str(&format!("\"{}\"", new(old)));
        rest = &body[end..];
    }
    out.push_str(rest);
    out
}

/// `text` (a record's pad) with the uuid `uuid` (its own replaced, or one added).
pub fn with_text_uuid(text: &str, uuid: &str) -> String {
    if text.contains("(uuid ") || text.contains("(tstamp ") {
        return replace_text_uuids(text, |_| uuid.to_string());
    }
    let at = text.trim_end().len().saturating_sub(1);
    format!("{} (uuid \"{uuid}\"){}", &text[..at], &text[at..])
}

/// The record `e`'s group members that name a courtyard item by the uuid it is written with on the other side than it was read for (its place's,
/// [`crate::courtyard_items::courtyard_item_uuid`]: a Ctrl+E save of a flipped footprint, or of a back part an earlier Update left the library's items for the front,
/// stored those) named by the item's own text uuid instead, which goes with the item -- through [`renew_record_uuids`] to a copy's item, where the place uuid is the
/// original footprint's (`FOOTPRINT::Duplicate` clones the group with every member). `e.id` is the footprint the record is of.
pub fn courtyard_members_by_text_uuid(e: &mut FootprintExtra) {
    let by_place: Vec<(String, String)> = (0..e.courtyard_items.len())
        .filter_map(|k| Some((crate::courtyard_graphic_uuid(Some(e), &e.id, k), text_uuid(&e.courtyard_items[k])?)))
        .collect();
    // (a member that is an item's text uuid names that item, even when it is another's place uuid too: an exchange can make it so)
    let texts: Vec<String> = e.courtyard_items.iter().filter_map(|t| text_uuid(t)).collect();
    for m in e.groups.iter_mut().flat_map(|g| g.members.iter_mut()) {
        if let Some((_, t)) = m.strip_prefix("uuid:").filter(|u| !texts.iter().any(|t| t == u)).and_then(|u| by_place.iter().find(|(p, _)| p == u)) {
            *m = format!("uuid:{t}");
        }
    }
}

/// `e`'s children kept as the file's text given uuids of their own: its pads with no copper (each by its place, `footprint:<ref>:aperture:<i>`), its courtyard
/// items and its other forms (the Datasheet and Description fields, ..), each made from the footprint's reference and the uuid it had, and the groups' members that
/// named a courtyard item by its uuid (`uuid:<u>`) following it. A library footprint's record put on a part (Place Footprint, Update / Change Footprint) holds the
/// library file's uuids, which every part put on that footprint would share, and a copy of a footprint (Duplicate, Paste) the original's: KiCad's board footprint
/// gets new ones (`PCB_BASE_FRAME::loadFootprint`: `keepUUID` false; `FOOTPRINT::Duplicate` resets every child's, `ResetUuidDirect`).
pub fn renew_record_uuids(e: &mut FootprintExtra) {
    let id = e.id.clone();
    for (i, aux) in e.aux_pads.iter_mut().enumerate() {
        aux.text = with_text_uuid(&aux.text, &crate::uuid_from_seed(&format!("footprint:{id}:aperture:{i}")));
    }
    let mut renamed: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    let mut fresh = |old: &str| -> String {
        let u = crate::uuid_from_seed(&format!("footprint:{id}:renew:{old}"));
        renamed.insert(old.to_string(), u.clone());
        u
    };
    for t in e.courtyard_items.iter_mut().chain(e.tokens.iter_mut()) {
        *t = replace_text_uuids(t, &mut fresh);
    }
    for m in e.groups.iter_mut().flat_map(|g| g.members.iter_mut()) {
        if let Some(new) = m.strip_prefix("uuid:").and_then(|u| renamed.get(u)) {
            *m = format!("uuid:{new}");
        }
    }
}

/// `matchItemsBySimilarity<PAD>` (pcb_edit_frame.cpp) of the old footprint's pads on no copper `old` with the new one's `new`: every pair scored by `PAD::Similarity`
/// -- 1, times 0.9 for another place, another pad type and (`PADSTACK::Similarity`, as far as these pads differ) another shape, size or layer set -- plus 2 for the
/// same number; the best pairs first (ties by the old pad's place, then the new one's), each pad in one pair at most. KiCad's score is never 0 for two pads of one
/// footprint (`ExchangeFootprint` gives the new footprint the old one's uuid first), so every pad of the smaller set is matched. `(old, new)` indices.
pub fn match_aperture_pads(old: &[AperturePad], new: &[AperturePad]) -> Vec<(usize, usize)> {
    let score = |a: &AperturePad, b: &AperturePad| -> f64 {
        let mut s = 1.0;
        let (p, q) = (&a.pad, &b.pad);
        for differs in [p.at != q.at, p.kind != q.kind, p.shape != q.shape || p.rot != q.rot || p.roundrect_ratio != q.roundrect_ratio || p.ext != q.ext, p.size != q.size || p.drill != q.drill, a.layers != b.layers] {
            if differs {
                s *= 0.9;
            }
        }
        if p.number == q.number {
            s += 2.0;
        }
        s
    };
    let mut pairs: Vec<(f64, usize, usize)> = old.iter().enumerate().flat_map(|(i, a)| new.iter().enumerate().map(move |(j, b)| (score(a, b), i, j))).collect();
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let (mut old_used, mut new_used) = (vec![false; old.len()], vec![false; new.len()]);
    let mut out = Vec::new();
    for (_, i, j) in pairs {
        if !old_used[i] && !new_used[j] {
            old_used[i] = true;
            new_used[j] = true;
            out.push((i, j));
        }
    }
    out
}

/// What `ExchangeFootprint` keeps of the old footprint's pads on no copper (`old`, as the board wrote them: [`board_aperture_pads`]) on the new footprint `new` of the
/// part `reference` (whose name in the file is `written_name`), whose record is `record`: each new pad matched to an old one ([`match_aperture_pads`]) takes the old
/// pad's uuid (`newPad->SetUuid( oldPad->m_Uuid )`), the others keep the new ones they have (`ResetUuid`), none of them one a matched pad took. A pad the record holds
/// gets it in its text; a library footprint's (the writer's `library_aperture_uuid`) by its place, `child_uuids` `aperture:<k>` (a record made for it if need be).
pub fn keep_matched_aperture_uuids(record: &mut Option<FootprintExtra>, reference: &str, new: &Footprint, written_name: &str, old: &[BoardAperturePad]) {
    let on_record = record.as_ref().filter(|e| !e.aux_pads.is_empty() && e.source_name == written_name);
    let (pads, uuids): (Vec<AperturePad>, Vec<String>) = match on_record {
        Some(e) => record_aperture_pads(e).into_iter().enumerate().map(|(j, bp)| (bp.pad, bp.uuid.unwrap_or_else(|| format!("missing:{j}")))).unzip(),
        None => new.library.as_deref().map(|l| l.aperture_pads.as_slice()).unwrap_or_default().iter().enumerate().map(|(i, ap)| (ap.clone(), crate::pcb::library_aperture_uuid(None, reference, i, ap))).unzip(),
    };
    let old_pads: Vec<AperturePad> = old.iter().map(|bp| bp.pad.clone()).collect();
    let mut want: Vec<Option<String>> = vec![None; pads.len()];
    for (i, j) in match_aperture_pads(&old_pads, &pads) {
        want[j] = old[i].uuid.clone();
    }
    let kept: std::collections::BTreeSet<String> = want.iter().flatten().cloned().collect();
    let mut taken = kept.clone();
    let mut fin: Vec<String> = Vec::with_capacity(pads.len());
    for (j, u) in uuids.iter().enumerate() {
        fin.push(match &want[j] {
            Some(w) => w.clone(),
            None if !taken.contains(u) && !u.starts_with("missing:") => {
                taken.insert(u.clone());
                u.clone()
            }
            None => {
                let u = (0..).map(|n| crate::uuid_from_seed(&format!("footprint:{reference}:aperture:fresh:{j}:{n}"))).find(|u| !taken.contains(u)).unwrap();
                taken.insert(u.clone());
                u
            }
        });
    }
    if on_record.is_some() {
        let e = record.as_mut().unwrap();
        let order = record_aperture_order(e);
        for (j, u) in fin.iter().enumerate() {
            if *u != uuids[j] {
                let i = order[j];
                e.aux_pads[i].text = with_text_uuid(&e.aux_pads[i].text, u);
            }
        }
    } else {
        for (j, u) in fin.iter().enumerate().filter(|(j, u)| **u != uuids[*j]) {
            let e = record.get_or_insert_with(|| FootprintExtra { id: reference.to_string(), library_frame: true, ..Default::default() });
            e.child_uuids.insert(format!("aperture:{j}"), u.clone());
        }
    }
}

/// `pads` as the record `e` holds its pads with no copper: each one's text in the record's frame ([`aux_frame`]), its net apart. The inverse of [`record_aperture_pads`].
pub fn record_aux_pads(e: &FootprintExtra, pads: &[BoardAperturePad]) -> Vec<FootprintAuxPad> {
    let (side, rot, turn) = aux_frame(e);
    let fp = FootprintInstance { id: e.id.clone(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, rot, side, label: Default::default() };
    pads.iter()
        .enumerate()
        .map(|(i, bp)| {
            let uuid = bp.uuid.clone().unwrap_or_else(|| crate::pcb::library_aperture_uuid(None, &e.id, i, &bp.pad));
            let mut text = String::new();
            crate::pcb::write_aperture_pad(&mut text, &bp.pad, &fp, turn, None, &uuid);
            FootprintAuxPad { text: text.trim().to_string(), net: bp.net.clone() }
        })
        .collect()
}

/// The pads with no copper the board writes for the footprint `reference` (on `footprint`, whose name in the file is `written_name`): its record's while the record
/// holds the footprint's own (`source_name`, as `pcb::write_footprint` writes them), else its library footprint's, each with the uuid the writer gives it.
pub fn board_aperture_pads(design: &Design, footprint: &Footprint, reference: &str, written_name: &str) -> Vec<BoardAperturePad> {
    let extra = design.drawings.as_ref().and_then(|d| d.footprint_extras.iter().find(|e| e.id == reference));
    if let Some(e) = extra.filter(|e| e.source_name == written_name) {
        return record_aperture_pads(e);
    }
    eda_model::footprint::library_facts_in_effect(extra, footprint, written_name)
        .map(|l| l.aperture_pads.iter().enumerate().map(|(i, ap)| BoardAperturePad { pad: ap.clone(), net: String::new(), uuid: Some(crate::pcb::library_aperture_uuid(extra, reference, i, ap)) }).collect())
        .unwrap_or_default()
}

/// The aperture pad `ap` as the Footprint Editor holds a pad ([`LibraryPad`]: its layers, margins and other forms), read from the `.kicad_mod` form KiCad writes of it.
pub fn aperture_library_pad(ap: &AperturePad) -> Option<LibraryPad> {
    let fp = FootprintInstance { id: String::new(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, rot: 0, side: Side::Top, label: Default::default() };
    let mut text = String::from("(footprint \"aperture\" (layer \"F.Cu\")\n");
    crate::pcb::write_aperture_pad(&mut text, ap, &fp, false, None, "00000000-0000-0000-0000-000000000000");
    text.push(')');
    crate::parse_library_footprint(&text).ok()?.footprint.pads.into_iter().next()
}

/// What the board's footprint has of the library footprint `lib` beyond the engine's footprint (`LibraryFootprintFacts::pads`, `aperture_pads`): each copper pad's file
/// facts (its layer set, margins, ..) in the order of `lib`'s copper pads, and its pads on no copper -- what [`crate::parse_footprint_file`] reads of the `.kicad_mod`
/// [`crate::export_kicad_mod`] writes of it, as a footprint saved to a library and put on the board has them. Empty when that file has no copper pad.
pub fn library_pad_facts(lib: &LibraryFootprint) -> (Vec<PadMaskInfo>, Vec<AperturePad>) {
    crate::parse_footprint_file(&crate::export_kicad_mod(lib), &lib.name).ok().and_then(|f| f.library).map(|l| (l.pads, l.aperture_pads)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tdson() -> Vec<AperturePad> {
        let fp = crate::parse_footprint_file(include_str!("../tests/fixtures/TDSON-8-1.kicad_mod"), "Lib:TDSON-8-1").unwrap();
        fp.library.unwrap().aperture_pads
    }

    /// Written into a record's frame and read back, on either side, at any turn, read in the library's frame or not: the same pads, nets and uuids.
    #[test]
    fn a_records_aperture_pads_read_back_as_they_were_written_in_every_frame() {
        let pads: Vec<BoardAperturePad> = tdson().into_iter().enumerate().map(|(i, pad)| BoardAperturePad { pad, net: if i == 0 { "GND".into() } else { String::new() }, uuid: Some(format!("00000000-0000-0000-0000-00000000000{i}")) }).collect();
        for (bottom, rot, library_frame) in [(false, 0, false), (false, 90_000, true), (true, 0, true), (true, 270_000, true), (true, 180_000, false)] {
            let e = FootprintExtra { id: "Q1".into(), courtyard_bottom: bottom, aux_pads_rot: rot, library_frame, ..Default::default() };
            let e = FootprintExtra { aux_pads: record_aux_pads(&e, &pads), ..e };
            assert_eq!(e.aux_pads.len(), 9);
            let (paste, mask) = if bottom { ("B.Paste", "B.Mask") } else { ("F.Paste", "F.Mask") };
            assert_eq!(e.aux_pads.iter().filter(|a| a.text.contains(&format!("(layers \"{paste}\")"))).count(), 8, "{:?}", e.aux_pads);
            assert_eq!(e.aux_pads.iter().filter(|a| a.text.contains(&format!("(layers \"{mask}\")"))).count(), 1);
            assert!(e.aux_pads.iter().all(|a| !a.text.contains("(net ")), "the net is the record's, apart");
            assert_eq!(record_aperture_pads(&e), pads, "bottom {bottom}, turned {rot}, library frame {library_frame}");
        }
    }

    /// The Footprint Editor's pad of an aperture pad is the pad the library file has, and a footprint of such pads saved and read again has them.
    #[test]
    fn an_aperture_pad_is_the_editors_pad_and_back() {
        let pads = tdson();
        let mut lib = crate::parse_library_footprint(include_str!("../tests/fixtures/TDSON-8-1.kicad_mod")).unwrap().footprint;
        let from_file: Vec<LibraryPad> = lib.pads.iter().filter(|p| p.number.is_empty()).map(|p| LibraryPad { id: String::new(), ..p.clone() }).collect();
        let made: Vec<LibraryPad> = pads.iter().map(|ap| LibraryPad { id: String::new(), ..aperture_library_pad(ap).unwrap() }).collect();
        assert_eq!(made, from_file);
        lib.pads.retain(|p| !p.number.is_empty());
        let copper = lib.pads.len();
        lib.pads.extend(made);
        let (facts, apertures) = library_pad_facts(&lib);
        assert_eq!((facts.len(), apertures), (copper, pads));
    }

    /// A record's pad on no copper this reader cannot place (no `(size ..)`) is not lost: it is no placed pad, and stays as the file had it.
    #[test]
    fn a_record_pad_that_cannot_be_placed_is_kept_as_it_was() {
        let odd = FootprintAuxPad { text: "(pad \"\" smd rect (at 1 2) (layers \"F.Paste\") (uuid \"00000000-0000-0000-0000-0000000000aa\"))".into(), net: String::new() };
        let good = record_aux_pads(&FootprintExtra { id: "Q1".into(), ..Default::default() }, &[BoardAperturePad { pad: tdson().remove(0), net: String::new(), uuid: None }]);
        let e = FootprintExtra { id: "Q1".into(), aux_pads: vec![good[0].clone(), odd.clone()], ..Default::default() };
        assert_eq!(record_aperture_pads(&e).len(), 1);
        assert_eq!(record_unplaced_aux_pads(&e), [odd]);
    }
}
