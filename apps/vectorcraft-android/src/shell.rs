//! Android `eframe` shell hosting [`VectorcraftApp`].

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use craft::host::{AppInfo, Host};
use craft::platform::clipboard::{ClipboardBackend, ClipboardError, ClipboardImage, Flavor, TEXT};
use craft::settings::{Location, OpenOptions, SettingsStore, SharedSettings};
use craft::ui::InstallSpec;
use craft::ui::shell::embed;
use craft::window::system::SystemWindows;
use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
use egui::{Event, Key, Modifiers};
use vectorcraft_engine::Session;
use vectorcraft_engine::cmd::recovery::{FolderStore, RecoveryStore};
use vectorcraft_ui_egui::{AppSettings, Services, VectorcraftApp, from_app};
use winit::platform::android::activity::{AndroidApp, AndroidAppWaker};

use crate::files::AndroidFiles;
use crate::jni_bridge::{self, JniSafBridge};
use crate::stylus::{AndroidPointers, MotionBatch};
use crate::touch_modifiers::TouchModifiersState;

/// Global shell state shared between `eframe`'s UI thread and JNI callbacks from `VectorCraftActivity`.
pub struct ShellHub {
    pointers: Mutex<AndroidPointers>,
    ime_events: Mutex<Vec<Event>>,
    files: Mutex<Option<Arc<AndroidFiles>>>,
    launch_opens: Mutex<Vec<(PathBuf, String)>>,
    ctx: Mutex<Option<egui::Context>>,
    waker: Mutex<Option<AndroidAppWaker>>,
    safe_area_px: Mutex<[f32; 4]>,
    hardware_keyboard: AtomicBool,
    pause_flush: AtomicBool,
}

static HUB: OnceLock<Arc<ShellHub>> = OnceLock::new();

pub fn hub() -> Arc<ShellHub> {
    Arc::clone(HUB.get_or_init(|| {
        Arc::new(ShellHub {
            pointers: Mutex::new(AndroidPointers::default()),
            ime_events: Mutex::new(Vec::new()),
            files: Mutex::new(None),
            launch_opens: Mutex::new(Vec::new()),
            ctx: Mutex::new(None),
            waker: Mutex::new(None),
            safe_area_px: Mutex::new([0.0; 4]),
            hardware_keyboard: AtomicBool::new(false),
            pause_flush: AtomicBool::new(false),
        })
    }))
}

impl ShellHub {
    pub fn set_waker(&self, waker: AndroidAppWaker) {
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
    }

    pub fn wake(&self) {
        if let Some(ctx) = self.ctx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            ctx.request_repaint();
        }
        if let Some(waker) = self.waker.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            waker.wake();
        }
    }

    pub fn push_motion(&self, batch: MotionBatch) {
        self.pointers.lock().unwrap_or_else(|e| e.into_inner()).push_batch(batch);
        self.wake();
    }

    pub fn push_text_commit(&self, text: String) {
        if !text.is_empty() {
            self.ime_events.lock().unwrap_or_else(|e| e.into_inner()).push(Event::Text(text));
            self.wake();
        }
    }

    pub fn push_key(&self, key_code: i32, pressed: bool, meta_state: i32) {
        let Some(key) = android_key_to_egui(key_code) else {
            return;
        };
        let modifiers = android_meta_to_modifiers(meta_state);
        self.ime_events.lock().unwrap_or_else(|e| e.into_inner()).push(Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        });
        self.wake();
    }

    pub fn set_files(&self, files: Arc<AndroidFiles>) {
        *self.files.lock().unwrap_or_else(|e| e.into_inner()) = Some(files);
    }

    pub fn files(&self) -> Option<Arc<AndroidFiles>> {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn push_launch_opens(&self, pairs: Vec<(PathBuf, String)>) {
        if !pairs.is_empty() {
            self.launch_opens.lock().unwrap_or_else(|e| e.into_inner()).extend(pairs);
            self.wake();
        }
    }

    pub fn take_launch_opens(&self) -> Vec<(PathBuf, String)> {
        std::mem::take(&mut *self.launch_opens.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn set_safe_area_insets(&self, insets_px: [f32; 4]) {
        *self.safe_area_px.lock().unwrap_or_else(|e| e.into_inner()) = insets_px;
        self.wake();
    }

    pub fn set_hardware_keyboard(&self, connected: bool) {
        self.hardware_keyboard.store(connected, Ordering::Relaxed);
        self.wake();
    }

    pub fn hardware_keyboard(&self) -> bool {
        self.hardware_keyboard.load(Ordering::Relaxed)
    }

    pub fn request_pause_flush(&self) {
        self.pause_flush.store(true, Ordering::Relaxed);
        self.wake();
    }

    pub fn take_pause_flush(&self) -> bool {
        self.pause_flush.swap(false, Ordering::Relaxed)
    }
}

/// Start `eframe` on Android with Vulkan (and OpenGL ES fallback) and tablet services.
pub fn run_android(android_app: AndroidApp) -> Result<(), String> {
    let hub = hub();
    hub.set_waker(android_app.create_waker());

    let data_root = android_app.internal_data_path();
    let recovery_dir = data_root.as_ref().map(|p| p.join("recovery"));
    let tm_prefs_path = data_root.as_ref().map(|p| p.join("touch_modifiers.cfg"));
    let prefs_dir = data_root.map(|p| p.join("prefs"));

    let mut wgpu_options = WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(create) = &mut wgpu_options.wgpu_setup {
        create.instance_descriptor.backends = eframe::wgpu::Backends::VULKAN | eframe::wgpu::Backends::GL;
    }

    let options = eframe::NativeOptions { android_app: Some(android_app), wgpu_options, ..Default::default() };

    eframe::run_native(
        "VectorCraft",
        options,
        Box::new(move |cc| {
            let ctx = &cc.egui_ctx;
            *hub.ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());

            let pen = hub.pointers.lock().unwrap_or_else(|e| e.into_inner()).pen_source();
            let spec = InstallSpec::new(craft::host::target::ShellInfo::current(), Arc::new(SystemWindows)).pen(pen.clone());
            embed::install(ctx, spec, &vectorcraft_ui_egui::ui_fonts()).map_err(|e| e.to_string())?;
            egui_extras::install_image_loaders(ctx);
            ctx.all_styles_mut(|s| {
                s.interaction.selectable_labels = false;
            });

            let wake_hub = Arc::clone(&hub);
            let files = Arc::new(AndroidFiles::new(Arc::new(JniSafBridge), Arc::new(move || wake_hub.wake())));
            hub.set_files(Arc::clone(&files));

            let location = match prefs_dir {
                Some(dir) => Location::Dir(dir),
                None => Location::Memory,
            };
            let (store, _) = SettingsStore::<AppSettings>::open_with(OpenOptions::new(location));
            let settings = SharedSettings::new(store);

            let host = Host::builder(AppInfo {
                id: vectorcraft_ui_egui::os_window::SETTINGS_APP_ID,
                name: vectorcraft_ui_egui::os_window::name(),
                version: vectorcraft_ui_egui::os_window::version(),
            })
            .i18n(vectorcraft_ui_egui::i18n::shared())
            .files(Arc::clone(&files) as Arc<dyn craft::host::Files>)
            .build();
            host.clone().install(ctx);

            let services = build_services(files, pen, recovery_dir);
            let mut app = VectorcraftApp::new(Session::new(), services);
            app.host = Arc::new(host);
            let restored_ui = settings.lock().get().ui.clone().sanitized();
            app.ui = restored_ui;
            vectorcraft_ui_egui::prefs_dialog::restore(&mut app);
            app.set_touch_screen(true);
            app.adopt_context(ctx);
            let mut touch_mods = TouchModifiersState::default();
            if let Some(ref p) = tm_prefs_path {
                touch_mods.load_prefs(p);
            }
            touch_mods.set_hardware_keyboard(hub.hardware_keyboard());
            Ok(Box::new(AndroidShell {
                app,
                hub: Arc::clone(&hub),
                settings,
                last_prefs_sample: None,
                ime_open: false,
                touch_mods,
                tm_prefs_path,
                missing_fonts: Vec::new(),
                missing_fonts_dismissed: false,
                last_font_check: None,
            }))
        }),
    )
    .map_err(|e| format!("eframe android error: {e}"))
}

fn build_services(
    files: Arc<AndroidFiles>,
    pen: craft::ui::runtime::pen::PenSource,
    recovery_dir: Option<PathBuf>,
) -> Services {
    let write_files = Arc::clone(&files);
    let download_files = Arc::clone(&files);
    let recovery_store: Option<Arc<dyn RecoveryStore>> =
        recovery_dir.map(|dir| Arc::new(FolderStore::new(dir)) as Arc<dyn RecoveryStore>);

    Services {
        clipboard: Some(Box::new(AndroidClipboard::default())),
        pen: Some(pen),
        read: Some(Box::new(|p: &str| std::fs::read(p).map_err(|e| e.to_string()))),
        read_head: Some(Box::new(read_head)),
        write: Some(Box::new(move |p: &str, bytes: &[u8]| {
            write_files.write_bytes(Path::new(p), bytes).map_err(|e| e.to_string())
        })),
        exists: Some(Arc::new(|p: &str| Path::new(p).exists())),
        download: Some(Box::new(move |name: &str, bytes: &[u8]| download_files.save_detached(name, bytes.to_vec()))),
        recovery_store,
        ..Default::default()
    }
}

fn read_head(path: &str, max: usize) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(max.min(64 * 1024));
    file.take(max as u64).read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

struct AndroidShell {
    app: VectorcraftApp,
    hub: Arc<ShellHub>,
    settings: SharedSettings<AppSettings>,
    last_prefs_sample: Option<Instant>,
    ime_open: bool,
    touch_mods: TouchModifiersState,
    tm_prefs_path: Option<PathBuf>,
    missing_fonts: Vec<String>,
    missing_fonts_dismissed: bool,
    last_font_check: Option<Instant>,
}

impl AndroidShell {
    fn drain_launch_opens(&mut self) {
        let queued = self.hub.take_launch_opens();
        if queued.is_empty() {
            return;
        }
        let files = self.hub.files();
        for (path, uri) in queued {
            if let Some(f) = &files {
                f.register_uri_mapping(path.clone(), uri);
            }
            if let Some(path_str) = path.to_str() {
                let _ = vectorcraft_ui_egui::io::open_reporting(&mut self.app, path_str);
            }
        }
    }

    fn tick_preferences(&mut self) {
        let now = Instant::now();
        let confirmed = self.app.take_prefs_changed();
        let due = confirmed || self.last_prefs_sample.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2));
        let mut store = self.settings.lock();
        if due {
            self.last_prefs_sample = Some(now);
            if store.is_persistent() {
                store.set(from_app(&self.app));
            }
        }
        store.tick(now);
    }

    fn flush_preferences(&self) {
        let mut store = self.settings.lock();
        if store.is_persistent() {
            store.set(from_app(&self.app));
            let _ = store.flush();
        }
    }
}

impl eframe::App for AndroidShell {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_launch_opens();
        if self.hub.take_pause_flush() {
            if let Some(ref p) = self.tm_prefs_path {
                self.touch_mods.save_prefs(p);
            }
            self.flush_preferences();
        }
        self.app.tick(ctx);
        embed::logic(ctx, || self.app.close_decision());
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let ppp = ctx.pixels_per_point();
        let scale = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
        let [l, t, r, b] = *self.hub.safe_area_px.lock().unwrap_or_else(|e| e.into_inner());
        raw.safe_area_insets = Some(egui::SafeAreaInsets(egui::epaint::MarginF32 {
            left: l / scale,
            top: t / scale,
            right: r / scale,
            bottom: b / scale,
        }));
        let (mut ptr_events, radial_pos, ptr_haptics) = {
            let mut p = self.hub.pointers.lock().unwrap_or_else(|e| e.into_inner());
            let evs = p.drain_events(ppp);
            let rad = p.take_radial_trigger();
            let haps = p.take_haptics();
            (evs, rad, haps)
        };
        raw.events.append(&mut ptr_events);
        if let Some(pos) = radial_pos {
            self.touch_mods.toggle_radial(pos);
        }
        for kind in ptr_haptics {
            jni_bridge::perform_haptic(kind);
        }
        let mut ime = self.hub.ime_events.lock().unwrap_or_else(|e| e.into_inner());
        raw.events.append(&mut *ime);
        drop(ime);

        self.touch_mods.set_hardware_keyboard(self.hub.hardware_keyboard());
        self.touch_mods.apply_to_raw_input(raw);
        self.app.raw_input(ctx, raw);
        embed::before_input(ctx, |out| self.app.frame_input(out));
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let narrow = ui.ctx().content_rect().width() < 860.0;
        self.touch_mods.compact = narrow;
        ui.ctx().all_styles_mut(|s| {
            s.interaction.selectable_labels = false;
            s.interaction.resize_grab_radius_side = 12.0;
            s.interaction.resize_grab_radius_corner = 16.0;
            s.spacing.interact_size.y = s.spacing.interact_size.y.max(if narrow { 25.0 } else { 28.0 });
            s.spacing.scroll.bar_width = if narrow { 10.0 } else { 12.0 };
            s.spacing.scroll.floating_width = if narrow { 8.0 } else { 10.0 };
        });
        embed::before_ui(ui.ctx(), frame);
        let remaining = self.touch_mods.show_docked(ui, ui.max_rect());
        let mut app_ui = ui.new_child(egui::UiBuilder::new().max_rect(remaining).id_salt("vc_app_body"));
        self.app.ui(&mut app_ui);
        self.touch_mods.show_overlay(ui.ctx(), ui.visuals());
        for kind in self.touch_mods.take_haptics() {
            jni_bridge::perform_haptic(kind);
        }
        if self.touch_mods.font_folder_requested {
            self.touch_mods.font_folder_requested = false;
            jni_bridge::open_shared_fonts_picker();
        }
        if let Some(action) = self.touch_mods.link_action_requested.take() {
            jni_bridge::handle_link_action(action);
        }
        if self.touch_mods.dirty
            && let Some(ref p) = self.tm_prefs_path
        {
            self.touch_mods.save_prefs(p);
        }
        self.tick_preferences();

        let now = Instant::now();
        if self.last_font_check.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2)) {
            self.last_font_check = Some(now);
            let mut found = Vec::new();
            if let Some(st) = self.app.session.active() {
                for mf in vectorcraft_engine::cmd::fontfiles::missing_fonts(&st.doc) {
                    if !found.contains(&mf.family) {
                        found.push(mf.family);
                    }
                    if found.len() >= 6 {
                        break;
                    }
                }
            }
            if found != self.missing_fonts {
                self.missing_fonts = found;
                self.missing_fonts_dismissed = false;
            }
        }
        if !self.missing_fonts.is_empty() && !self.missing_fonts_dismissed {
            self.draw_missing_fonts_banner(ui.ctx());
        }

        let egui_wants_kb = ui.ctx().egui_wants_keyboard_input();
        let hw_kb = self.hub.hardware_keyboard();
        let (wants_ime, copied) = ui.ctx().output(|o| {
            let copied = o.commands.iter().find_map(|cmd| match cmd {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            });
            ((o.ime.is_some() || egui_wants_kb) && !hw_kb, copied)
        });
        if let Some(text) = copied {
            let _ = jni_bridge::set_clipboard_text(&text);
        }
        if wants_ime != self.ime_open {
            self.ime_open = wants_ime;
            jni_bridge::set_soft_keyboard_visible(wants_ime);
        }
        if self.hub.pointers.lock().unwrap_or_else(|e| e.into_inner()).has_pending_timer() {
            ui.ctx().request_repaint_after(Duration::from_millis(20));
        }
    }

    fn on_exit(&mut self) {
        self.flush_preferences();
    }
}

impl AndroidShell {
    fn draw_missing_fonts_banner(&mut self, ctx: &egui::Context) {
        let names = self.missing_fonts.join(", ");
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("vc_missing_fonts_banner"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2((screen.max.x - 360.0).max(12.0), screen.min.y + 52.0))
            .interactable(true)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(38, 28, 12, 242))
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(245, 158, 11)))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(340.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(format!("Fontes faltando: {names}"))
                                    .size(11.5)
                                    .color(egui::Color32::from_rgb(254, 243, 199)),
                            );
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui.small_button("Instalar no CraftLauncher").clicked() {
                                jni_bridge::handle_link_action(3);
                            }
                            if ui.small_button("Fechar").clicked() {
                                self.missing_fonts_dismissed = true;
                            }
                        });
                    });
            });
    }
}

#[derive(Default)]
struct AndroidClipboard {
    fallback: Vec<Flavor>,
}

impl ClipboardBackend for AndroidClipboard {
    fn write(&mut self, flavors: &[Flavor]) -> Result<usize, ClipboardError> {
        self.fallback = flavors.to_vec();
        if let Some(text) = flavors.iter().find(|f| f.mime == TEXT) {
            let s = String::from_utf8_lossy(&text.data).into_owned();
            let _ = jni_bridge::set_clipboard_text(&s);
        }
        Ok(0)
    }

    fn read(&mut self, mimes: &[&str], limit: u64) -> Result<Option<Flavor>, ClipboardError> {
        for &mime in mimes {
            if let Some(f) = self.fallback.iter().find(|f| f.mime == mime && (f.data.len() as u64) <= limit) {
                return Ok(Some(f.clone()));
            }
            if mime == TEXT
                && let Some(text) = jni_bridge::get_clipboard_text()
            {
                let bytes = text.into_bytes();
                if (bytes.len() as u64) <= limit {
                    return Ok(Some(Flavor::new(TEXT, bytes)));
                }
            }
        }
        Ok(None)
    }

    fn read_image(&mut self, _limit: u64) -> Result<Option<ClipboardImage>, ClipboardError> {
        Ok(None)
    }

    fn read_files(&mut self, _limit: usize) -> Result<Option<Vec<PathBuf>>, ClipboardError> {
        Ok(None)
    }

    fn has(&mut self, mimes: &[&str]) -> bool {
        mimes.iter().any(|m| self.fallback.iter().any(|f| f.mime == *m) || (*m == TEXT && jni_bridge::get_clipboard_text().is_some()))
    }
}

fn android_meta_to_modifiers(meta: i32) -> Modifiers {
    const META_ALT_ON: i32 = 0x02;
    const META_SHIFT_ON: i32 = 0x01;
    const META_CTRL_ON: i32 = 0x1000;
    let shift = (meta & META_SHIFT_ON) != 0;
    let alt = (meta & META_ALT_ON) != 0;
    let ctrl = (meta & META_CTRL_ON) != 0;
    Modifiers { alt, ctrl, shift, mac_cmd: ctrl, command: ctrl }
}

fn android_key_to_egui(code: i32) -> Option<Key> {
    match code {
        67 => Some(Key::Backspace),
        66 | 160 => Some(Key::Enter),
        61 => Some(Key::Tab),
        62 => Some(Key::Space),
        111 => Some(Key::Escape),
        112 => Some(Key::Delete),
        19 => Some(Key::ArrowUp),
        20 => Some(Key::ArrowDown),
        21 => Some(Key::ArrowLeft),
        22 => Some(Key::ArrowRight),
        55 => Some(Key::Comma),
        56 => Some(Key::Period),
        69 => Some(Key::Minus),
        70 => Some(Key::Equals),
        71 => Some(Key::OpenBracket),
        72 => Some(Key::CloseBracket),
        73 => Some(Key::Backslash),
        74 => Some(Key::Semicolon),
        75 => Some(Key::Quote),
        76 => Some(Key::Slash),
        81 => Some(Key::Plus),
        92 => Some(Key::PageUp),
        93 => Some(Key::PageDown),
        131..=142 => function_key((code - 131) as u8),
        122 => Some(Key::Home),
        123 => Some(Key::End),
        29..=54 => letter_key((code - 29) as u8),
        7..=16 => digit_key((code - 7) as u8),
        _ => None,
    }
}

fn letter_key(offset: u8) -> Option<Key> {
    match offset {
        0 => Some(Key::A),
        1 => Some(Key::B),
        2 => Some(Key::C),
        3 => Some(Key::D),
        4 => Some(Key::E),
        5 => Some(Key::F),
        6 => Some(Key::G),
        7 => Some(Key::H),
        8 => Some(Key::I),
        9 => Some(Key::J),
        10 => Some(Key::K),
        11 => Some(Key::L),
        12 => Some(Key::M),
        13 => Some(Key::N),
        14 => Some(Key::O),
        15 => Some(Key::P),
        16 => Some(Key::Q),
        17 => Some(Key::R),
        18 => Some(Key::S),
        19 => Some(Key::T),
        20 => Some(Key::U),
        21 => Some(Key::V),
        22 => Some(Key::W),
        23 => Some(Key::X),
        24 => Some(Key::Y),
        25 => Some(Key::Z),
        _ => None,
    }
}


fn function_key(offset: u8) -> Option<Key> {
    const FKEYS: [Key; 12] = [
        Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6,
        Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12,
    ];
    FKEYS.get(offset as usize).copied()
}

fn digit_key(offset: u8) -> Option<Key> {
    match offset {
        0 => Some(Key::Num0),
        1 => Some(Key::Num1),
        2 => Some(Key::Num2),
        3 => Some(Key::Num3),
        4 => Some(Key::Num4),
        5 => Some(Key::Num5),
        6 => Some(Key::Num6),
        7 => Some(Key::Num7),
        8 => Some(Key::Num8),
        9 => Some(Key::Num9),
        _ => None,
    }
}
