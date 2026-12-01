//! A footprint's copper pads keep their uuids through what KiCad keeps them through (dog-board-todo, gap D): a flip (`FOOTPRINT::Flip` flips every child and touches
//! no uuid), a new reference (`FOOTPRINT::SetReference` touches no child) and an exchange (`ExchangeFootprint`: `newPad->SetUuid( oldPad->m_Uuid )` for each pad
//! `matchItemsBySimilarity<PAD>` matches). A pad's uuid is made from its place in the frame its footprint is written in, from the reference
//! ([`eda_kicad::copper_pad_uuids`]), so each of these would make it anew; what it was is kept in the footprint's record instead (`FootprintExtra::child_uuids`,
//! `pad:<n>#<k>`), for the pads whose uuid would change only -- a board on which nothing of the kind was done is written as every earlier build wrote it, so the
//! DRC exclusions saved with it (`DrcExclusion::items`, matched by uuid) still match. The writer never writes one twice over the board (a kept uuid is its
//! footprint's; a pad made the same from its place gets another).

use super::Board;
use eda_model::ir::{FootprintExtra, FootprintInstance};
use eda_model::Footprint;

/// The uuid each copper pad of a footprint is written with, by its index in the footprint: its place (`pad:<n>#<k>`) and its uuid.
pub(crate) type PadUuids = Vec<(String, String)>;

impl Board<'_> {
    /// The pad uuids of each of `parts` as the board writes them now (a part not placed has none).
    pub(crate) fn pad_uuids_now<'r>(&self, parts: impl IntoIterator<Item = &'r str>) -> Vec<(String, PadUuids)> {
        parts.into_iter().map(|r| (r.to_string(), eda_kicad::copper_pad_uuids(&self.design, self.model, r))).filter(|(_, u)| !u.is_empty()).collect()
    }

    /// After a flip (or any change of side) of the parts `before` was taken of: each pad whose uuid the board would now write otherwise keeps the one it had.
    pub(crate) fn keep_pad_uuids(&mut self, before: Vec<(String, PadUuids)>) {
        for (reference, was) in before {
            let now = eda_kicad::copper_pad_uuids(&self.design, self.model, &reference);
            self.keep_pad_uuids_of(&reference, &was, &now);
        }
    }

    /// After a rename of the parts `before` was taken of (under their old references), with `new_of` the new reference of each: each pad keeps the uuid it had. The
    /// model still has the part under its old reference.
    pub(crate) fn keep_pad_uuids_renamed(&mut self, before: Vec<(String, PadUuids)>, new_of: &std::collections::BTreeMap<String, String>) {
        for (old, was) in before {
            let Some(new) = new_of.get(&old) else { continue };
            let Some(footprint) = self.model.part(&old).and_then(|p| self.model.footprint_of(p)) else { continue };
            let Some(fp) = self.pose_of(new).cloned() else { continue };
            let now = eda_kicad::copper_pad_uuids_on(&self.design, &fp, &footprint);
            self.keep_pad_uuids_of(new, &was, &now);
        }
    }

    /// The exchange of `reference`'s footprint `old` for `new` (placed at `pose`), done: each new pad matched to an old one (`matches`, `(old, new)`) takes the old
    /// pad's uuid (`old_uuids`, as the board wrote it); every other gets a new one if the one it would be written with is one of those.
    pub(crate) fn keep_matched_pad_uuids(&mut self, reference: &str, pose: &FootprintInstance, new: &Footprint, matches: &[(usize, usize)], old_uuids: &PadUuids) {
        if old_uuids.is_empty() {
            return;
        }
        let now = eda_kicad::copper_pad_uuids_on(&self.design, pose, new);
        let mut want: Vec<(String, String)> = now.clone();
        let mut matched = vec![false; now.len()];
        for &(i, j) in matches {
            if let (Some((_, u)), Some(w)) = (old_uuids.get(i), want.get_mut(j)) {
                w.1 = u.clone();
                matched[j] = true;
            }
        }
        // (`newPad->ResetUuid()`: an unmatched pad is never one of the old pads)
        let kept: std::collections::BTreeSet<String> = (0..want.len()).filter(|&j| matched[j]).map(|j| want[j].1.clone()).collect();
        for j in 0..want.len() {
            if !matched[j] && kept.contains(&want[j].1) {
                want[j].1 = (0..).map(|n| eda_kicad::uuid_from_seed(&format!("footprint:{reference}:pad:fresh:{j}:{n}"))).find(|u| !kept.contains(u)).unwrap();
            }
        }
        self.set_pad_uuids(reference, &want, &now);
    }

    /// `was` kept over `now`, pad by pad (the same footprint, so the same places).
    fn keep_pad_uuids_of(&mut self, reference: &str, was: &PadUuids, now: &PadUuids) {
        if was.len() != now.len() || was.iter().zip(now).any(|(a, b)| a.0 != b.0) {
            return;
        }
        self.set_pad_uuids(reference, was, now);
    }

    /// Each pad of `reference` whose uuid in `want` is not the one it is written with (`now`) keeps `want`'s in its record (`child_uuids`, a record made if need be).
    fn set_pad_uuids(&mut self, reference: &str, want: &PadUuids, now: &PadUuids) {
        let changes: Vec<(String, String)> = want.iter().zip(now).filter(|(w, n)| w.1 != n.1).map(|(w, _)| w.clone()).collect();
        if changes.is_empty() {
            return;
        }
        let dr = self.drawings_mut();
        let e = match dr.footprint_extras.iter().position(|e| e.id == reference) {
            Some(i) => &mut dr.footprint_extras[i],
            None => {
                dr.footprint_extras.push(FootprintExtra { id: reference.to_string(), library_frame: true, ..Default::default() });
                dr.footprint_extras.sort_by(|a, b| a.id.cmp(&b.id));
                let i = dr.footprint_extras.iter().position(|e| e.id == reference).unwrap();
                &mut dr.footprint_extras[i]
            }
        };
        for (place, u) in changes {
            e.child_uuids.insert(place, u);
        }
    }
}
