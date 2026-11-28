//! Keeping `placement.outline` the summary of the board's Edge.Cuts shapes when they are the outline
//! ([`eda_model::ir::DrawingsSection::outline_is_shapes`]).
//!
//! The shapes are what the writer emits and what every consumer that wants the real outline reads; `placement.outline` is the ring that stands for
//! them in the places that only know a polygon -- the placement gate's bounding box, the canvas fit, an interchange file. Any command that adds, edits,
//! moves or deletes a shape on Edge.Cuts changes the outline, and so does a command that moves, turns or flips a footprint with Edge.Cuts of its own or changes a
//! rectangle's corner radius, so [`Board::apply`](crate::Board::apply) refreshes the summary after it (`BuildBoardPolygonOutlines` with the footprint pass).
//! A board whose outline is its polygon has nothing to refresh.
//!
//! A board with no outline polygon at all (File > New Project) takes its Edge.Cuts shapes as the outline as soon as it has one
//! ([`adopt_shapes_if_no_polygon`]): KiCad has no outline polygon, it always builds the outline from the Edge.Cuts items
//! (`BOARD::GetBoardPolygonOutlines` -> `BuildBoardPolygonOutlines`, pcbnew/board.cpp, pcbnew/convert_shape_list_to_polygon.cpp).

use eda_model::ir::{Design, Shape};
use eda_model::outline::{edge_cuts_outline_shapes, has_edge_cuts_shapes, outline_is_shapes};
use eda_model::ConstraintModel;

/// Everything the outline is built from: the board's Edge.Cuts (a rounded rectangle as its polygon) and the footprints' own, on the board.
fn edges(design: &Design, model: &ConstraintModel) -> Vec<Shape> {
    let mut all = edge_cuts_outline_shapes(design);
    all.extend(eda_drc::outline::footprint_edge_cuts_shapes(design, model));
    all
}

/// The Edge.Cuts before a command, or `None` for a board with no summary to keep.
pub(crate) fn snapshot(design: &Design, model: &ConstraintModel) -> Option<Vec<Shape>> {
    outline_is_shapes(design).then(|| edges(design, model))
}

/// Re-derive the summary when the command changed the Edge.Cuts.
pub(crate) fn refresh_if_changed(design: &mut Design, model: &ConstraintModel, before: Option<Vec<Shape>>) {
    if let Some(before) = before {
        if edges(design, model) != before {
            eda_drc::outline::refresh_outline_summary(design, Some(model));
        }
    }
}

/// A board whose outline polygon is empty and that has shapes on Edge.Cuts: those shapes become the outline
/// ([`eda_model::ir::DrawingsSection::outline_is_shapes`] on, and the summary derived), as `import_graphics` with `replace_outline` does. KiCad always
/// builds the outline from the Edge.Cuts items (`BuildBoardPolygonOutlines`), so the first rectangle drawn on Edge.Cuts of a new board is its outline.
/// A board with a polygon keeps it, and its Edge.Cuts shapes stay what they were (cutouts, or items beside it). `true` when it switched.
pub(crate) fn adopt_shapes_if_no_polygon(design: &mut Design, model: &ConstraintModel) -> bool {
    if outline_is_shapes(design) || !has_edge_cuts_shapes(design) || design.placement.as_ref().is_some_and(|p| !p.outline.is_empty()) {
        return false;
    }
    if let Some(d) = design.drawings.as_mut() {
        d.outline_is_shapes = true;
    }
    eda_drc::outline::refresh_outline_summary(design, Some(model));
    true
}
