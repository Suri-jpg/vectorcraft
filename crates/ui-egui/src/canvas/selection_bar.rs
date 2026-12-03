//! Floating contextual action pill for active canvas selections on touch tablets.
//!
//! Appears cleanly above (or below, near top edges) selected artwork when using touch/tablet mode
//! so common mobile actions (Copy, Cut, Paste, Duplicate, Group/Ungroup, Lock, Delete, and the
//! full context menu `...`) are one tap away without requiring a mouse right-click or keyboard.

use craft::ui::canvas::CanvasSpace;
use egui::{Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, vec2};
use serde_json::json;
use vectorcraft_doc::NodeKind;
use vectorcraft_geom::Point;

use super::VectorcraftApp;
use crate::theme::Brightness;

const CHIP_HEIGHT: f32 = 38.0;
const EDGE_MARGIN: f32 = 12.0;
const BOTTOM_HUD_CLEARANCE: f32 = 76.0;
const ANCHOR_GAP: f32 = 14.0;

#[derive(Clone, Copy)]
enum ActionCmd {
    Run(&'static str),
    Duplicate,
    OpenContextMenu,
}

struct SelectionFlags {
    can_group: bool,
    can_ungroup: bool,
}

struct BarColors {
    bg: Color32,
    border: Color32,
    chip_idle: Color32,
    chip_hover: Color32,
    chip_border: Color32,
    text: Color32,
    danger_bg: Color32,
    danger_border: Color32,
    danger_text: Color32,
    divider: Color32,
}

fn bar_colors(app: &VectorcraftApp) -> BarColors {
    let dark = matches!(app.ui.brightness, Brightness::Dark | Brightness::MediumDark);
    if dark {
        BarColors {
            bg: Color32::from_rgba_unmultiplied(26, 28, 34, 244),
            border: Color32::from_white_alpha(24),
            chip_idle: Color32::from_rgba_unmultiplied(42, 46, 54, 224),
            chip_hover: Color32::from_rgba_unmultiplied(58, 63, 74, 236),
            chip_border: Color32::from_white_alpha(20),
            text: Color32::from_rgb(241, 243, 247),
            danger_bg: Color32::from_rgba_unmultiplied(127, 29, 29, 170),
            danger_border: Color32::from_rgba_unmultiplied(248, 113, 113, 110),
            danger_text: Color32::from_rgb(254, 202, 202),
            divider: Color32::from_white_alpha(26),
        }
    } else {
        BarColors {
            bg: Color32::from_rgba_unmultiplied(251, 251, 253, 246),
            border: Color32::from_black_alpha(24),
            chip_idle: Color32::from_rgba_unmultiplied(236, 238, 244, 238),
            chip_hover: Color32::from_rgba_unmultiplied(222, 226, 235, 244),
            chip_border: Color32::from_black_alpha(20),
            text: Color32::from_rgb(22, 24, 30),
            danger_bg: Color32::from_rgba_unmultiplied(254, 226, 226, 235),
            danger_border: Color32::from_rgba_unmultiplied(220, 38, 38, 95),
            danger_text: Color32::from_rgb(185, 28, 28),
            divider: Color32::from_black_alpha(24),
        }
    }
}

/// Show the floating contextual selection pill when artwork is selected in touch/tablet mode.
pub(crate) fn show(app: &mut VectorcraftApp, ui: &mut Ui, space: &CanvasSpace, dragging_canvas: bool) {
    let touch_active = cfg!(target_os = "android") || app.ui.touch_mods.visible;
    if !touch_active || dragging_canvas || app.ui.context_menu_at.is_some() {
        return;
    }
    let Some(flags) = selection_flags(app) else {
        return;
    };

    let sel_rect = selection_screen_rect(app, space);
    let est_size = estimated_bar_size(&flags);
    let at = place_bar_origin(space.view.rect, sel_rect, est_size);
    let colors = bar_colors(app);
    let mut action: Option<(ActionCmd, Pos2)> = None;

    egui::Area::new(egui::Id::unique("vectorcraft_selection_bar"))
        .order(egui::Order::Foreground)
        .fixed_pos(at)
        .show(ui.ctx(), |ui| {
            let inner = egui::Frame::new()
                .fill(colors.bg)
                .stroke(Stroke::new(1.0, colors.border))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .shadow(egui::Shadow {
                    offset: [0, 6],
                    blur: 20,
                    spread: 0,
                    color: Color32::from_black_alpha(56),
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        action = draw_chips(ui, &flags, &colors, action);
                    });
                });
            let _ = inner;
        });

    if let Some((cmd, anchor)) = action {
        execute_action(app, cmd, anchor);
    }
}

fn selection_flags(app: &VectorcraftApp) -> Option<SelectionFlags> {
    let st = app.session.active()?;
    if st.selection.objects.is_empty() {
        return None;
    }
    let count = st.selection.objects.len();
    let can_ungroup = st
        .selection
        .objects
        .iter()
        .filter_map(|id| st.doc.node(*id))
        .any(|node| matches!(node.kind, NodeKind::Group { clip: false, .. }));
    Some(SelectionFlags { can_group: count >= 2, can_ungroup })
}

fn selection_screen_rect(app: &mut VectorcraftApp, space: &CanvasSpace) -> Option<Rect> {
    let bounds = app.selection_bounds()?;
    let corners = [
        bounds.origin(),
        Point::new(bounds.x1, bounds.y0),
        Point::new(bounds.x1, bounds.y1),
        Point::new(bounds.x0, bounds.y1),
    ]
    .map(|p| space.view.to_screen(p));
    let rect = Rect::from_points(&corners).intersect(space.view.rect);
    (!rect.is_negative()).then_some(rect)
}

fn estimated_bar_size(flags: &SelectionFlags) -> Vec2 {
    let mut width = 340.0;
    if flags.can_group {
        width += 66.0;
    }
    if flags.can_ungroup {
        width += 78.0;
    }
    vec2(width, CHIP_HEIGHT + 12.0)
}

/// Place the bar centered horizontally over `sel_rect` above its top edge (flipping below near
/// the top of `view_rect`), clamped clear of screen edges and the bottom Touch Modifier HUD.
pub(crate) fn place_bar_origin(view_rect: Rect, sel_rect: Option<Rect>, bar_size: Vec2) -> Pos2 {
    let anchor = sel_rect.unwrap_or_else(|| Rect::from_center_size(view_rect.center(), Vec2::ZERO));
    let desired_x = anchor.center().x - bar_size.x * 0.5;
    let above_y = anchor.top() - bar_size.y - ANCHOR_GAP;
    let below_y = anchor.bottom() + ANCHOR_GAP;
    let desired_y = if above_y >= view_rect.top() + EDGE_MARGIN { above_y } else { below_y };

    let min_x = view_rect.left() + EDGE_MARGIN;
    let max_x = (view_rect.right() - bar_size.x - EDGE_MARGIN).max(min_x);
    let min_y = view_rect.top() + EDGE_MARGIN;
    let max_y = (view_rect.bottom() - bar_size.y - BOTTOM_HUD_CLEARANCE).max(min_y);

    Pos2::new(desired_x.clamp(min_x, max_x), desired_y.clamp(min_y, max_y))
}

fn draw_chips(
    ui: &mut Ui,
    flags: &SelectionFlags,
    colors: &BarColors,
    mut picked: Option<(ActionCmd, Pos2)>,
) -> Option<(ActionCmd, Pos2)> {
    for (label, width, cmd) in [
        ("Copy", 54.0, ActionCmd::Run("edit.copy")),
        ("Cut", 46.0, ActionCmd::Run("edit.cut")),
        ("Paste", 56.0, ActionCmd::Run("edit.paste")),
        ("Dup", 46.0, ActionCmd::Duplicate),
    ] {
        if let Some(pos) = draw_chip(ui, label, width, colors, false) {
            picked = Some((cmd, pos));
        }
    }

    draw_divider(ui, colors);

    if flags.can_group
        && let Some(pos) = draw_chip(ui, "Group", 60.0, colors, false)
    {
        picked = Some((ActionCmd::Run("object.group"), pos));
    }
    if flags.can_ungroup
        && let Some(pos) = draw_chip(ui, "Ungroup", 72.0, colors, false)
    {
        picked = Some((ActionCmd::Run("object.ungroup"), pos));
    }
    if let Some(pos) = draw_chip(ui, "Lock", 50.0, colors, false) {
        picked = Some((ActionCmd::Run("object.lock"), pos));
    }

    draw_divider(ui, colors);

    if let Some(pos) = draw_chip(ui, "Delete", 62.0, colors, true) {
        picked = Some((ActionCmd::Run("edit.clear"), pos));
    }
    if let Some(pos) = draw_chip(ui, "...", 40.0, colors, false) {
        picked = Some((ActionCmd::OpenContextMenu, pos));
    }
    picked
}

fn draw_chip(ui: &mut Ui, label: &str, width: f32, colors: &BarColors, danger: bool) -> Option<Pos2> {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, CHIP_HEIGHT), Sense::click());
    let (bg, border, text) = if danger {
        (colors.danger_bg, colors.danger_border, colors.danger_text)
    } else if resp.is_pointer_button_down_on() || resp.hovered() {
        (colors.chip_hover, colors.chip_border, colors.text)
    } else {
        (colors.chip_idle, colors.chip_border, colors.text)
    };
    let painter = ui.painter();
    painter.rect(rect, CornerRadius::same(9), bg, Stroke::new(1.0, border), StrokeKind::Inside);
    painter.text(rect.center(), egui::Align2::CENTER_CENTER, label, FontId::proportional(11.0), text);
    resp.clicked().then(|| Pos2::new(rect.center().x, rect.bottom() + 6.0))
}

fn draw_divider(ui: &mut Ui, colors: &BarColors) {
    let (rect, _) = ui.allocate_exact_size(vec2(5.0, CHIP_HEIGHT), Sense::hover());
    let x = rect.center().x;
    ui.painter().line_segment(
        [Pos2::new(x, rect.top() + 8.0), Pos2::new(x, rect.bottom() - 8.0)],
        Stroke::new(1.0, colors.divider),
    );
}

fn execute_action(app: &mut VectorcraftApp, cmd: ActionCmd, menu_anchor: Pos2) {
    match cmd {
        ActionCmd::Run(id) => {
            let _ = app.run(id, json!({}));
            app.flush_clipboard_out();
        }
        ActionCmd::Duplicate => {
            let _ = app.run("edit.copy", json!({}));
            let _ = app.run("edit.pasteInPlace", json!({}));
            app.flush_clipboard_out();
        }
        ActionCmd::OpenContextMenu => {
            app.ui.context_menu_at = Some(menu_anchor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_above_or_flips_below_within_safe_bounds() {
        let view = Rect::from_min_size(Pos2::new(0.0, 0.0), vec2(1280.0, 800.0));
        let bar = vec2(420.0, 50.0);

        let mid_sel = Rect::from_min_size(Pos2::new(500.0, 350.0), vec2(120.0, 80.0));
        let above = place_bar_origin(view, Some(mid_sel), bar);
        assert!(above.y < mid_sel.top());
        assert!(above.y >= view.top() + EDGE_MARGIN);

        let top_sel = Rect::from_min_size(Pos2::new(500.0, 10.0), vec2(120.0, 50.0));
        let flipped = place_bar_origin(view, Some(top_sel), bar);
        assert!(flipped.y >= top_sel.bottom());

        let low_sel = Rect::from_min_size(Pos2::new(1150.0, 790.0), vec2(100.0, 40.0));
        let clamped = place_bar_origin(view, Some(low_sel), bar);
        assert!(clamped.x + bar.x <= view.right() - EDGE_MARGIN + 0.01);
        assert!(clamped.y + bar.y <= view.bottom() - BOTTOM_HUD_CLEARANCE + 0.01);
    }
}
