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
/// `new` (each in the definition's frame): every pair scored by [`courtyard_shape_similarity`], the best pairs first (ties by the old shape's place, then the new
/// one's), each shape in one pair at most ([`eda_model::fp_exchange::match_by_similarity`]); a shape of another kind scores 0 and is never matched. Simplification:
/// courtyard graphics are matched among themselves (KiCad pools every graphic of the footprint; the port keeps no matched uuid for the others). Simplification: the
/// shapes are compared in the definition's frame; KiCad compares them on the board (`aNew` is placed, flipped and turned before the match, pcb_edit_frame.cpp
/// 2735-2745), where a footprint turned by an angle that is not a quarter turn has its rectangles as polygons and every point rounded to the nanometre
/// (dog-board-todo). `(old, new)` indices.
pub fn match_courtyard_shapes(old: &[eda_model::fp_art::FpShape], new: &[eda_model::fp_art::FpShape]) -> Vec<(usize, usize)> {
    eda_model::fp_exchange::match_by_similarity(old.len(), new.len(), |i, j| courtyard_shape_similarity(&old[i], &new[j]))
}

/// `PCB_SHAPE::Similarity` over `EDA_SHAPE::Similarity` (pcb_shape.cpp, eda_shape.cpp at KiCad 8303b2ad) of two footprint graphics: 0 for two kinds of shape; else 1,
/// times 0.9 for another layer, another fill, another line width, another line style, and for each of `m_start`, `m_end`, `m_arcCenter`, `m_bezierC1`, `m_bezierC2`
/// that differs (a segment's and a rectangle's ends, a circle's centre and the point on it, an arc's ends in KiCad's winding and its centre -- [`kicad_arc`] -- a
/// curve's ends and controls; what a kind does not use is the same in both), times 0.9 per point of a curve's flattened points (`m_bezierPoints`) and of a polygon's
/// points outside their longest common run (`alg::longest_common_subset`): `0.9^(m + n - 2 * longest)`, a polygon's points each taken as the step from the one
/// before it (the first from the origin), so a polygon moved scores one point off and one with a point inserted two.
pub fn courtyard_shape_similarity(a: &eda_model::fp_art::FpShape, b: &eda_model::fp_art::FpShape) -> f64 {
    use eda_model::ir::Shape;
    if std::mem::discriminant(&a.shape) != std::mem::discriminant(&b.shape) {
        return 0.0;
    }
    type P = Option<eda_model::ir::Point>;
    // `m_start`, `m_end`, `m_arcCenter`, `m_bezierC1`, `m_bezierC2`
    let kicad_points = |s: &Shape| -> [P; 5] {
        match s {
            Shape::Segment { start, end, .. } | Shape::Rect { start, end, .. } => [Some(*start), Some(*end), None, None, None],
            Shape::Circle { center, end, .. } => [Some(*center), Some(*end), None, None, None],
            Shape::Arc { start, mid, end, .. } => {
                let xy = |p: &eda_model::ir::Point| (p.x.get(), p.y.get());
                let pt = |(x, y): (i64, i64)| eda_model::ir::Point { x: Nm::new(x), y: Nm::new(y) };
                let (s, e, c) = kicad_arc(xy(start), xy(mid), xy(end));
                [Some(pt(s)), Some(pt(e)), Some(pt(c)), None, None]
            }
            Shape::Bezier { start, c1, c2, end, .. } => [Some(*start), Some(*end), None, Some(*c1), Some(*c2)],
            Shape::Polygon { .. } => [None; 5],
        }
    };
    // `PCB_SHAPE::Similarity`: the layer, times `EDA_SHAPE::Similarity`: the fill, the width, the style, the points
    let pcb = if a.shape.layer() != b.shape.layer() { 0.9 } else { 1.0 };
    let mut s = 1.0;
    for differs in [a.shape.is_filled() != b.shape.is_filled() || a.hatch != b.hatch, a.shape.stroke_width() != b.shape.stroke_width(), a.style != b.style] {
        if differs {
            s *= 0.9;
        }
    }
    for (p, q) in kicad_points(&a.shape).iter().zip(kicad_points(&b.shape).iter()) {
        if p != q {
            s *= 0.9;
        }
    }
    // (`std::pow( 0.9, m + n - 2 * longest )`)
    let off_run = |x: &[eda_model::ir::Point], y: &[eda_model::ir::Point]| (x.len() + y.len() - 2 * eda_model::fp_exchange::longest_common_run(x, y)) as f64;
    let (ba, bb) = (a.shape.bezier_points().unwrap_or_default(), b.shape.bezier_points().unwrap_or_default());
    s *= 0.9f64.powf(off_run(&ba, &bb));
    // (each point the step from the one before: `lastPt - CVertex( ii )`)
    let steps = |s: &Shape| -> Vec<eda_model::ir::Point> {
        let Shape::Polygon { pts, .. } = s else { return Vec::new() };
        let mut last = eda_model::ir::Point { x: Nm::ZERO, y: Nm::ZERO };
        pts.iter()
            .map(|p| {
                let d = eda_model::ir::Point { x: last.x - p.x, y: last.y - p.y };
                last = *p;
                d
            })
            .collect()
    };
    s *= 0.9f64.powf(off_run(&steps(&a.shape), &steps(&b.shape)));
    pcb * s
}

/// KiCad's `RotatePoint( int* pX, int* pY, int cx, int cy, const EDA_ANGLE& )` (trigo.cpp): `p` turned by `deg` about `c`, in nanometres -- the quarter turns exact,
/// any other angle rounded to the nanometre (`KiROUND`).
fn rotate_point(p: (i64, i64), c: (i64, i64), deg: f64) -> (i64, i64) {
    let a = deg.rem_euclid(360.0);
    let (x, y) = (p.0 - c.0, p.1 - c.1);
    let (rx, ry) = if a == 0.0 {
        (x, y)
    } else if a == 90.0 {
        (y, -x)
    } else if a == 180.0 {
        (-x, -y)
    } else if a == 270.0 {
        (-y, x)
    } else {
        let (sin, cos) = a.to_radians().sin_cos();
        (((y as f64) * sin + (x as f64) * cos).round() as i64, ((y as f64) * cos - (x as f64) * sin).round() as i64)
    };
    (rx + c.0, ry + c.1)
}

/// `EDA_SHAPE::GetArcMid` of an arc with no cached mid (eda_shape.cpp at KiCad 8303b2ad): the start turned by `-GetArcAngle() / 2` about the centre `c`, the arc's
/// angle made from its points (`CalcArcAngles`: the end's angle at least the start's, a whole turn when they are the same), in nanometres.
fn arc_mid(start: (i64, i64), end: (i64, i64), c: (i64, i64)) -> (i64, i64) {
    // (`EDA_ANGLE( const VECTOR2D& )`, its exact cases first)
    let angle_of = |q: (i64, i64)| {
        let (x, y) = (q.0 - c.0, q.1 - c.1);
        match () {
            _ if x == 0 && y == 0 => 0.0,
            _ if y == 0 => if x >= 0 { 0.0 } else { -180.0 },
            _ if x == 0 => if y >= 0 { 90.0 } else { -90.0 },
            _ if x == y => if x >= 0 { 45.0 } else { -135.0 },
            _ if x == -y => if x >= 0 { -45.0 } else { 135.0 },
            _ => (y as f64).atan2(x as f64).to_degrees(),
        }
    };
    let (sa, mut ea) = (angle_of(start), angle_of(end));
    if ea == sa {
        ea = sa + 360.0;
    }
    while ea < sa {
        ea += 360.0;
    }
    rotate_point(start, c, -(ea - sa) / 2.0)
}

/// An arc's `m_start`, `m_end` and `m_arcCenter` as KiCad's reader makes them of the file's three points (`PCB_IO_KICAD_SEXPR_PARSER::parsePCB_SHAPE` ->
/// `EDA_SHAPE::SetArcGeometry`, eda_shape.cpp at KiCad 8303b2ad): the centre through the three points (`CalcArcCenter`), and the ends swapped when the mid
/// `GetArcMid` makes of them lands on the other side of the arc from the file's (`( new_mid - aMid )` longer than `( new_mid - m_arcCenter )`): KiCad keeps every arc in
/// one winding, so an arc and the same arc written from its other end are one arc. Version mix: the centre is `drc_markers::calc_arc_centre`, a port of
/// `CalcArcCenter` at KiCad 25ec2335 (exact numerators, one rounding); 8303b2ad's trigo.cpp (369-552) finds it by the chords' slopes with an uncertainty window
/// (ported as `eda_pns::kigeom::calc_arc_center`, which eda-kicad does not depend on). The two can differ by a nanometre or so on an arc whose centre is not on the
/// grid (dog-board-todo).
fn kicad_arc(start: (i64, i64), mid: (i64, i64), end: (i64, i64)) -> ((i64, i64), (i64, i64), (i64, i64)) {
    let c = crate::drc_markers::calc_arc_centre([start.0, start.1], [mid.0, mid.1], [end.0, end.1]);
    let c = (c[0], c[1]);
    let new_mid = arc_mid(start, end, c);
    let sq = |a: (i64, i64), b: (i64, i64)| ((a.0 - b.0) as f64).powi(2) + ((a.1 - b.1) as f64).powi(2);
    if sq(new_mid, mid) > sq(new_mid, c) { (end, start, c) } else { (start, end, c) }
}

/// A courtyard item's text as a board file of this version may hold it: an arc of a file from before KiCad 6's arc format (`LEGACY_ARC_FORMATTING`, `(fp_arc (start
/// <centre>) (end <first point>) (angle <degrees>))`) as KiCad's reader makes it (`PCB_IO_KICAD_SEXPR_PARSER::parsePCB_SHAPE`: `SetCenter`, `SetStart`,
/// `SetArcAngleAndEnd( angle, true )` -- the end the start turned by `-angle` about the centre, `RotatePoint`, and the two swapped for a negative angle) and writes it,
/// `(start ..) (mid ..) (end ..)`; every other token as it was. The record keeps the file's text; written as it was into a file of this version, kicad-cli refuses it
/// ("Expecting 'mid'"). Any other text is returned as it is.
pub fn modern_courtyard_item(item: &str) -> String {
    if !item.trim_start().starts_with("(fp_arc") || !item.contains("(angle ") {
        return item.to_string();
    }
    let Ok(Sexpr::List(l)) = sexpr::parse(item) else { return item.to_string() };
    // in nanometres, KiCad's internal unit (`parseBoardUnits`)
    let nm = |v: f64| (v * 1e6).round() as i64;
    let xy = |name: &str| sexpr::find(&l, name).and_then(|x| Some((nm(sexpr::num(x, 1)?), nm(sexpr::num(x, 2)?))));
    let (Some(c), Some(p), Some(a)) = (xy("start"), xy("end"), sexpr::find(&l, "angle").and_then(|x| sexpr::num(x, 1))) else { return item.to_string() };
    // `SetArcAngleAndEnd( angle, true )`: the end the start turned by `-angle.Normalize720()` about the centre, the two swapped for a negative angle
    let mut n = a;
    while n < -360.0 {
        n += 360.0;
    }
    while n >= 360.0 {
        n -= 360.0;
    }
    let (mut start, mut end) = (p, rotate_point(p, c, -n));
    if a < 0.0 {
        std::mem::swap(&mut start, &mut end);
    }
    let mid = arc_mid(start, end, c);
    let num = |v: i64| {
        let (sign, v) = if v < 0 { ("-", -v) } else { ("", v) };
        let frac = format!("{:06}", v % 1_000_000);
        let frac = frac.trim_end_matches('0');
        if frac.is_empty() { format!("{sign}{}", v / 1_000_000) } else { format!("{sign}{}.{frac}", v / 1_000_000) }
    };
    let point = |tag: &str, (x, y): (i64, i64)| Sexpr::List(vec![Sexpr::Atom(tag.into()), Sexpr::Atom(num(x)), Sexpr::Atom(num(y))]);
    let mut out: Vec<Sexpr> = Vec::with_capacity(l.len());
    for x in l {
        match x.as_list().and_then(sexpr::tag) {
            Some("start") => {
                out.push(point("start", start));
                out.push(point("mid", mid));
            }
            Some("end") => out.push(point("end", end)),
            Some("angle") => {}
            _ => out.push(x),
        }
    }
    sexpr::to_text(&Sexpr::List(out))
}

/// A courtyard item's text (`FootprintExtra::courtyard_items`, as its file wrote it for the side it was read on) for the footprint on the other side: what
/// `FOOTPRINT::Flip` makes of the child (`PCB_SHAPE::Flip`, footprint.cpp ~3006 at KiCad 8303b2ad), whatever its layer -- each point (`start`, `mid`, `end`, `center`,
/// every `xy`) mirrored in the footprint's frame, an older arc's `(angle ..)` negated, every layer name flipped (`FlipLayer`), and every other token -- its stroke,
/// fill, `(locked yes)`, uuid -- as it was. The mirror is in x, or in y when `library_frame`: the reader and the writer give a back footprint held in the library's frame
/// half a turn (`courtyard_item_shapes`, `pcb::write_footprint`'s `turn`), and a mirror in x and a half turn are a mirror in y. A number is negated as text (its sign
/// added or taken off), so a second flip gives the text back. `None` for a text that does not parse.
pub fn flipped_courtyard_item(item: &str, library_frame: bool) -> Option<String> {
    let Ok(Sexpr::List(mut l)) = sexpr::parse(item) else { return None };
    let axis = if library_frame { 2 } else { 1 };
    flip_in(&mut l, axis);
    Some(sexpr::to_text(&Sexpr::List(l)))
}

fn negated(text: &str) -> String {
    match text.strip_prefix('-') {
        Some(rest) => rest.to_string(),
        None if text.parse::<f64>().is_ok_and(|v| v == 0.0) => text.to_string(),
        None => format!("-{text}"),
    }
}

fn flip_in(list: &mut [Sexpr], axis: usize) {
    match sexpr::tag(list) {
        Some("start" | "mid" | "end" | "center" | "xy") => {
            if let Some(a) = list.get_mut(axis) {
                if let Some(t) = a.text().map(negated) {
                    sexpr::set_text(a, &t);
                }
            }
            return;
        }
        Some("angle") => {
            if let Some(a) = list.get_mut(1) {
                if let Some(t) = a.text().map(negated) {
                    sexpr::set_text(a, &t);
                }
            }
            return;
        }
        Some("layer" | "layers") => {
            for a in list.iter_mut().skip(1) {
                if let Some(t) = a.text().map(eda_model::fp_art::flip_layer) {
                    sexpr::set_text(a, &t);
                }
            }
            return;
        }
        // (a uuid, a stroke, a fill hold no place)
        Some("uuid" | "tstamp" | "stroke" | "fill") => return,
        _ => {}
    }
    for x in list.iter_mut() {
        if let Sexpr::List(inner) = x {
            flip_in(inner, axis);
        }
    }
}

/// The uuid the board writes the k-th courtyard item of the record `extra` of footprint `fp_id` with, the footprint on `side`: on the side the items were read for,
/// its text's (the text is written as it is); on the other, the one the board wrote there before the items were written flipped (when it wrote the footprint's
/// own courtyard in their place): the record's `crtyd:<k>` child uuid, else the one made from the place ([`crate::courtyard_graphic_uuid`]). So a board saved by an
/// earlier build -- a part on the back whose record Update / Change / Place Footprint made in the library's frame, a footprint flipped since it was read -- is
/// written with the uuids it was written with then, and a group member or a child uuid that named one still finds it.
pub fn courtyard_item_uuid(extra: &eda_model::ir::FootprintExtra, fp_id: &str, k: usize, side: eda_model::ir::Side) -> Option<String> {
    if extra.courtyard_bottom == (side == eda_model::ir::Side::Bottom) {
        extra.courtyard_items.get(k).and_then(|t| crate::aperture_pads::text_uuid(t))
    } else {
        Some(crate::courtyard_graphic_uuid(Some(extra), fp_id, k))
    }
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

    /// The flip of a courtyard item's text: mirrored in x (a record in the file's frame) or in y (one in the library's frame, read half a turn round), its layer flipped,
    /// every other token kept; an older arc's angle negated; a second flip is the text again.
    #[test]
    fn a_courtyard_item_is_flipped_in_its_text() {
        let line = r#"(fp_line (start -3 -2) (end 4 0) (stroke (width 0.05) (type solid)) (locked yes) (layer "F.CrtYd") (uuid "a"))"#;
        let x = flipped_courtyard_item(line, false).unwrap();
        assert_eq!(x, r#"(fp_line (start 3 -2) (end -4 0) (stroke (width 0.05) (type solid)) (locked yes) (layer "B.CrtYd") (uuid "a"))"#);
        let y = flipped_courtyard_item(line, true).unwrap();
        assert_eq!(y, r#"(fp_line (start -3 2) (end 4 0) (stroke (width 0.05) (type solid)) (locked yes) (layer "B.CrtYd") (uuid "a"))"#);
        assert_eq!(flipped_courtyard_item(&x, false).unwrap(), line);
        assert_eq!(flipped_courtyard_item(&y, true).unwrap(), line);
        let old_arc = "(fp_arc (start 1 0) (end 2 0) (angle 90) (layer B.CrtYd) (width 0.05))";
        assert_eq!(flipped_courtyard_item(old_arc, false).unwrap(), "(fp_arc (start -1 0) (end -2 0) (angle -90) (layer F.CrtYd) (width 0.05))");
    }

    /// An arc in the form of a file from before KiCad 6 (`(start <centre>) (end <first point>) (angle ..)`) as KiCad's reader makes it: the end is the first point turned by
    /// `-angle` about the centre (`SetArcAngleAndEnd`, `RotatePoint`), the two swapped for a negative angle; written `(start) (mid) (end)`.
    #[test]
    fn an_arc_of_an_older_file_is_written_with_its_mid() {
        let arc = "(fp_arc (start 0 0) (end 1 0) (angle 90) (layer F.CrtYd) (width 0.05))";
        assert_eq!(modern_courtyard_item(arc), "(fp_arc (start 1 0) (mid 0.707107 0.707107) (end 0 1) (layer F.CrtYd) (width 0.05))");
        let back = "(fp_arc (start 0 0) (end 1 0) (angle -90) (layer F.CrtYd) (width 0.05))";
        assert_eq!(modern_courtyard_item(back), "(fp_arc (start 0 -1) (mid 0.707107 -0.707107) (end 1 0) (layer F.CrtYd) (width 0.05))");
        // more than a turn: `Normalize720` first; a whole turn: the end on the start, the mid half a turn round (`CalcArcAngles`: a ring, not nothing)
        let arc = |a: &str| modern_courtyard_item(&format!("(fp_arc (start 0 0) (end 1 0) (angle {a}) (layer F.CrtYd) (width 0.05))"));
        assert_eq!(arc("450"), arc("90"));
        assert_eq!(arc("-450"), arc("-90"));
        assert_eq!(arc("360"), "(fp_arc (start 1 0) (mid -1 0) (end 1 0) (layer F.CrtYd) (width 0.05))");
        assert_eq!(arc("-200"), "(fp_arc (start -0.939693 0.34202) (mid -0.173648 -0.984808) (end 1 0) (layer F.CrtYd) (width 0.05))");
        let modern = r#"(fp_arc (start 1 0) (mid 0 1) (end -1 0) (stroke (width 0.05) (type solid)) (layer "F.CrtYd") (uuid "a"))"#;
        assert_eq!(modern_courtyard_item(modern), modern);
    }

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

    fn pt(x: f64, y: f64) -> eda_model::ir::Point {
        eda_model::ir::Point { x: mm(x), y: mm(y) }
    }

    fn polygon(pts: &[(f64, f64)]) -> eda_model::fp_art::FpShape {
        let pts = pts.iter().map(|&(x, y)| pt(x, y)).collect();
        eda_model::fp_art::FpShape::new(eda_model::ir::Shape::Polygon { id: String::new(), layer: "F.CrtYd".into(), stroke_width: mm(0.05), filled: false, pts })
    }

    fn arc(start: (f64, f64), mid: (f64, f64), end: (f64, f64)) -> eda_model::fp_art::FpShape {
        let (start, mid, end) = (pt(start.0, start.1), pt(mid.0, mid.1), pt(end.0, end.1));
        eda_model::fp_art::FpShape::new(eda_model::ir::Shape::Arc { id: String::new(), layer: "F.CrtYd".into(), stroke_width: mm(0.05), filled: false, start, mid, end })
    }

    /// `EDA_SHAPE::Similarity` scores a polygon by the longest common run of its points, each the step from the one before (`alg::longest_common_subset`): the
    /// old polygon with a point inserted (0.9^5: four steps in common of six and seven) is more like it than the old polygon with two points moved (0.9^8: two in
    /// common), though the second differs in fewer places point by point -- the old courtyard's uuid goes to the first.
    #[test]
    fn a_courtyard_polygon_with_a_point_inserted_matches_by_its_longest_common_run() {
        let old = polygon(&[(0.0, 0.0), (4.0, 0.0), (4.0, 1.0), (4.0, 3.0), (0.0, 3.0), (0.0, 1.0)]);
        let inserted = polygon(&[(0.0, 0.0), (2.0, -0.5), (4.0, 0.0), (4.0, 1.0), (4.0, 3.0), (0.0, 3.0), (0.0, 1.0)]);
        let moved = polygon(&[(0.0, 0.0), (4.5, 0.0), (4.5, 1.0), (4.0, 3.0), (0.0, 3.0), (0.0, 1.0)]);
        assert_eq!(match_courtyard_shapes(std::slice::from_ref(&old), &[inserted.clone(), moved.clone()]), vec![(0, 0)]);
        assert_eq!(match_courtyard_shapes(std::slice::from_ref(&old), &[moved, inserted]), vec![(0, 1)]);
    }

    /// `EDA_SHAPE::Similarity` compares an arc's `m_start`, `m_end` and `m_arcCenter` as KiCad's reader makes them (`SetArcGeometry`: one winding, the ends swapped
    /// for an arc written the other way round): the same arc written from its other end scores 1, an arc from the same start through the same mid to another end 0.9^2
    /// (its end and its centre differ) -- the old courtyard's uuid goes to the first.
    #[test]
    fn a_courtyard_arc_written_from_its_other_end_is_the_same_arc() {
        let old = arc((-1.0, 0.0), (0.0, -1.0), (1.0, 0.0));
        let reversed = arc((1.0, 0.0), (0.0, -1.0), (-1.0, 0.0));
        let other_end = arc((-1.0, 0.0), (0.0, -1.0), (2.0, 0.0));
        assert_eq!(match_courtyard_shapes(std::slice::from_ref(&old), &[other_end, reversed]), vec![(0, 1)]);
    }

    /// The scores themselves: a polygon with a point inserted 0.9^5, with two points moved 0.9^8, moved as a whole 0.9^2 (only its first step differs); an arc
    /// written from its other end 1, the other half of its circle between the same ends 0.9^2 (KiCad swaps its ends: the same centre, the ends the other way round), an
    /// arc to another end 0.9^2; another layer, width, style or fill 0.9 each; another kind of shape 0.
    #[test]
    fn courtyard_shape_similarity_is_kicads() {
        let old = polygon(&[(0.0, 0.0), (4.0, 0.0), (4.0, 1.0), (4.0, 3.0), (0.0, 3.0), (0.0, 1.0)]);
        let near = |s: f64, want: f64| (s - want).abs() < 1e-12;
        assert!(near(courtyard_shape_similarity(&old, &polygon(&[(0.0, 0.0), (2.0, -0.5), (4.0, 0.0), (4.0, 1.0), (4.0, 3.0), (0.0, 3.0), (0.0, 1.0)])), 0.9f64.powi(5)));
        assert!(near(courtyard_shape_similarity(&old, &polygon(&[(0.0, 0.0), (4.5, 0.0), (4.5, 1.0), (4.0, 3.0), (0.0, 3.0), (0.0, 1.0)])), 0.9f64.powi(8)));
        assert!(near(courtyard_shape_similarity(&old, &polygon(&[(1.0, 0.0), (5.0, 0.0), (5.0, 1.0), (5.0, 3.0), (1.0, 3.0), (1.0, 1.0)])), 0.81));
        assert_eq!(courtyard_shape_similarity(&old, &old), 1.0);
        let a = arc((-1.0, 0.0), (0.0, -1.0), (1.0, 0.0));
        assert_eq!(courtyard_shape_similarity(&a, &arc((1.0, 0.0), (0.0, -1.0), (-1.0, 0.0))), 1.0);
        assert!(near(courtyard_shape_similarity(&a, &arc((-1.0, 0.0), (0.0, 1.0), (1.0, 0.0))), 0.81));
        assert!(near(courtyard_shape_similarity(&a, &arc((-1.0, 0.0), (0.0, -1.0), (2.0, 0.0))), 0.81));
        assert_eq!(courtyard_shape_similarity(&a, &old), 0.0);
        let mut other = old.clone();
        if let eda_model::ir::Shape::Polygon { layer, stroke_width, filled, .. } = &mut other.shape {
            *layer = "B.CrtYd".into();
            *stroke_width = mm(0.1);
            *filled = true;
        }
        other.style = eda_model::fp_art::LineStyle::Dash;
        assert!(near(courtyard_shape_similarity(&old, &other), 0.9f64.powi(4)));
    }
}
