//! A footprint's courtyard graphics as the board file wrote them (`FootprintExtra::courtyard_items`: `(fp_line ..)`, `(fp_rect ..)` .. on `F.CrtYd` / `B.CrtYd`,
//! written back verbatim): their layer read, and the two properties a global edit sets on a `PCB_SHAPE` -- `SetLayer` and the stroke's width (`STROKE_PARAMS::SetWidth`)
//! -- set in the text (`DIALOG_GLOBAL_EDIT_TEXT_AND_GRAPHICS::processItem`, `PCB_SHAPE::StyleFromSettings` at KiCad 8303b2ad; UI-LEFT-2 PP23).

use crate::sexpr::{self, Sexpr};
use eda_model::units::Nm;

/// A footprint's courtyard items (`FootprintExtra::courtyard_items`) as graphics of its definition (`FpArt::courtyard`'s frame: the footprint seen from the top, on
/// `F.CrtYd` for its own side): what Edit Footprint's copy holds of them (`LoadFootprintFromBoard` clones the courtyard lines with the rest). A footprint read on the
/// back in the library's frame (`FootprintExtra::library_frame`) has them turned half a turn with its other items (`pcb::half_turned`). Each comes with the uuid the
/// file gave it (or none).
pub fn courtyard_item_shapes(extra: &eda_model::ir::FootprintExtra) -> Vec<(eda_model::fp_art::FpShape, Option<String>)> {
    courtyard_item_shapes_each(extra).into_iter().flatten().collect()
}

/// [`courtyard_item_shapes`] item by item: `None` for an item whose text is no shape the reader knows.
pub fn courtyard_item_shapes_each(extra: &eda_model::ir::FootprintExtra) -> Vec<Option<(eda_model::fp_art::FpShape, Option<String>)>> {
    let side = if extra.courtyard_bottom { eda_model::ir::Side::Bottom } else { eda_model::ir::Side::Top };
    let mut out: Vec<Option<(eda_model::fp_art::FpShape, Option<String>)>> = extra
        .courtyard_items
        .iter()
        .map(|item| {
            let Ok(Sexpr::List(l)) = sexpr::parse(item) else { return None };
            let s = sexpr::tag(&l).and_then(|tag| crate::fp_art_io::read_courtyard_shape(&l, tag, side))?;
            Some((s, crate::import_items::item_uuid(&l)))
        })
        .collect();
    if side == eda_model::ir::Side::Bottom && extra.library_frame {
        let half_turn = eda_model::ir::FootprintInstance { id: String::new(), at: eda_model::ir::Point { x: Nm::ZERO, y: Nm::ZERO }, rot: 180_000, side: eda_model::ir::Side::Top, label: Default::default() };
        let turned = eda_model::fp_art::FpArt { courtyard: out.iter().flatten().map(|(s, _)| s.clone()).collect(), ..Default::default() }.moved(&half_turn).courtyard;
        for ((s, _), t) in out.iter_mut().flatten().zip(turned) {
            *s = t;
        }
    }
    out
}

/// `matchItemsBySimilarity<BOARD_ITEM>` (pcb_edit_frame.cpp at KiCad 8303b2ad, `ExchangeFootprint`) of the old footprint's courtyard graphics `old` with the new one's
/// `new` (each in the definition's frame): every pair of the same kind of shape scored by `PCB_SHAPE::Similarity` -- 1, times 0.9 for another layer, another line width,
/// another line style, another fill (`EDA_SHAPE::Similarity`) and for each point that differs (the start, the end, then the others: KiCad's `m_start`, `m_end`, arc centre and
/// Bézier controls, and the longest common run of a polygon's points) -- the best pairs first (ties by the old shape's place, then the new one's), each shape in one pair at
/// most; a shape of another kind scores 0 and is never matched. Simplification: courtyard graphics are matched among themselves (KiCad pools every graphic of the footprint).
/// `(old, new)` indices.
pub fn match_courtyard_shapes(old: &[eda_model::fp_art::FpShape], new: &[eda_model::fp_art::FpShape]) -> Vec<(usize, usize)> {
    let score = |a: &eda_model::fp_art::FpShape, b: &eda_model::fp_art::FpShape| -> Option<f64> {
        if std::mem::discriminant(&a.shape) != std::mem::discriminant(&b.shape) {
            return None;
        }
        let mut s = 1.0;
        let (pa, pb) = (a.shape.points(), b.shape.points());
        let points_differ = (0..pa.len().max(pb.len())).filter(|&i| pa.get(i) != pb.get(i)).count();
        for differs in [a.shape.layer() != b.shape.layer(), a.shape.stroke_width() != b.shape.stroke_width(), a.style != b.style, a.shape.is_filled() != b.shape.is_filled() || a.hatch != b.hatch] {
            if differs {
                s *= 0.9;
            }
        }
        Some(s * 0.9f64.powi(points_differ as i32))
    };
    let mut pairs: Vec<(f64, usize, usize)> = old.iter().enumerate().flat_map(|(i, a)| new.iter().enumerate().filter_map(move |(j, b)| score(a, b).map(|s| (s, i, j)))).collect();
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let (mut used_old, mut used_new) = (vec![false; old.len()], vec![false; new.len()]);
    let mut out = Vec::new();
    for (_, i, j) in pairs {
        if !used_old[i] && !used_new[j] {
            used_old[i] = true;
            used_new[j] = true;
            out.push((i, j));
        }
    }
    out
}

/// The layer of a courtyard item (`(layer "F.CrtYd")`).
pub fn courtyard_item_layer(item: &str) -> Option<String> {
    let Ok(Sexpr::List(l)) = sexpr::parse(item) else { return None };
    sexpr::find(&l, "layer").and_then(|x| sexpr::txt(x, 1)).map(str::to_string)
}

/// The item with its layer and its line width set, each when given: `(layer ..)` replaced; the width in `(stroke (width ..))`, or in the older `(width ..)` of a file
/// before strokes (`PCB_IO_KICAD_SEXPR_PARSER::parsePCB_SHAPE` reads both), one added to the stroke when it had none. `None` when the text is not a list.
pub fn restyle_courtyard_item(item: &str, layer: Option<&str>, width: Option<Nm>) -> Option<String> {
    let Ok(Sexpr::List(mut l)) = sexpr::parse(item) else { return None };
    if let Some(layer) = layer {
        let node = Sexpr::List(vec![Sexpr::Atom("layer".into()), sexpr::quoted_atom(layer)]);
        match l.iter().position(|x| x.as_list().is_some_and(|x| sexpr::tag(x) == Some("layer"))) {
            Some(i) => l[i] = node,
            None => l.push(node),
        }
    }
    if let Some(w) = width {
        let width_node = Sexpr::List(vec![Sexpr::Atom("width".into()), Sexpr::Atom(crate::mm(w))]);
        if let Some(i) = l.iter().position(|x| x.as_list().is_some_and(|x| sexpr::tag(x) == Some("stroke"))) {
            if let Sexpr::List(stroke) = &mut l[i] {
                match stroke.iter().position(|x| x.as_list().is_some_and(|x| sexpr::tag(x) == Some("width"))) {
                    Some(j) => stroke[j] = width_node,
                    None => stroke.insert(1, width_node),
                }
            }
        } else if let Some(i) = l.iter().position(|x| x.as_list().is_some_and(|x| sexpr::tag(x) == Some("width"))) {
            l[i] = width_node;
        } else {
            l.push(Sexpr::List(vec![Sexpr::Atom("stroke".into()), width_node, Sexpr::List(vec![Sexpr::Atom("type".into()), Sexpr::Atom("solid".into())])]));
        }
    }
    Some(sexpr::to_text(&Sexpr::List(l)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eda_model::units::mm;

    #[test]
    fn the_layer_and_the_stroke_width_are_set_in_the_text() {
        let item = r#"(fp_rect (start -1 -1) (end 1 1) (stroke (width 0.05) (type solid)) (fill none) (layer "F.CrtYd") (uuid "a"))"#;
        assert_eq!(courtyard_item_layer(item).as_deref(), Some("F.CrtYd"));
        let out = restyle_courtyard_item(item, Some("B.CrtYd"), Some(mm(0.1))).unwrap();
        assert_eq!(out, r#"(fp_rect (start -1 -1) (end 1 1) (stroke (width 0.1) (type solid)) (fill none) (layer "B.CrtYd") (uuid "a"))"#);
        assert_eq!(restyle_courtyard_item(item, None, None).unwrap(), item, "nothing asked, the text as it was");
    }

    #[test]
    fn an_older_width_is_set_where_it_is() {
        let item = r#"(fp_line (start 0 0) (end 1 0) (layer "F.CrtYd") (width 0.05))"#;
        assert_eq!(restyle_courtyard_item(item, None, Some(mm(0.12))).unwrap(), r#"(fp_line (start 0 0) (end 1 0) (layer "F.CrtYd") (width 0.12))"#);
    }
}
