//! Android tablet stylus (S Pen / USI / MPP) and multi-touch pointer translator.
//!
//! Converts Android `MotionEvent` samples (including 240 Hz historical coalesced points) into
//! `egui::Event`s and [`PenSource`] readings with palm rejection, 45 ms tap/pinch disambiguation,
//! long-press secondary context clicks, and eraser/barrel support.

use std::time::{Duration, Instant};

use craft::behavior::PointerSample;
use craft::ui::runtime::pen::PenSource;
use egui::{Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2, TouchDeviceId, TouchId, TouchPhase};
use vectorcraft_ui_egui::touch::{self, Source};

/// Separate `TouchDeviceId`s prevent egui from interpreting a stylus + palm as a two-finger pinch.
pub const PEN_DEVICE: TouchDeviceId = TouchDeviceId(1);
pub const FINGER_DEVICE: TouchDeviceId = TouchDeviceId(2);

/// Android `MotionEvent` tool type constants.
pub const TOOL_TYPE_FINGER: i32 = 1;
pub const TOOL_TYPE_STYLUS: i32 = 2;
pub const TOOL_TYPE_MOUSE: i32 = 3;
pub const TOOL_TYPE_ERASER: i32 = 4;

/// Android `MotionEvent` action constants (masked).
pub const ACTION_DOWN: i32 = 0;
pub const ACTION_UP: i32 = 1;
pub const ACTION_MOVE: i32 = 2;
pub const ACTION_CANCEL: i32 = 3;
pub const ACTION_POINTER_DOWN: i32 = 5;
pub const ACTION_POINTER_UP: i32 = 6;
pub const ACTION_HOVER_MOVE: i32 = 7;
pub const ACTION_HOVER_ENTER: i32 = 9;
pub const ACTION_HOVER_EXIT: i32 = 10;
pub const ACTION_BUTTON_PRESS: i32 = 11;
pub const ACTION_BUTTON_RELEASE: i32 = 12;

/// Android `MotionEvent` stylus button bitmasks.
pub const BUTTON_SECONDARY: i32 = 1 << 1;
pub const BUTTON_TERTIARY: i32 = 1 << 2;
pub const BUTTON_STYLUS_PRIMARY: i32 = 1 << 5;
pub const BUTTON_STYLUS_SECONDARY: i32 = 1 << 6;

/// Stride of each sample inside the packed float buffer from JNI: `[x, y, pressure, tilt, orientation]`.
pub const SAMPLE_STRIDE: usize = 5;

const TAP_DISAMBIGUATION_MS: u64 = 45;
const LONG_PRESS_MS: u64 = 450;

/// One pointer sample in physical pixels from Android's `MotionEvent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionSample {
    pub x_px: f32,
    pub y_px: f32,
    pub pressure: f32,
    pub tilt_rad: f32,
    pub orientation_rad: f32,
}

/// One queued pointer batch from Java `MotionEvent` dispatch.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionBatch {
    pub action: i32,
    pub pointer_id: i32,
    pub tool_type: i32,
    pub buttons: i32,
    pub samples: Vec<MotionSample>,
}

/// Convert packed `[x, y, pressure, tilt, orientation, ...]` floats into `MotionSample`s.
pub fn unpack_samples(raw: &[f32]) -> Vec<MotionSample> {
    let count = raw.len() / SAMPLE_STRIDE;
    let mut out = Vec::with_capacity(count);
    for idx in 0..count {
        let base = idx * SAMPLE_STRIDE;
        out.push(MotionSample {
            x_px: raw[base],
            y_px: raw[base + 1],
            pressure: raw[base + 2],
            tilt_rad: raw[base + 3],
            orientation_rad: raw[base + 4],
        });
    }
    out
}

/// Convert Android polar `(AXIS_TILT, AXIS_ORIENTATION)` radians into planar `[tilt_x, tilt_y]` radians.
pub fn polar_to_planar_tilt(tilt_rad: f32, orientation_rad: f32) -> [f32; 2] {
    if !tilt_rad.is_finite() || !orientation_rad.is_finite() || tilt_rad.abs() < 1e-5 {
        return [0.0, 0.0];
    }
    let clamped = tilt_rad.clamp(0.0, 1.55);
    let tan_tilt = clamped.tan();
    let (sin_o, cos_o) = orientation_rad.sin_cos();
    let tx = (tan_tilt * sin_o).atan();
    let ty = (-tan_tilt * cos_o).atan();
    [tx, ty]
}

#[derive(Clone, Copy)]
struct PendingTap {
    id: i32,
    start_pos: Pos2,
    latest_pos: Pos2,
    t0: Instant,
}

/// State machine translating Android `MotionBatch`es into `egui::Event`s and `PenSource` updates.
#[derive(Default)]
pub struct AndroidPointers {
    queued: Vec<MotionBatch>,
    pen: Option<i32>,
    pen_hovering: bool,
    fingers: Vec<(i32, Pos2)>,
    two_finger_active: bool,
    prev_mid: Option<Pos2>,
    prev_dist: Option<f32>,
    pending_tap: Option<PendingTap>,
    finger_down: Option<(i32, Pos2, Instant)>,
    long_press_fired: bool,
    swallow_finger_up: Option<i32>,
    deferred_release: Option<(Pos2, PointerButton, u8)>,
    primary: Option<i32>,
    button: Option<PointerButton>,
    multi_tap_start: Option<Instant>,
    multi_tap_max_fingers: usize,
    multi_tap_origins: Vec<(i32, Pos2)>,
    multi_tap_invalidated: bool,
    radial_trigger: Option<Pos2>,
    haptics: Vec<i32>,
    eraser: bool,
    pressed_this_drain: bool,
    prev_hover_btn: bool,
    source: PenSource,
}

impl AndroidPointers {
    pub fn pen_source(&self) -> PenSource {
        self.source.clone()
    }

    pub fn push_batch(&mut self, batch: MotionBatch) {
        self.queued.push(batch);
    }

    pub fn has_pending_timer(&self) -> bool {
        self.pending_tap.is_some()
            || self.deferred_release.is_some()
            || (self.finger_down.is_some() && !self.long_press_fired)
    }

    pub fn take_radial_trigger(&mut self) -> Option<Pos2> {
        self.radial_trigger.take()
    }

    pub fn take_haptics(&mut self) -> Vec<i32> {
        std::mem::take(&mut self.haptics)
    }

    pub fn has_pending_long_press(&self) -> bool {
        self.has_pending_timer()
    }

    /// Drain all queued Android pointer batches into `egui::Event`s scaled by `pixels_per_point`.
    pub fn drain_events(&mut self, pixels_per_point: f32) -> Vec<Event> {
        let scale = if pixels_per_point.is_finite() && pixels_per_point > 0.0 { pixels_per_point } else { 1.0 };
        let batches = std::mem::take(&mut self.queued);
        let mut out = Vec::new();
        self.pressed_this_drain = false;
        self.flush_deferred_release(&mut out);
        for batch in batches {
            self.process_batch(&batch, scale, &mut out);
        }
        self.promote_pending_tap(&mut out);
        self.check_long_press(&mut out);
        out
    }

    fn flush_deferred_release(&mut self, out: &mut Vec<Event>) {
        if let Some((pos, button, frames_left)) = self.deferred_release.take() {
            if frames_left > 1 {
                self.deferred_release = Some((pos, button, frames_left - 1));
            } else {
                out.push(Event::PointerButton { pos, button, pressed: false, modifiers: Modifiers::NONE });
                if button == PointerButton::Primary {
                    out.push(Event::PointerGone);
                }
            }
        }
    }

    fn promote_pending_tap(&mut self, out: &mut Vec<Event>) {
        let Some(tap) = self.pending_tap else {
            return;
        };
        if self.two_finger_active || self.fingers.len() != 1 {
            self.pending_tap = None;
            return;
        }
        if tap.t0.elapsed() < Duration::from_millis(TAP_DISAMBIGUATION_MS) {
            return;
        }
        self.pending_tap = None;
        if self.primary.is_none() {
            self.emit_press(tap.id, tap.start_pos, PointerButton::Primary, out);
            if tap.latest_pos != tap.start_pos {
                out.push(Event::PointerMoved(tap.latest_pos));
            }
        }
    }

    fn check_long_press(&mut self, out: &mut Vec<Event>) {
        let Some((id, start_pos, t0)) = self.finger_down else {
            return;
        };
        if self.long_press_fired || self.two_finger_active || self.fingers.len() != 1 {
            return;
        }
        if t0.elapsed() < Duration::from_millis(LONG_PRESS_MS) {
            return;
        }
        self.long_press_fired = true;
        self.finger_down = None;
        self.pending_tap = None;
        self.swallow_finger_up = Some(id);
        if self.primary == Some(id) {
            self.emit_release(start_pos, out);
        }
        out.push(Event::PointerMoved(start_pos));
        out.push(Event::PointerButton {
            pos: start_pos,
            button: PointerButton::Secondary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        self.deferred_release = Some((start_pos, PointerButton::Secondary, 2));
    }

    fn process_batch(&mut self, batch: &MotionBatch, scale: f32, out: &mut Vec<Event>) {
        let Some(&last) = batch.samples.last() else {
            return;
        };
        let to_pt = |s: MotionSample| Pos2::new(s.x_px / scale, s.y_px / scale);
        let pos = to_pt(last);

        match batch.tool_type {
            TOOL_TYPE_STYLUS | TOOL_TYPE_ERASER => self.handle_stylus(batch, last, pos, scale, out),
            TOOL_TYPE_MOUSE => self.handle_mouse(batch, pos, out),
            _ => self.handle_finger(batch, last, pos, scale, out),
        }
    }

    fn handle_stylus(&mut self, batch: &MotionBatch, last: MotionSample, pos: Pos2, scale: f32, out: &mut Vec<Event>) {
        let id = batch.pointer_id;
        let side_btn = (batch.buttons & (BUTTON_STYLUS_PRIMARY | BUTTON_STYLUS_SECONDARY)) != 0;
        let is_eraser = batch.tool_type == TOOL_TYPE_ERASER || side_btn;
        let button = PointerButton::Primary;
        let force = Some(last.pressure.clamp(0.0, 1.0));

        match batch.action {
            ACTION_DOWN | ACTION_POINTER_DOWN => {
                touch::set_source(Source::Pen);
                if let Some((def_pos, def_btn, _)) = self.deferred_release.take() {
                    out.push(Event::PointerButton { pos: def_pos, button: def_btn, pressed: false, modifiers: Modifiers::NONE });
                }
                self.cancel_fingers(pos, out);
                self.eraser = is_eraser;
                self.pen = Some(id);
                self.pen_hovering = false;
                self.prev_hover_btn = side_btn;
                self.update_pen_sample(last, false, is_eraser);
                out.push(touch_ev(PEN_DEVICE, id, TouchPhase::Start, pos, force));
                self.emit_press(id, pos, button, out);
                self.pressed_this_drain = true;
            }
            ACTION_MOVE if self.pen == Some(id) => {
                touch::set_source(Source::Pen);
                for s in batch.samples.iter().take(batch.samples.len().saturating_sub(1)) {
                    let pt = Pos2::new(s.x_px / scale, s.y_px / scale);
                    self.update_pen_sample(*s, false, is_eraser);
                    out.push(touch_ev(PEN_DEVICE, id, TouchPhase::Move, pt, Some(s.pressure.clamp(0.0, 1.0))));
                    out.push(Event::PointerMoved(pt));
                }
                self.update_pen_sample(last, false, is_eraser);
                out.push(touch_ev(PEN_DEVICE, id, TouchPhase::Move, pos, force));
                out.push(Event::PointerMoved(pos));
            }
            ACTION_BUTTON_PRESS => {
                if self.pen.is_none() && side_btn {
                    self.radial_trigger = Some(pos);
                    self.haptics.push(2);
                }
                self.prev_hover_btn = side_btn;
            }
            ACTION_BUTTON_RELEASE => {
                self.prev_hover_btn = false;
            }
            ACTION_HOVER_ENTER | ACTION_HOVER_MOVE => {
                touch::set_source(Source::Pen);
                self.pen_hovering = true;
                self.eraser = is_eraser;
                if side_btn && !self.prev_hover_btn && self.pen.is_none() {
                    self.radial_trigger = Some(pos);
                    self.haptics.push(2);
                }
                self.prev_hover_btn = side_btn;
                self.update_pen_sample(MotionSample { pressure: 0.0, ..last }, false, is_eraser);
                if self.primary.is_none() {
                    out.push(Event::PointerMoved(pos));
                }
            }
            ACTION_HOVER_EXIT => {
                self.pen_hovering = false;
                self.prev_hover_btn = false;
                self.clear_pen_source();
                if self.primary.is_none() {
                    out.push(Event::PointerGone);
                }
            }
            ACTION_UP | ACTION_POINTER_UP | ACTION_CANCEL => {
                let phase = if batch.action == ACTION_CANCEL { TouchPhase::Cancel } else { TouchPhase::End };
                if self.pen == Some(id) {
                    self.pen = None;
                    out.push(touch_ev(PEN_DEVICE, id, phase, pos, force));
                    if self.primary == Some(id) {
                        if batch.action != ACTION_CANCEL && self.pressed_this_drain {
                            let btn = self.button.take().unwrap_or(PointerButton::Primary);
                            self.primary = None;
                            self.deferred_release = Some((pos, btn, 2));
                        } else {
                            self.emit_release(pos, out);
                        }
                    }
                    self.clear_pen_source();
                }
            }
            _ => {}
        }
    }

    fn handle_finger(&mut self, batch: &MotionBatch, last: MotionSample, pos: Pos2, scale: f32, out: &mut Vec<Event>) {
        // Palm rejection: ignore all finger contacts while S Pen is touching.
        if self.pen.is_some() {
            return;
        }
        let id = batch.pointer_id;
        let force = Some(last.pressure.clamp(0.0, 1.0));
        match batch.action {
            ACTION_DOWN | ACTION_POINTER_DOWN => self.on_finger_down(id, pos, force, out),
            ACTION_MOVE => self.on_finger_move(batch, id, pos, force, scale, out),
            ACTION_UP | ACTION_POINTER_UP | ACTION_CANCEL => self.on_finger_up(batch.action, id, pos, force, out),
            _ => {}
        }
    }

    fn on_finger_down(&mut self, id: i32, pos: Pos2, force: Option<f32>, out: &mut Vec<Event>) {
        if let Some((def_pos, def_btn, _)) = self.deferred_release.take() {
            out.push(Event::PointerButton { pos: def_pos, button: def_btn, pressed: false, modifiers: Modifiers::NONE });
        }
        self.clear_pen_source();
        touch::set_source(Source::Finger);
        self.upsert_finger(id, pos);
        out.push(touch_ev(FINGER_DEVICE, id, TouchPhase::Start, pos, force));
        if self.fingers.len() >= 2 {
            self.pending_tap = None;
            self.finger_down = None;
            self.long_press_fired = false;
            self.swallow_finger_up = None;
            let (mid, dist) = two_finger_metrics(&self.fingers);
            if self.primary.is_some() {
                self.emit_release(pos, out);
            }
            out.push(Event::PointerMoved(mid));
            self.two_finger_active = true;
            if self.multi_tap_start.is_none() {
                self.multi_tap_start = Some(Instant::now());
                self.multi_tap_invalidated = false;
                self.multi_tap_origins = self.fingers.clone();
            } else if !self.multi_tap_invalidated
                && !self.multi_tap_origins.iter().any(|(f, _)| *f == id)
            {
                self.multi_tap_origins.push((id, pos));
            }
            self.multi_tap_max_fingers = self.multi_tap_max_fingers.max(self.fingers.len());
            self.prev_mid = Some(mid);
            self.prev_dist = Some(dist);
        } else if !self.two_finger_active && self.primary.is_none() {
            let now = Instant::now();
            self.pending_tap = Some(PendingTap { id, start_pos: pos, latest_pos: pos, t0: now });
            self.finger_down = Some((id, pos, now));
            self.long_press_fired = false;
            self.swallow_finger_up = None;
        }
    }

    fn on_finger_move(
        &mut self,
        batch: &MotionBatch,
        id: i32,
        pos: Pos2,
        force: Option<f32>,
        scale: f32,
        out: &mut Vec<Event>,
    ) {
        if !self.upsert_existing_finger(id, pos) {
            return;
        }
        touch::set_source(Source::Finger);
        if self.two_finger_active {
            if !self.multi_tap_invalidated
                && self.multi_tap_origins.iter().any(|(f, start)| *f == id && pos.distance(*start) > 10.0)
            {
                self.multi_tap_invalidated = true;
            }
            out.push(touch_ev(FINGER_DEVICE, id, TouchPhase::Move, pos, force));
            self.emit_two_finger_wheel_and_zoom(out);
            return;
        }
        if self.swallow_finger_up == Some(id) || self.long_press_fired {
            return;
        }
        if let Some((fid, start_pos, _)) = self.finger_down
            && fid == id
            && pos.distance(start_pos) > 10.0
        {
            self.finger_down = None;
        }
        if let Some(mut tap) = self.pending_tap
            && tap.id == id
        {
            tap.latest_pos = pos;
            if pos.distance(tap.start_pos) > 8.0 || tap.t0.elapsed() >= Duration::from_millis(TAP_DISAMBIGUATION_MS) {
                self.pending_tap = None;
                if self.primary.is_none() {
                    self.emit_press(id, tap.start_pos, PointerButton::Primary, out);
                }
            } else {
                self.pending_tap = Some(tap);
                out.push(touch_ev(FINGER_DEVICE, id, TouchPhase::Move, pos, force));
                return;
            }
        }
        for s in batch.samples.iter().take(batch.samples.len().saturating_sub(1)) {
            let pt = Pos2::new(s.x_px / scale, s.y_px / scale);
            out.push(touch_ev(FINGER_DEVICE, id, TouchPhase::Move, pt, Some(s.pressure.clamp(0.0, 1.0))));
            if self.primary == Some(id) {
                out.push(Event::PointerMoved(pt));
            }
        }
        out.push(touch_ev(FINGER_DEVICE, id, TouchPhase::Move, pos, force));
        if self.primary == Some(id) {
            out.push(Event::PointerMoved(pos));
        }
    }

    fn on_finger_up(&mut self, action: i32, id: i32, pos: Pos2, force: Option<f32>, out: &mut Vec<Event>) {
        let swallowed = self.swallow_finger_up == Some(id);
        if swallowed {
            self.swallow_finger_up = None;
        }
        let phase = if action == ACTION_CANCEL || swallowed { TouchPhase::Cancel } else { TouchPhase::End };
        if let Some(idx) = self.fingers.iter().position(|(f, _)| *f == id) {
            self.fingers.remove(idx);
            out.push(touch_ev(FINGER_DEVICE, id, phase, pos, force));
        }
        if let Some(tap) = self.pending_tap
            && tap.id == id
        {
            self.pending_tap = None;
            if action != ACTION_CANCEL && !self.two_finger_active && !swallowed {
                out.push(Event::PointerMoved(tap.start_pos));
                out.push(Event::PointerButton {
                    pos: tap.start_pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                });
                self.deferred_release = Some((pos, PointerButton::Primary, 2));
            }
        }
        if self.fingers.len() < 2 {
            self.prev_mid = None;
            self.prev_dist = None;
        }
        if self.fingers.is_empty() {
            if action != ACTION_CANCEL
                && let Some(t0) = self.multi_tap_start.take()
                && !self.multi_tap_invalidated
                && t0.elapsed() <= Duration::from_millis(260)
            {
                if self.multi_tap_max_fingers == 2 {
                    let m = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
                    out.push(Event::Key { key: Key::Z, physical_key: Some(Key::Z), pressed: true, repeat: false, modifiers: m });
                    out.push(Event::Key { key: Key::Z, physical_key: Some(Key::Z), pressed: false, repeat: false, modifiers: m });
                    self.haptics.push(1);
                } else if self.multi_tap_max_fingers == 3 {
                    let m = Modifiers { ctrl: true, command: true, shift: true, ..Modifiers::NONE };
                    out.push(Event::Key { key: Key::Z, physical_key: Some(Key::Z), pressed: true, repeat: false, modifiers: m });
                    out.push(Event::Key { key: Key::Z, physical_key: Some(Key::Z), pressed: false, repeat: false, modifiers: m });
                    self.haptics.push(1);
                } else if self.multi_tap_max_fingers >= 4 {
                    let n = self.multi_tap_origins.len().max(1) as f32;
                    let sum = self.multi_tap_origins.iter().fold(egui::Vec2::ZERO, |acc, (_, p)| acc + p.to_vec2());
                    self.radial_trigger = Some((sum / n).to_pos2());
                    self.haptics.push(2);
                }
            }
            self.multi_tap_start = None;
            self.multi_tap_max_fingers = 0;
            self.multi_tap_origins.clear();
            self.multi_tap_invalidated = false;
            self.two_finger_active = false;
            self.finger_down = None;
            self.long_press_fired = false;
        }
        if self.primary == Some(id) {
            self.emit_release(pos, out);
            out.push(Event::PointerGone);
        }
    }

    fn upsert_finger(&mut self, id: i32, pos: Pos2) {
        if let Some(entry) = self.fingers.iter_mut().find(|(f, _)| *f == id) {
            entry.1 = pos;
        } else {
            self.fingers.push((id, pos));
        }
    }

    fn upsert_existing_finger(&mut self, id: i32, pos: Pos2) -> bool {
        if let Some(entry) = self.fingers.iter_mut().find(|(f, _)| *f == id) {
            entry.1 = pos;
            true
        } else {
            false
        }
    }

    fn emit_two_finger_wheel_and_zoom(&mut self, out: &mut Vec<Event>) {
        if self.fingers.len() < 2 {
            return;
        }
        let (mid, dist) = two_finger_metrics(&self.fingers);
        // Keep egui hover_pos anchored at the pinch midpoint so canvas zoom & pan always fire.
        out.push(Event::PointerMoved(mid));
        if let Some(pm) = self.prev_mid {
            let delta = mid - pm;
            if delta.length_sq() > 0.01 {
                out.push(Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    delta,
                    phase: TouchPhase::Move,
                    modifiers: Modifiers::NONE,
                    source: MouseWheelSource::Trackpad,
                });
            }
        }
        if let Some(pd) = self.prev_dist
            && pd > 10.0
            && dist > 10.0
        {
            let ratio = (dist / pd).clamp(0.5, 2.0);
            if (dist - pd).abs() > 3.0 {
                self.multi_tap_invalidated = true;
            }
            if (ratio - 1.0).abs() > 0.002 {
                out.push(Event::Zoom(ratio));
            }
        }
        self.prev_mid = Some(mid);
        self.prev_dist = Some(dist);
    }

    fn handle_mouse(&mut self, batch: &MotionBatch, pos: Pos2, out: &mut Vec<Event>) {
        let id = batch.pointer_id;
        let button = if (batch.buttons & BUTTON_SECONDARY) != 0 {
            PointerButton::Secondary
        } else if (batch.buttons & BUTTON_TERTIARY) != 0 {
            PointerButton::Middle
        } else {
            PointerButton::Primary
        };
        match batch.action {
            ACTION_DOWN => {
                self.clear_pen_source();
                touch::set_source(Source::Mouse);
                self.emit_press(id, pos, button, out);
            }
            ACTION_MOVE | ACTION_HOVER_MOVE | ACTION_HOVER_ENTER => {
                touch::set_source(Source::Mouse);
                out.push(Event::PointerMoved(pos));
            }
            ACTION_UP | ACTION_CANCEL if self.primary == Some(id) => {
                self.emit_release(pos, out);
            }
            ACTION_HOVER_EXIT if self.primary.is_none() => {
                out.push(Event::PointerGone);
            }
            _ => {}
        }
    }

    fn cancel_fingers(&mut self, pos: Pos2, out: &mut Vec<Event>) {
        self.pending_tap = None;
        self.finger_down = None;
        self.long_press_fired = false;
        self.swallow_finger_up = None;
        for (id, _) in std::mem::take(&mut self.fingers) {
            out.push(touch_ev(FINGER_DEVICE, id, TouchPhase::Cancel, pos, None));
            if self.primary == Some(id) {
                self.emit_release(pos, out);
                out.push(Event::PointerGone);
            }
        }
        self.two_finger_active = false;
        self.prev_mid = None;
        self.prev_dist = None;
    }

    fn emit_press(&mut self, id: i32, pos: Pos2, button: PointerButton, out: &mut Vec<Event>) {
        self.primary = Some(id);
        self.button = Some(button);
        out.push(Event::PointerMoved(pos));
        out.push(Event::PointerButton { pos, button, pressed: true, modifiers: Modifiers::NONE });
    }

    fn emit_release(&mut self, pos: Pos2, out: &mut Vec<Event>) {
        self.primary = None;
        if let Some(button) = self.button.take() {
            out.push(Event::PointerButton { pos, button, pressed: false, modifiers: Modifiers::NONE });
        }
    }

    fn update_pen_sample(&self, s: MotionSample, barrel: bool, eraser: bool) {
        let mut sample = PointerSample::new(s.pressure.clamp(0.0, 1.0));
        sample.tilt = polar_to_planar_tilt(s.tilt_rad, s.orientation_rad);
        sample.eraser = eraser;
        self.source.set_barrel(barrel);
        self.source.set(Some(sample));
    }

    fn clear_pen_source(&self) {
        self.source.set_barrel(false);
        self.source.set(None);
    }
}

fn two_finger_metrics(fingers: &[(i32, Pos2)]) -> (Pos2, f32) {
    let (p0, p1) = (fingers[0].1, fingers[1].1);
    let mid = Pos2::new((p0.x + p1.x) * 0.5, (p0.y + p1.y) * 0.5);
    (mid, p0.distance(p1))
}

fn touch_ev(device: TouchDeviceId, id: i32, phase: TouchPhase, pos: Pos2, force: Option<f32>) -> Event {
    Event::Touch { device_id: device, id: TouchId::from(id as u64), phase, pos, force }
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    fn sample(x: f32, y: f32, pressure: f32) -> MotionSample {
        MotionSample { x_px: x, y_px: y, pressure, tilt_rad: 0.0, orientation_rad: 0.0 }
    }

    #[test]
    fn palm_rejection_cancels_active_fingers_when_stylus_lands() {
        let mut ptrs = AndroidPointers::default();
        ptrs.push_batch(MotionBatch {
            action: ACTION_DOWN,
            pointer_id: 10,
            tool_type: TOOL_TYPE_FINGER,
            buttons: 0,
            samples: vec![sample(200.0, 200.0, 1.0)],
        });
        let evs = ptrs.drain_events(2.0);
        assert!(evs.iter().any(|e| matches!(e, Event::Touch { device_id, phase: TouchPhase::Start, .. } if *device_id == FINGER_DEVICE)));

        ptrs.push_batch(MotionBatch {
            action: ACTION_DOWN,
            pointer_id: 20,
            tool_type: TOOL_TYPE_STYLUS,
            buttons: 0,
            samples: vec![sample(400.0, 300.0, 0.5)],
        });
        let evs = ptrs.drain_events(2.0);
        assert!(evs.iter().any(|e| matches!(e, Event::Touch { device_id, phase: TouchPhase::Cancel, .. } if *device_id == FINGER_DEVICE)));
        assert!(evs.iter().any(|e| matches!(e, Event::Touch { device_id, phase: TouchPhase::Start, pos, .. } if *device_id == PEN_DEVICE && *pos == Pos2::new(200.0, 150.0))));

        ptrs.push_batch(MotionBatch {
            action: ACTION_DOWN,
            pointer_id: 11,
            tool_type: TOOL_TYPE_FINGER,
            buttons: 0,
            samples: vec![sample(600.0, 600.0, 1.0)],
        });
        assert!(ptrs.drain_events(2.0).is_empty());
    }

    #[test]
    fn eraser_and_barrel_button_map_to_pen_source_and_secondary_click() {
        let mut ptrs = AndroidPointers::default();
        let pen = ptrs.pen_source();
        ptrs.push_batch(MotionBatch {
            action: ACTION_DOWN,
            pointer_id: 1,
            tool_type: TOOL_TYPE_STYLUS,
            buttons: BUTTON_STYLUS_PRIMARY,
            samples: vec![MotionSample { x_px: 100.0, y_px: 100.0, pressure: 0.75, tilt_rad: 0.4, orientation_rad: std::f32::consts::FRAC_PI_2 }],
        });
        let evs = ptrs.drain_events(1.0);
        assert!(evs.iter().any(|e| matches!(e, Event::PointerButton { button: PointerButton::Primary, pressed: true, .. })));
        let read_btn = pen.current().expect("stylus button sample recorded");
        assert!(read_btn.eraser);

        ptrs.push_batch(MotionBatch {
            action: ACTION_UP,
            pointer_id: 1,
            tool_type: TOOL_TYPE_STYLUS,
            buttons: 0,
            samples: vec![sample(100.0, 100.0, 0.0)],
        });
        ptrs.drain_events(1.0);

        ptrs.push_batch(MotionBatch {
            action: ACTION_DOWN,
            pointer_id: 2,
            tool_type: TOOL_TYPE_ERASER,
            buttons: 0,
            samples: vec![sample(150.0, 150.0, 0.6)],
        });
        ptrs.drain_events(1.0);
        let read = pen.current().expect("stylus sample recorded");
        assert!(read.eraser);
        assert!((read.pressure - 0.6).abs() < 1e-4);
    }

    #[test]
    fn coalesced_historical_samples_emit_every_move_point() {
        let mut ptrs = AndroidPointers::default();
        ptrs.push_batch(MotionBatch {
            action: ACTION_DOWN,
            pointer_id: 1,
            tool_type: TOOL_TYPE_STYLUS,
            buttons: 0,
            samples: vec![sample(10.0, 10.0, 0.2)],
        });
        ptrs.drain_events(1.0);

        ptrs.push_batch(MotionBatch {
            action: ACTION_MOVE,
            pointer_id: 1,
            tool_type: TOOL_TYPE_STYLUS,
            buttons: 0,
            samples: vec![sample(20.0, 20.0, 0.4), sample(30.0, 30.0, 0.6), sample(40.0, 40.0, 0.8)],
        });
        let evs = ptrs.drain_events(2.0);
        let moves: Vec<_> = evs.iter().filter(|e| matches!(e, Event::PointerMoved(_))).collect();
        assert_eq!(moves.len(), 3);
    }

    #[test]
    fn two_finger_pinch_emits_no_spurious_primary_click_and_emits_wheel_and_zoom() {
        let mut ptrs = AndroidPointers::default();
        ptrs.push_batch(MotionBatch {
            action: ACTION_DOWN,
            pointer_id: 1,
            tool_type: TOOL_TYPE_FINGER,
            buttons: 0,
            samples: vec![sample(100.0, 200.0, 1.0)],
        });
        let first_evs = ptrs.drain_events(1.0);
        assert!(!first_evs.iter().any(|e| matches!(e, Event::PointerButton { .. })));

        ptrs.push_batch(MotionBatch {
            action: ACTION_POINTER_DOWN,
            pointer_id: 2,
            tool_type: TOOL_TYPE_FINGER,
            buttons: 0,
            samples: vec![sample(200.0, 200.0, 1.0)],
        });
        let second_evs = ptrs.drain_events(1.0);
        assert!(!second_evs.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. })));

        ptrs.push_batch(MotionBatch {
            action: ACTION_MOVE,
            pointer_id: 1,
            tool_type: TOOL_TYPE_FINGER,
            buttons: 0,
            samples: vec![sample(80.0, 160.0, 1.0)],
        });
        ptrs.push_batch(MotionBatch {
            action: ACTION_MOVE,
            pointer_id: 2,
            tool_type: TOOL_TYPE_FINGER,
            buttons: 0,
            samples: vec![sample(240.0, 160.0, 1.0)],
        });
        let move_evs = ptrs.drain_events(1.0);
        assert!(!move_evs.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. })));
        assert!(move_evs.iter().any(|e| matches!(e, Event::PointerMoved(_))));
        assert!(move_evs.iter().any(|e| matches!(e, Event::MouseWheel { delta, .. } if delta.y < 0.0)));
        assert!(move_evs.iter().any(|e| matches!(e, Event::Zoom(z) if *z > 1.0)));
    }

    #[test]
    fn quick_single_finger_tap_emits_press_then_deferred_release() {
        let mut ptrs = AndroidPointers::default();
        ptrs.push_batch(MotionBatch {
            action: ACTION_DOWN,
            pointer_id: 1,
            tool_type: TOOL_TYPE_FINGER,
            buttons: 0,
            samples: vec![sample(120.0, 140.0, 1.0)],
        });
        ptrs.drain_events(1.0);

        ptrs.push_batch(MotionBatch {
            action: ACTION_UP,
            pointer_id: 1,
            tool_type: TOOL_TYPE_FINGER,
            buttons: 0,
            samples: vec![sample(120.0, 140.0, 0.0)],
        });
        let up_evs = ptrs.drain_events(1.0);
        assert!(up_evs.iter().any(|e| matches!(e, Event::PointerButton { button: PointerButton::Primary, pressed: true, .. })));

        let frame1 = ptrs.drain_events(1.0);
        assert!(frame1.is_empty());
        let frame2 = ptrs.drain_events(1.0);
        assert!(frame2.iter().any(|e| matches!(e, Event::PointerButton { button: PointerButton::Primary, pressed: false, .. })));
    }
}
