//! Dockable, lockable on-screen touch modifier bar and radial quick-menu for VectorCraft tablet.
//!
//! - Automatically hides and clears virtual modifiers as soon as an external hardware keyboard is
//!   detected, releasing 100% of the viewport back to the canvas.
//! - Docks natively as an `egui` edge panel (`Bottom`, `Left`, `Right`, `Top`) or floats freely
//!   (`Floating`), with a lock toggle so it behaves like a permanent panel of the app.
//! - Persists dock edge, lock state, collapsed state, and floating origin to `touch_modifiers.cfg`.
//! - Includes a Procreate-style radial quick-menu triggered by a 4-finger tap or the `MENU` button.

use std::f32::consts::TAU;
use std::path::Path;
use std::time::{Duration, Instant};

use egui::{Align2, Color32, CornerRadius, Event, FontId, Key, Modifiers, Order, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

const LATCH_TAP_MAX: Duration = Duration::from_millis(260);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TouchDockMode {
    #[default]
    Bottom,
    Left,
    Right,
    Top,
    Floating,
}

impl TouchDockMode {
    pub fn next(self) -> Self {
        match self {
            Self::Bottom => Self::Left,
            Self::Left => Self::Right,
            Self::Right => Self::Top,
            Self::Top => Self::Floating,
            Self::Floating => Self::Bottom,
        }
    }

    pub fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Floating => "floating",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "left" => Self::Left,
            "right" => Self::Right,
            "top" => Self::Top,
            "floating" => Self::Floating,
            _ => Self::Bottom,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModSlot {
    #[default]
    Off,
    Held,
    Latched,
}

impl ModSlot {
    pub fn active(self) -> bool {
        !matches!(self, Self::Off)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuedAction {
    Undo,
    Redo,
    Escape,
    SpaceToggle,
    SelectTool,
    DirectSelectTool,
    PenTool,
    GroupSelection,
    FitArtboard,
    DeleteSelection,
}

#[derive(Clone, Debug)]
pub struct TouchModifiersState {
    pub visible: bool,
    pub dock_mode: TouchDockMode,
    pub locked: bool,
    pub hardware_keyboard_connected: bool,
    pub compact: bool,
    pub radial_open: bool,
    pub radial_pos: Option<Pos2>,
    pub shift: ModSlot,
    pub alt: ModSlot,
    pub ctrl: ModSlot,
    pub space_held: bool,
    pub queued_actions: Vec<QueuedAction>,
    pub haptic_requests: Vec<i32>,
    pub font_folder_requested: bool,
    pub link_action_requested: Option<i32>,
    pub link_menu_open: bool,
    pub origin: Option<Pos2>,
    pub collapsed: bool,
    pub dirty: bool,
    shift_down_at: Option<Instant>,
    alt_down_at: Option<Instant>,
    ctrl_down_at: Option<Instant>,
    was_virtual_mods: Modifiers,
}

impl Default for TouchModifiersState {
    fn default() -> Self {
        Self {
            visible: true,
            dock_mode: TouchDockMode::Bottom,
            locked: false,
            hardware_keyboard_connected: false,
            compact: false,
            radial_open: false,
            radial_pos: None,
            shift: ModSlot::Off,
            alt: ModSlot::Off,
            ctrl: ModSlot::Off,
            space_held: false,
            queued_actions: Vec::new(),
            haptic_requests: Vec::new(),
            font_folder_requested: false,
            link_action_requested: None,
            link_menu_open: false,
            origin: None,
            collapsed: false,
            dirty: false,
            shift_down_at: None,
            alt_down_at: None,
            ctrl_down_at: None,
            was_virtual_mods: Modifiers::NONE,
        }
    }
}

impl TouchModifiersState {
    pub fn is_shown(&self) -> bool {
        self.visible && !self.hardware_keyboard_connected
    }

    pub fn set_hardware_keyboard(&mut self, connected: bool) {
        if connected && !self.hardware_keyboard_connected {
            self.clear_all();
        }
        self.hardware_keyboard_connected = connected;
    }

    pub fn toggle_radial(&mut self, pos: Pos2) {
        if self.radial_open {
            self.radial_open = false;
        } else {
            self.radial_open = true;
            self.radial_pos = Some(pos);
            self.haptic_requests.push(2);
        }
    }

    pub fn take_haptics(&mut self) -> Vec<i32> {
        std::mem::take(&mut self.haptic_requests)
    }

    pub fn cycle_dock_mode(&mut self) {
        if !self.locked {
            self.dock_mode = self.dock_mode.next();
            self.dirty = true;
            self.haptic_requests.push(0);
        }
    }

    pub fn save_prefs(&mut self, path: &Path) {
        let mut out = format!(
            "dock={}\nlocked={}\ncollapsed={}\n",
            self.dock_mode.as_str(),
            self.locked,
            self.collapsed,
        );
        if let Some(p) = self.origin {
            out.push_str(&format!("origin_x={:.1}\norigin_y={:.1}\n", p.x, p.y));
        }
        if std::fs::write(path, out).is_ok() {
            self.dirty = false;
        }
    }

    pub fn load_prefs(&mut self, path: &Path) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let mut ox: Option<f32> = None;
        let mut oy: Option<f32> = None;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k.trim() {
                "dock" => self.dock_mode = TouchDockMode::parse(v),
                "locked" => self.locked = v.trim() == "true",
                "collapsed" => self.collapsed = v.trim() == "true",
                "origin_x" => ox = v.trim().parse().ok(),
                "origin_y" => oy = v.trim().parse().ok(),
                _ => {}
            }
        }
        if let (Some(x), Some(y)) = (ox, oy) {
            self.origin = Some(pos2(x, y));
        }
        self.dirty = false;
    }

    pub fn clear_all(&mut self) {
        self.shift = ModSlot::Off;
        self.alt = ModSlot::Off;
        self.ctrl = ModSlot::Off;
        self.space_held = false;
        self.shift_down_at = None;
        self.alt_down_at = None;
        self.ctrl_down_at = None;
    }

    pub fn active_modifiers(&self) -> Modifiers {
        if !self.is_shown() {
            return Modifiers::NONE;
        }
        Modifiers {
            alt: self.alt.active(),
            ctrl: self.ctrl.active(),
            shift: self.shift.active(),
            mac_cmd: self.ctrl.active(),
            command: self.ctrl.active(),
        }
    }

    pub fn apply_to_raw_input(&mut self, raw: &mut egui::RawInput) {
        let mods = self.active_modifiers();
        if !self.is_shown() {
            if self.was_virtual_mods != Modifiers::NONE {
                raw.events.push(Event::ModifiersChanged(Modifiers::NONE));
                self.was_virtual_mods = Modifiers::NONE;
            }
            self.drain_queued_actions(raw);
            return;
        }
        let mut saw_mod_event = false;
        if mods.any() {
            for ev in &mut raw.events {
                match ev {
                    Event::ModifiersChanged(m) => {
                        m.alt |= mods.alt;
                        m.ctrl |= mods.ctrl;
                        m.shift |= mods.shift;
                        m.mac_cmd |= mods.mac_cmd;
                        m.command |= mods.command;
                        saw_mod_event = true;
                    }
                    Event::PointerButton { modifiers, .. }
                    | Event::Key { modifiers, .. }
                    | Event::MouseWheel { modifiers, .. } => {
                        modifiers.alt |= mods.alt;
                        modifiers.ctrl |= mods.ctrl;
                        modifiers.shift |= mods.shift;
                        modifiers.mac_cmd |= mods.mac_cmd;
                        modifiers.command |= mods.command;
                    }
                    _ => {}
                }
            }
        }
        if !saw_mod_event && mods != self.was_virtual_mods {
            raw.events.push(Event::ModifiersChanged(mods));
        }
        self.was_virtual_mods = mods;
        if self.space_held {
            raw.events.push(Event::Key {
                key: Key::Space,
                physical_key: Some(Key::Space),
                pressed: true,
                repeat: true,
                modifiers: mods,
            });
        }
        self.drain_queued_actions(raw);
    }

    fn drain_queued_actions(&mut self, raw: &mut egui::RawInput) {
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let ctrl_shift = Modifiers { ctrl: true, command: true, shift: true, ..Modifiers::NONE };
        for action in self.queued_actions.drain(..) {
            let (key, modifiers) = match action {
                QueuedAction::Undo => (Key::Z, ctrl),
                QueuedAction::Redo => (Key::Z, ctrl_shift),
                QueuedAction::Escape => (Key::Escape, Modifiers::NONE),
                QueuedAction::SpaceToggle => (Key::Space, Modifiers::NONE),
                QueuedAction::SelectTool => (Key::V, Modifiers::NONE),
                QueuedAction::DirectSelectTool => (Key::A, Modifiers::NONE),
                QueuedAction::PenTool => (Key::P, Modifiers::NONE),
                QueuedAction::GroupSelection => (Key::G, ctrl),
                QueuedAction::FitArtboard => (Key::Num0, ctrl),
                QueuedAction::DeleteSelection => (Key::Delete, Modifiers::NONE),
            };
            raw.events.push(Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers });
            raw.events.push(Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers });
        }
    }

    pub fn update_slot(slot: &mut ModSlot, down_at: &mut Option<Instant>, pressed: bool, now: Instant) -> bool {
        let prev = *slot;
        if pressed {
            if down_at.is_none() {
                *down_at = Some(now);
                if *slot == ModSlot::Off {
                    *slot = ModSlot::Held;
                }
            }
        } else if let Some(started) = down_at.take() {
            let quick_tap = now.saturating_duration_since(started) <= LATCH_TAP_MAX;
            *slot = match (*slot, quick_tap) {
                (ModSlot::Latched, true) => ModSlot::Off,
                (ModSlot::Held, true) => ModSlot::Latched,
                (ModSlot::Held, false) => ModSlot::Off,
                (other, _) => other,
            };
        }
        *slot != prev && matches!(*slot, ModSlot::Latched | ModSlot::Off)
    }

    /// Reserve and draw the modifier bar when docked to a screen edge (`Bottom`, `Left`, `Right`, `Top`).
    /// Returns the remaining rect for the main app UI.
    pub fn show_docked(&mut self, ui: &mut Ui, body: Rect) -> Rect {
        if !self.is_shown() || self.dock_mode == TouchDockMode::Floating {
            return body;
        }
        let pal = Palette::from_ui(ui);
        let center = ui.ctx().content_rect().center();
        let (bar_rect, remaining, border_line) = match self.dock_mode {
            TouchDockMode::Bottom => {
                let h = if self.collapsed { 26.0 } else { 42.0 };
                let bar = Rect::from_min_max(pos2(body.min.x, (body.max.y - h).max(body.min.y)), body.max);
                let rem = Rect::from_min_max(body.min, pos2(body.max.x, (bar.min.y - 1.0).max(body.min.y)));
                (bar, rem, [pos2(bar.min.x, bar.min.y), pos2(bar.max.x, bar.min.y)])
            }
            TouchDockMode::Top => {
                let h = if self.collapsed { 26.0 } else { 42.0 };
                let bar = Rect::from_min_max(body.min, pos2(body.max.x, (body.min.y + h).min(body.max.y)));
                let rem = Rect::from_min_max(pos2(body.min.x, (bar.max.y + 1.0).min(body.max.y)), body.max);
                (bar, rem, [pos2(bar.min.x, bar.max.y), pos2(bar.max.x, bar.max.y)])
            }
            TouchDockMode::Left => {
                let w = if self.collapsed { 26.0 } else { 62.0 };
                let bar = Rect::from_min_max(body.min, pos2((body.min.x + w).min(body.max.x), body.max.y));
                let rem = Rect::from_min_max(pos2((bar.max.x + 1.0).min(body.max.x), body.min.y), body.max);
                (bar, rem, [pos2(bar.max.x, bar.min.y), pos2(bar.max.x, bar.max.y)])
            }
            TouchDockMode::Right => {
                let w = if self.collapsed { 26.0 } else { 62.0 };
                let bar = Rect::from_min_max(pos2((body.max.x - w).max(body.min.x), body.min.y), body.max);
                let rem = Rect::from_min_max(body.min, pos2((bar.min.x - 1.0).max(body.min.x), body.max.y));
                (bar, rem, [pos2(bar.min.x, bar.min.y), pos2(bar.min.x, bar.max.y)])
            }
            TouchDockMode::Floating => return body,
        };
        let p = ui.painter();
        p.rect_filled(bar_rect, 0.0, pal.panel_bg);
        p.line_segment(border_line, Stroke::new(1.0, pal.separator));
        let inner = bar_rect.shrink2(vec2(6.0, 4.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt("vc_touch_modifiers_docked"));
        draw_controls(self, &mut child, &pal, self.dock_mode.is_vertical(), center);
        remaining
    }

    /// Show floating bar (when `Floating`) and radial quick-menu (when open).
    pub fn show_overlay(&mut self, ctx: &egui::Context, visuals: &egui::Visuals) {
        let pal = Palette::from_visuals(visuals);
        let screen = ctx.content_rect();
        let link_anim = ctx.animate_bool_with_time(egui::Id::unique("craft-link-popover-anim"), self.link_menu_open, 0.16);
        if self.link_menu_open || link_anim > 0.01 {
            show_craft_link_popover(self, ctx, screen, link_anim);
        }
        let radial_anim = ctx.animate_bool_with_time(egui::Id::unique("radial-menu-anim"), self.radial_open, 0.16);
        if self.radial_open || radial_anim > 0.01 {
            show_radial_menu(self, ctx, &pal, screen, radial_anim);
        }
        if !self.is_shown() || self.dock_mode != TouchDockMode::Floating {
            return;
        }
        let default_pos = pos2(screen.min.x + 16.0, (screen.max.y - 76.0).max(screen.min.y + 48.0));
        let origin = self.origin.unwrap_or(default_pos);
        let clamped = pos2(
            origin.x.clamp(screen.min.x + 6.0, (screen.max.x - 80.0).max(screen.min.x + 6.0)),
            origin.y.clamp(screen.min.y + 32.0, (screen.max.y - 46.0).max(screen.min.y + 32.0)),
        );
        self.origin = Some(clamped);

        egui::Area::new(egui::Id::unique("vc_touch_modifiers_float"))
            .order(Order::Foreground)
            .fixed_pos(clamped)
            .interactable(true)
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(pal.panel_bg.r(), pal.panel_bg.g(), pal.panel_bg.b(), 238))
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(10))
                    .shadow(egui::Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(96) })
                    .inner_margin(egui::Margin::symmetric(8, 6));
                frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = vec2(5.0, 0.0);
                        let grip_sense = if self.locked { Sense::click() } else { Sense::click_and_drag() };
                        let (grip_rect, grip) = ui.allocate_exact_size(vec2(16.0, 32.0), grip_sense);
                        paint_grip(ui, grip_rect, if self.locked { pal.accent } else { pal.text_dim });
                        if !self.locked && grip.dragged() {
                            let cur = self.origin.unwrap_or(clamped);
                            self.origin = Some(cur + grip.drag_delta());
                            self.dirty = true;
                        }
                        if grip.double_clicked() {
                            self.collapsed = !self.collapsed;
                            self.dirty = true;
                        }
                        draw_controls(self, ui, &pal, false, screen.center());
                    });
                });
            });
    }
}

struct Palette {
    panel_bg: Color32,
    header_bg: Color32,
    hover: Color32,
    border: Color32,
    separator: Color32,
    accent: Color32,
    accent_hover: Color32,
    text: Color32,
    text_dim: Color32,
}

impl Palette {
    fn from_visuals(v: &egui::Visuals) -> Self {
        let dark = v.dark_mode;
        Self {
            panel_bg: v.panel_fill,
            header_bg: v.widgets.inactive.weak_bg_fill,
            hover: v.widgets.hovered.weak_bg_fill,
            border: v.widgets.inactive.bg_stroke.color,
            separator: v.widgets.noninteractive.bg_stroke.color,
            accent: v.selection.bg_fill,
            accent_hover: v.hyperlink_color,
            text: v.text_color(),
            text_dim: if dark { Color32::from_gray(165) } else { Color32::from_gray(100) },
        }
    }

    fn from_ui(ui: &Ui) -> Self {
        Self::from_visuals(ui.visuals())
    }
}

fn show_radial_menu(state: &mut TouchModifiersState, ctx: &egui::Context, pal: &Palette, screen: Rect, anim: f32) {
    const ITEMS: [(&str, QueuedAction); 8] = [
        ("SELECT", QueuedAction::SelectTool),
        ("PEN", QueuedAction::PenTool),
        ("DIRECT", QueuedAction::DirectSelectTool),
        ("GROUP", QueuedAction::GroupSelection),
        ("FIT", QueuedAction::FitArtboard),
        ("DEL", QueuedAction::DeleteSelection),
        ("UNDO", QueuedAction::Undo),
        ("REDO", QueuedAction::Redo),
    ];
    let scale = 0.95 + 0.05 * anim.clamp(0.0, 1.0);
    let outer_r = 104.0_f32 * scale;
    let inner_r = 28.0_f32 * scale;
    let raw_center = state.radial_pos.unwrap_or_else(|| screen.center());
    let center = pos2(
        raw_center.x.clamp(screen.min.x + outer_r + 12.0, (screen.max.x - outer_r - 12.0).max(screen.min.x + outer_r + 12.0)),
        raw_center.y.clamp(screen.min.y + outer_r + 12.0, (screen.max.y - outer_r - 12.0).max(screen.min.y + outer_r + 12.0)),
    );
    let area_rect = Rect::from_center_size(center, vec2(outer_r * 2.0 + 16.0, outer_r * 2.0 + 16.0));
    let mut close = false;
    let mut chosen: Option<QueuedAction> = None;

    egui::Area::new(egui::Id::unique("vc_radial_quick_menu"))
        .order(Order::Tooltip)
        .fixed_pos(area_rect.min)
        .interactable(true)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(area_rect.size(), Sense::click());
            let c = rect.center();
            let p = ui.painter();
            p.circle_filled(c + vec2(0.0, 4.0), outer_r + 2.0, Color32::from_black_alpha(110));
            p.circle_filled(c, outer_r, Color32::from_rgba_unmultiplied(pal.panel_bg.r(), pal.panel_bg.g(), pal.panel_bg.b(), (244.0 * anim.clamp(0.0, 1.0)) as u8));
            p.circle_stroke(c, outer_r, Stroke::new(1.2, pal.border));

            let hover_idx = resp.hover_pos().and_then(|hp| {
                let d = hp - c;
                let dist = d.length();
                if dist < inner_r || dist > outer_r {
                    return None;
                }
                let mut ang = d.y.atan2(d.x) + std::f32::consts::FRAC_PI_2 + TAU / 16.0;
                if ang < 0.0 {
                    ang += TAU;
                }
                Some(((ang / TAU) * 8.0).floor() as usize % 8)
            });

            for (idx, (label, _)) in ITEMS.iter().enumerate() {
                let mid_ang = (idx as f32) * (TAU / 8.0) - std::f32::consts::FRAC_PI_2;
                let sep_ang = mid_ang - TAU / 16.0;
                p.line_segment([c + Vec2::angled(sep_ang) * inner_r, c + Vec2::angled(sep_ang) * outer_r], Stroke::new(1.0, pal.separator));
                let pill_center = c + Vec2::angled(mid_ang) * ((inner_r + outer_r) * 0.54);
                let active = hover_idx == Some(idx);
                if active {
                    p.rect_filled(Rect::from_center_size(pill_center, vec2(54.0, 26.0)), CornerRadius::same(6), pal.accent);
                }
                p.text(pill_center, Align2::CENTER_CENTER, *label, FontId::proportional(10.5), if active { Color32::WHITE } else { pal.text });
            }

            p.circle_filled(c, inner_r, pal.header_bg);
            p.circle_stroke(c, inner_r, Stroke::new(1.0, pal.border));
            p.text(c, Align2::CENTER_CENTER, "×", FontId::proportional(14.0), pal.text_dim);

            if resp.clicked() {
                if let Some(idx) = hover_idx {
                    chosen = Some(ITEMS[idx].1);
                }
                close = true;
            }
        });

    if ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area_rect.contains(p))) {
        close = true;
    }
    if let Some(act) = chosen {
        state.queued_actions.push(act);
        state.haptic_requests.push(1);
    }
    if close {
        state.radial_open = false;
    }
}

fn draw_controls(state: &mut TouchModifiersState, ui: &mut Ui, pal: &Palette, vertical: bool, radial_default: Pos2) {
    let now = Instant::now();
    let key_w = if state.compact && !vertical { 40.0 } else { 48.0 };
    let key_h = if state.compact && !vertical { 30.0 } else { 32.0 };
    let key_size = vec2(key_w, key_h);
    let wide_size = if vertical { vec2(48.0, 32.0) } else { vec2(key_w + 8.0, key_h) };

    let mut render_items = |ui: &mut Ui| {
        if !state.collapsed {
            let shift_down = mod_button(ui, "SHIFT", state.shift, pal, key_size);
            if TouchModifiersState::update_slot(&mut state.shift, &mut state.shift_down_at, shift_down, now) {
                state.haptic_requests.push(0);
            }
            let alt_down = mod_button(ui, "ALT", state.alt, pal, key_size);
            if TouchModifiersState::update_slot(&mut state.alt, &mut state.alt_down_at, alt_down, now) {
                state.haptic_requests.push(0);
            }
            let ctrl_down = mod_button(ui, "CTRL", state.ctrl, pal, key_size);
            if TouchModifiersState::update_slot(&mut state.ctrl, &mut state.ctrl_down_at, ctrl_down, now) {
                state.haptic_requests.push(0);
            }
            let (space_pressed, space_clicked) = hold_or_tap_button(ui, "SPACE", state.space_held, pal, wide_size);
            state.space_held = space_pressed;
            if space_clicked {
                state.queued_actions.push(QueuedAction::SpaceToggle);
                state.haptic_requests.push(0);
            }
            if action_button(ui, "UNDO", pal, key_size) {
                state.queued_actions.push(QueuedAction::Undo);
                state.haptic_requests.push(1);
            }
            if action_button(ui, "REDO", pal, key_size) {
                state.queued_actions.push(QueuedAction::Redo);
                state.haptic_requests.push(1);
            }
            if action_button(ui, "ESC", pal, if vertical { vec2(48.0, 30.0) } else { vec2(38.0, key_h) }) {
                state.queued_actions.push(QueuedAction::Escape);
                state.haptic_requests.push(0);
            }
            if toggle_button(ui, "MENU", state.radial_open, pal, if vertical { vec2(48.0, 28.0) } else { vec2(42.0, key_h) }) {
                state.toggle_radial(radial_default);
            }
            if action_button(ui, "FONT", pal, if vertical { vec2(48.0, 28.0) } else { vec2(42.0, key_h) }) {
                state.font_folder_requested = true;
                state.haptic_requests.push(1);
            }
            if toggle_button(ui, "LINK", state.link_menu_open, pal, if vertical { vec2(48.0, 28.0) } else { vec2(42.0, key_h) }) {
                state.link_menu_open = !state.link_menu_open;
                state.haptic_requests.push(0);
            }
        }
        let util_size = if vertical { vec2(48.0, 26.0) } else { vec2(30.0, key_h) };
        if dock_button(ui, state.dock_mode, state.locked, pal, util_size) {
            state.cycle_dock_mode();
        }
        if lock_button(ui, state.locked, pal, util_size) {
            state.locked = !state.locked;
            state.dirty = true;
            state.haptic_requests.push(1);
        }
        if action_button(ui, if state.collapsed { "+" } else { "-" }, pal, if vertical { vec2(48.0, 24.0) } else { vec2(26.0, key_h) }) {
            state.collapsed = !state.collapsed;
            state.dirty = true;
            state.haptic_requests.push(0);
        }
    };

    if vertical {
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 5.0);
            render_items(ui);
        });
    } else {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing = vec2(5.0, 0.0);
            render_items(ui);
        });
    }
}

fn paint_grip(ui: &Ui, rect: Rect, color: Color32) {
    let p = ui.painter();
    let cx = rect.center().x;
    for dy in [-6.0_f32, 0.0, 6.0] {
        p.circle_filled(pos2(cx - 2.5, rect.center().y + dy), 1.4, color);
        p.circle_filled(pos2(cx + 2.5, rect.center().y + dy), 1.4, color);
    }
}

fn mod_button(ui: &mut Ui, label: &str, slot: ModSlot, pal: &Palette, size: Vec2) -> bool {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let bg = match slot {
        ModSlot::Latched => pal.accent,
        ModSlot::Held => pal.accent_hover,
        ModSlot::Off if resp.hovered() => pal.hover,
        ModSlot::Off => pal.header_bg,
    };
    let fg = if slot.active() { Color32::WHITE } else { pal.text };
    let border = if slot.active() { pal.accent_hover } else { pal.border };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), bg);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, border), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(10.5), fg);
    if slot == ModSlot::Latched {
        p.circle_filled(pos2(rect.max.x - 5.0, rect.min.y + 5.0), 2.2, Color32::WHITE);
    }
    resp.is_pointer_button_down_on()
}

fn hold_or_tap_button(ui: &mut Ui, label: &str, held: bool, pal: &Palette, size: Vec2) -> (bool, bool) {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let down = resp.is_pointer_button_down_on();
    let bg = if held || down { pal.accent } else if resp.hovered() { pal.hover } else { pal.header_bg };
    let fg = if held || down { Color32::WHITE } else { pal.text };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), bg);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, pal.border), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(10.5), fg);
    (down, resp.clicked())
}

fn action_button(ui: &mut Ui, label: &str, pal: &Palette, size: Vec2) -> bool {
    let (alloc, resp) = ui.allocate_exact_size(size, Sense::click());
    let rect = if resp.is_pointer_button_down_on() { alloc.shrink(1.5) } else { alloc };
    let bg = if resp.is_pointer_button_down_on() { pal.accent } else if resp.hovered() { pal.hover } else { pal.header_bg };
    let fg = if resp.is_pointer_button_down_on() { Color32::WHITE } else { pal.text };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), bg);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, Color32::from_white_alpha(20)), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(10.5), fg);
    if label == "FONT" && shared_fonts_active(ui.ctx()) {
        p.circle_filled(pos2(rect.max.x - 5.0, rect.min.y + 5.0), 2.4, Color32::from_rgb(52, 211, 153));
    }
    resp.clicked()
}

fn toggle_button(ui: &mut Ui, label: &str, active: bool, pal: &Palette, size: Vec2) -> bool {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let bg = if active { pal.accent } else if resp.hovered() { pal.hover } else { pal.header_bg };
    let fg = if active { Color32::WHITE } else { pal.text_dim };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), bg);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, if active { pal.accent_hover } else { pal.border }), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(10.0), fg);
    resp.clicked()
}

fn dock_button(ui: &mut Ui, mode: TouchDockMode, locked: bool, pal: &Palette, size: Vec2) -> bool {
    let sense = if locked { Sense::hover() } else { Sense::click() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let bg = if !locked && resp.is_pointer_button_down_on() { pal.accent } else if !locked && resp.hovered() { pal.hover } else { pal.header_bg };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), bg);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let icon = Rect::from_center_size(rect.center(), vec2(14.0, 12.0));
    let fg = if locked { pal.text_dim.gamma_multiply(0.55) } else { pal.text };
    p.rect_stroke(icon, CornerRadius::same(2), Stroke::new(1.1, fg), StrokeKind::Inside);
    let bar = match mode {
        TouchDockMode::Bottom => Rect::from_min_max(pos2(icon.min.x + 1.5, icon.max.y - 4.0), pos2(icon.max.x - 1.5, icon.max.y - 1.5)),
        TouchDockMode::Top => Rect::from_min_max(pos2(icon.min.x + 1.5, icon.min.y + 1.5), pos2(icon.max.x - 1.5, icon.min.y + 4.0)),
        TouchDockMode::Left => Rect::from_min_max(pos2(icon.min.x + 1.5, icon.min.y + 1.5), pos2(icon.min.x + 4.5, icon.max.y - 1.5)),
        TouchDockMode::Right => Rect::from_min_max(pos2(icon.max.x - 4.5, icon.min.y + 1.5), pos2(icon.max.x - 1.5, icon.max.y - 1.5)),
        TouchDockMode::Floating => Rect::from_center_size(icon.center(), vec2(6.0, 4.0)),
    };
    p.rect_filled(bar, CornerRadius::same(1), if locked { fg } else { pal.accent });
    !locked && resp.clicked()
}

fn lock_button(ui: &mut Ui, locked: bool, pal: &Palette, size: Vec2) -> bool {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let bg = if locked { pal.accent } else if resp.hovered() { pal.hover } else { pal.header_bg };
    let fg = if locked { Color32::WHITE } else { pal.text_dim };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), bg);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, if locked { pal.accent_hover } else { pal.border }), StrokeKind::Inside);
    let c = rect.center();
    let body = Rect::from_center_size(pos2(c.x, c.y + 2.5), vec2(10.0, 7.5));
    p.rect_filled(body, CornerRadius::same(1), fg);
    let top = c.y - 5.0;
    let stroke = Stroke::new(1.4, fg);
    p.line_segment([pos2(c.x - 3.0, body.min.y), pos2(c.x - 3.0, top + 1.5)], stroke);
    p.line_segment([pos2(c.x - 3.0, top + 1.5), pos2(c.x + 3.0, top + 1.5)], stroke);
    if locked {
        p.line_segment([pos2(c.x + 3.0, top + 1.5), pos2(c.x + 3.0, body.min.y)], stroke);
    } else {
        p.line_segment([pos2(c.x + 3.0, top + 1.5), pos2(c.x + 3.0, top + 3.5)], stroke);
    }
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_keyboard_hides_and_clears_modifiers() {
        let mut s = TouchModifiersState { visible: true, shift: ModSlot::Latched, ..Default::default() };
        assert!(s.is_shown());
        s.set_hardware_keyboard(true);
        assert!(!s.is_shown());
        assert_eq!(s.shift, ModSlot::Off);
        s.set_hardware_keyboard(false);
        assert!(s.is_shown());
    }

    #[test]
    fn prefs_round_trip_works() {
        let p = std::env::temp_dir().join("vc_touch_mods_test.cfg");
        let mut s1 = TouchModifiersState { dock_mode: TouchDockMode::Right, locked: true, origin: Some(pos2(40.0, 80.0)), ..Default::default() };
        s1.save_prefs(&p);
        let mut s2 = TouchModifiersState::default();
        s2.load_prefs(&p);
        let _ = std::fs::remove_file(&p);
        assert_eq!(s2.dock_mode, TouchDockMode::Right);
        assert!(s2.locked);
        assert_eq!(s2.origin, Some(pos2(40.0, 80.0)));
    }
}

fn shared_fonts_active(ctx: &egui::Context) -> bool {
    let key = egui::Id::unique("craft_shared_fonts_active");
    let time = ctx.input(|i| i.time);
    let cached: Option<(f64, bool)> = ctx.data(|d| d.get_temp(key));
    if let Some((at, active)) = cached
        && (time - at).abs() < 2.0
    {
        return active;
    }
    let active = std::env::var_os("HOME")
        .map(|h| std::path::PathBuf::from(h).join(".local/share/fonts"))
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .is_some_and(|mut it| it.next().is_some());
    ctx.data_mut(|d| d.insert_temp(key, (time, active)));
    active
}

fn show_craft_link_popover(state: &mut TouchModifiersState, ctx: &egui::Context, screen: Rect, anim: f32) {
    let a = anim.clamp(0.0, 1.0);
    let scale = 0.95 + 0.05 * a;
    let w = 232.0 * scale;
    let h = 238.0 * scale;
    let rect = Rect::from_center_size(screen.center(), vec2(w, h));
    let mut picked: Option<i32> = None;
    let mut close = false;

    egui::Area::new(egui::Id::unique("vectorcraft_craft_link_popover"))
        .order(Order::Tooltip)
        .fixed_pos(rect.min)
        .interactable(true)
        .show(ctx, |ui| {
            let frame = egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(17, 20, 28, (246.0 * a) as u8))
                .stroke(Stroke::new(1.0, Color32::from_white_alpha((24.0 * a) as u8)))
                .corner_radius(CornerRadius::same(12))
                .shadow(egui::Shadow { offset: [0, 8], blur: 22, spread: 0, color: Color32::from_black_alpha((120.0 * a) as u8) })
                .inner_margin(egui::Margin::same(12));
            frame.show(ui, |ui| {
                ui.set_min_width(w - 24.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("CRAFT LINK").size(10.0).color(Color32::from_rgb(96, 165, 250)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if link_menu_btn(ui, "×", vec2(24.0, 20.0), false) {
                            close = true;
                        }
                    });
                });
                ui.add_space(6.0);
                for (label, code, accent) in [
                    ("Sincronizar Agora (Round-Trip)", 1, true),
                    ("Verificar Atualizações de Link", 2, false),
                    ("Abrir Craft Link Hub", 3, false),
                    ("Enviar → EffectCraft", 4, false),
                    ("Enviar → FilmCraft", 5, false),
                    ("Enviar → VectorCraft", 6, false),
                    ("Enviar → PhotoCraft", 7, false),
                ] {
                    if code == 4 && "vectorcraft" == "effectcraft" { continue; }
                    if code == 5 && "vectorcraft" == "filmcraft" { continue; }
                    if code == 6 && "vectorcraft" == "vectorcraft" { continue; }
                    if code == 7 && "vectorcraft" == "photocraft" { continue; }
                    if link_menu_btn(ui, label, vec2(w - 24.0, 26.0), accent) {
                        picked = Some(code);
                        close = true;
                    }
                    ui.add_space(3.0);
                }
            });
        });

    if ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p))) {
        close = true;
    }
    if let Some(code) = picked {
        state.link_action_requested = Some(code);
        state.haptic_requests.push(1);
    }
    if close {
        state.link_menu_open = false;
    }
}

fn link_menu_btn(ui: &mut Ui, label: &str, size: Vec2, accent: bool) -> bool {
    let (alloc, resp) = ui.allocate_exact_size(size, Sense::click());
    let rect = if resp.is_pointer_button_down_on() { alloc.shrink(1.0) } else { alloc };
    let bg = if accent {
        Color32::from_rgb(37, 99, 235)
    } else if resp.hovered() {
        Color32::from_rgba_unmultiplied(45, 53, 72, 240)
    } else {
        Color32::from_rgba_unmultiplied(28, 33, 46, 225)
    };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), bg);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, Color32::from_white_alpha(18)), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, label, egui::FontId::proportional(10.5), Color32::WHITE);
    resp.clicked()
}
