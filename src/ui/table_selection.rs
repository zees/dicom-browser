/// Background colour used to paint selected cells when the widget does not
/// handle highlighting internally (e.g. via `selectable_label`).
pub const SELECTION_BG: egui::Color32 = egui::Color32::from_rgba_premultiplied(100, 150, 255, 60);

/// Returns `true` when `(row, col)` falls inside the bounding rectangle
/// defined by `anchor` and `cursor`.  Direction-independent: works regardless
/// of which corner the user started from.
pub fn in_selection(
    anchor: Option<(usize, usize)>,
    cursor: Option<(usize, usize)>,
    row: usize,
    col: usize,
) -> bool {
    match (anchor, cursor) {
        (Some((ar, ac)), Some((cr, cc))) => {
            row >= ar.min(cr) && row <= ar.max(cr) && col >= ac.min(cc) && col <= ac.max(cc)
        }
        _ => false,
    }
}

/// Updates selection state for one table cell using the raw pointer position.
///
/// Using `resp.rect` + `ctx.pointer_latest_pos()` is more reliable than
/// `resp.hovered()` during drag-selection because egui can "capture" the
/// pointer to the widget where the drag started, which prevents hover from
/// firing on the cells the pointer subsequently crosses.
#[allow(clippy::too_many_arguments)]
pub fn handle_cell(
    resp: &egui::Response,
    ui: &egui::Ui,
    row: usize,
    col: usize,
    prev_drag_active: bool,
    prev_anchor: Option<(usize, usize)>,
    new_anchor: &mut Option<(usize, usize)>,
    new_cursor: &mut Option<(usize, usize)>,
    new_drag_active: &mut bool,
) {
    let ctx = ui.ctx();
    let pointer = ctx.pointer_latest_pos();
    // `interact_rect` is the cell clipped to its scroll area: rows scrolled out
    // of view still have a `rect`, lying under whatever is drawn there (e.g. the
    // attribute viewer's ROI/beam panel), and must not react to the pointer.
    let is_over = pointer
        .map(|p| resp.interact_rect.contains(p))
        .unwrap_or(false);

    // Ignore the pointer when another layer (e.g. a dialog window opened on top
    // of this table) covers the cell at the pointer position. Without this the
    // raw-pointer hit test below would let clicks inside an overlapping window
    // bleed through and select the cells underneath it.
    let on_top = pointer
        .and_then(|p| ctx.layer_id_at(p))
        .map(|layer| layer == ui.layer_id())
        .unwrap_or(false);

    if !is_over || !on_top {
        return;
    }

    let cell = Some((row, col));

    // Button just pressed over this cell → start a new selection (or extend
    // with Shift).
    //
    // Unless the press started dragging some other widget: a panel or column
    // resize handle whose grab area overlaps this cell owns the gesture.
    let foreign_drag = ctx.dragged_id().is_some_and(|id| id != resp.id);
    if !foreign_drag && ctx.input(|i| i.pointer.primary_pressed()) {
        if ctx.input(|i| i.modifiers.shift) && prev_anchor.is_some() {
            *new_cursor = cell;
        } else {
            *new_anchor = cell;
            *new_cursor = cell;
        }
        *new_drag_active = true;
    }

    // Button held and pointer has moved onto this cell → extend selection.
    // Use the *previous* frame's drag_active so the selection doesn't jump
    // forward before the first frame is committed.
    if prev_drag_active && ctx.input(|i| i.pointer.primary_down()) {
        *new_cursor = cell;
    }
}
