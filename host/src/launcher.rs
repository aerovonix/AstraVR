//! The VR launcher: an egui UI rendered into the floating panel's texture.
//!
//! Layout follows the "Astra Link" concept: a navigation rail on the left, a status bar on
//! top, and pages for Home, Library, Apps, Headset, Stream and Settings. Every number shown
//! is live; features that do not exist yet are labelled "Planned" rather than faked.

use crate::{
    android::SharedApps,
    session::{Codec, Headset, HeadsetAction, StreamPrefs},
    ui::Scene,
};
use egui::{
    epaint::CornerRadius, pos2, text::LayoutJob, vec2, Align2, Color32, FontFamily, FontId,
    Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, TextureHandle, TextureId,
    TextureOptions, Ui, UiBuilder, Vec2,
};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

/// Logical size of the panel in egui points (the main card plus the window bar under it),
/// and the render scale (texture px per point).
pub const SIZE: Vec2 = vec2(1000.0, 772.0);
const CARD_H: f32 = 620.0;
/// The window bar under the card: back, grab handle, close.
/// The dock of open windows, floating between the card and its bar.
const DOCK: Rect = Rect { min: pos2(0.0, 634.0), max: pos2(1000.0, 704.0) };
const BAR: Rect = Rect { min: pos2(310.0, 716.0), max: pos2(690.0, 768.0) };
const HANDLE: Rect = Rect { min: pos2(386.0, 716.0), max: pos2(614.0, 768.0) };
pub const PPP: f32 = 1.6;
pub const TEX_W: u32 = (SIZE.x * PPP) as u32;
pub const TEX_H: u32 = (SIZE.y * PPP) as u32;

// Palette (sRGB): deep space navy with violet and sky-blue accents.
const BG: Color32 = Color32::from_rgb(14, 14, 40);
const CARD: Color32 = Color32::from_rgba_premultiplied(24, 26, 66, 235);
const CARD_HI: Color32 = Color32::from_rgb(40, 42, 104);
const BORDER: Color32 = Color32::from_rgba_premultiplied(70, 72, 150, 160);
const ACCENT: Color32 = Color32::from_rgb(124, 108, 255);
const SKY: Color32 = Color32::from_rgb(96, 170, 255);
const TEXT: Color32 = Color32::from_rgb(236, 238, 255);
const DIM: Color32 = Color32::from_rgb(150, 156, 205);
const FAINT: Color32 = Color32::from_rgb(98, 102, 150);
const GREEN: Color32 = Color32::from_rgb(74, 222, 128);
const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
const RED: Color32 = Color32::from_rgb(248, 113, 113);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Library,
    Apps,
    Headset,
    Stream,
    Settings,
}

const PAGES: [(Page, Icon, &str); 6] = [
    (Page::Home, Icon::Home, "Home"),
    (Page::Library, Icon::Library, "Library"),
    (Page::Apps, Icon::Apps, "Apps"),
    (Page::Headset, Icon::Headset, "Headset"),
    (Page::Stream, Icon::Stream, "Stream"),
    (Page::Settings, Icon::Settings, "Settings"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppTab {
    All,
    Games,
    Cardboard,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibTab {
    All,
    Vr,
    Cardboard,
    Pc,
}

/// Live state shown in the launcher, filled in by the main loop.
#[derive(Default)]
pub struct Status {
    pub connected: bool,
    /// "USB" or "Wi-Fi".
    pub link: &'static str,
    pub headset_battery: Option<f32>,
    pub hand_battery: [Option<f32>; 2],
    pub hands_tracked: [bool; 2],
    pub tablet_battery: Option<u8>,
    pub eye_size: (u32, u32),
    pub hz: f32,
    pub fps: f32,
    pub bitrate_mbps: f32,
    pub frame_ms: f32,
    pub frame_hist: VecDeque<f32>,
    pub ipd_mm: f32,
    pub fov_deg: (f32, f32),
    pub gpu: String,
    pub encoder: String,
    /// The window helper is connected, so apps open in VR windows.
    pub wm_ready: bool,
    pub windows: Vec<WindowInfo>,
    /// Every headset ALVR knows, allowed or waiting.
    pub headsets: Vec<Headset>,
    /// What the connected (or last connected) headset offers.
    pub headset: Option<alvr_server_core::HeadsetInfo>,
    /// This device, e.g. "Samsung SM-X910".
    pub device_model: String,
    /// Why the window helper isn't running, from the Shizuku starter ("" if unknown).
    pub helper_note: String,
    /// This device's encoders, in `Codec::ALL` order: top bitrate in Mbps (0: none).
    pub enc_max_mbps: [u32; 3],
    /// For the connected headset: the largest resolution scale each encoder can deliver at
    /// each refresh rate the headset offers, as (codec index, Hz, scale).
    pub enc_max_scale: Vec<(usize, f32, f32)>,
}

#[derive(Clone)]
pub struct WindowInfo {
    pub id: u32,
    pub label: String,
    pub package: String,
    pub minimized: bool,
    /// The one typed into and acted on last.
    pub focused: bool,
}

/// What the launcher asks the main loop to do.
pub enum Command {
    SetScene(Scene),
    Recenter,
    Hide,
    LaunchApp { package: String, activity: String, label: String },
    /// Save and apply; the stream's shape changed, so the headset reconnects.
    ApplyStream(StreamPrefs),
    /// Save and apply settings that need no reconnect.
    SavePrefs(StreamPrefs),
    Headset(HeadsetAction),
    FocusWindow(u32),
    MinimizeWindow(u32),
    CloseWindow(u32),
    TestHaptics,
    /// Restart AstraVR (Settings).
    Restart,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub haptics: bool,
    /// Interface sounds in the headset.
    pub ui_sounds: bool,
    /// App windows bend around the user.
    pub curved_windows: bool,
    /// Harbor music and ambience, streamed to the headset.
    pub env_sound: bool,
    pub env_volume: f32,
    pub panel_distance: f32,
    pub recenter_on_open: bool,
    pub scene: Scene,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            haptics: true,
            ui_sounds: true,
            curved_windows: true,
            env_sound: true,
            env_volume: 0.6,
            panel_distance: 1.7,
            recenter_on_open: true,
            scene: Scene::Harbor,
        }
    }
}

impl Settings {
    fn path(dir: &std::path::Path) -> std::path::PathBuf {
        dir.join("launcher.json")
    }

    /// Settings from `launcher.json`; missing or unreadable fields keep their defaults.
    pub fn load(dir: Option<&std::path::Path>) -> Self {
        let d = Self::default();
        let Some(v) = dir
            .and_then(|dir| std::fs::read_to_string(Self::path(dir)).ok())
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        else {
            return d;
        };
        let b = |k: &str, def: bool| v[k].as_bool().unwrap_or(def);
        let f = |k: &str, def: f32, lo: f32, hi: f32| v[k].as_f64().map_or(def, |x| (x as f32).clamp(lo, hi));
        Self {
            haptics: b("haptics", d.haptics),
            ui_sounds: b("ui_sounds", d.ui_sounds),
            curved_windows: b("curved_windows", d.curved_windows),
            env_sound: b("env_sound", d.env_sound),
            env_volume: f("env_volume", d.env_volume, 0.0, 1.0),
            panel_distance: f("panel_distance", d.panel_distance, 1.0, 2.5),
            recenter_on_open: b("recenter_on_open", d.recenter_on_open),
            scene: if v["scene"].as_str() == Some("grid") { Scene::Grid } else { Scene::Harbor },
        }
    }

    pub fn save(&self, dir: Option<&std::path::Path>) {
        let Some(dir) = dir else { return };
        let v = serde_json::json!({
            "haptics": self.haptics, "ui_sounds": self.ui_sounds, "curved_windows": self.curved_windows,
            "env_sound": self.env_sound, "env_volume": self.env_volume, "panel_distance": self.panel_distance,
            "recenter_on_open": self.recenter_on_open,
            "scene": match self.scene { Scene::Harbor => "harbor", Scene::Grid => "grid" },
        });
        if let Err(e) = std::fs::write(Self::path(dir), serde_json::to_string_pretty(&v).unwrap()) {
            log::warn!("could not save launcher.json: {e}");
        }
    }
}

/// Pointer state for this frame, from the active controller's laser.
#[derive(Default)]
pub struct PointerInput {
    /// Where the laser meets the panel, 0..1 from the top-left.
    pub uv: Option<(f32, f32)>,
    /// Trigger value of the pointing hand (0..1).
    pub trigger: f32,
    /// A / X pressed this frame (a click without dragging).
    pub click: bool,
    /// B / Y pressed this frame.
    pub back: bool,
    /// Thumbstick Y (-1..1).
    pub scroll: f32,
    /// A finger on the tablet screen rather than a laser: no smoothing, no grabbing.
    pub touch: bool,
}

pub struct PanelOutput {
    pub primitives: Vec<egui::ClippedPrimitive>,
    pub textures_delta: egui::TexturesDelta,
    pub pixels_per_point: f32,
}

pub struct Launcher {
    ctx: egui::Context,
    page: Page,
    app_tab: AppTab,
    lib_tab: LibTab,
    apps: SharedApps,
    icons: HashMap<String, TextureHandle>,
    /// The app list generation the icons are for.
    icons_generation: u64,
    thumb: Option<TextureId>,
    pointer: Option<Pos2>,
    /// Low-pass filtered laser position (hand tremor is several points at 2 m).
    smoothed: Option<Pos2>,
    /// Where the trigger went down; the pointer stays there until it clearly moves away,
    /// so a press and release counts as a click rather than a tiny drag.
    press_at: Option<Pos2>,
    press_released_lock: bool,
    button_down: bool,
    release_next: bool,
    history: Vec<Page>,
    /// The grab handle is held: the main loop moves the panel with the laser.
    pub grabbing: bool,
    pub prefs: StreamPrefs,
    pending: StreamPrefs,
    start: Instant,
    repaint_at: Instant,
    commands: Vec<Command>,
    toast: Option<(String, Instant)>,
    /// True while the pointer is over something clickable.
    pub hovering_clickable: bool,
    pub settings: Settings,
    wm_ready: bool,
    helper_note: String,
    keypad: Option<Keypad>,
    /// Sounds for outcomes the main loop can't see (a typed address was wrong...).
    sounds: Vec<crate::audio::Sfx>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyField {
    HeadsetIp,
    StreamPort,
}

struct Keypad {
    field: KeyField,
    text: String,
    error: bool,
}

impl Launcher {
    pub fn new(apps: SharedApps, thumb: Option<TextureId>, prefs: StreamPrefs, settings: Settings) -> Self {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        install_style(&ctx);
        Self {
            ctx,
            page: Page::Home,
            app_tab: AppTab::All,
            lib_tab: LibTab::All,
            apps,
            icons: HashMap::new(),
            icons_generation: 0,
            thumb,
            pointer: None,
            smoothed: None,
            press_at: None,
            press_released_lock: false,
            button_down: false,
            release_next: false,
            history: Vec::new(),
            grabbing: false,
            prefs,
            pending: prefs,
            start: Instant::now(),
            repaint_at: Instant::now(),
            commands: Vec::new(),
            toast: None,
            hovering_clickable: false,
            wm_ready: false,
            helper_note: String::new(),
            keypad: None,
            sounds: Vec::new(),
            settings,
        }
    }

    pub fn push_command(&mut self, c: Command) {
        self.commands.push(c);
    }

    pub fn take_sounds(&mut self) -> Vec<crate::audio::Sfx> {
        std::mem::take(&mut self.sounds)
    }

    pub fn has_commands(&self) -> bool {
        !self.commands.is_empty()
    }

    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.commands)
    }

    /// Feeds input and, when anything changed (or stats need refreshing), lays the UI out
    /// again. Returns the geometry to paint, or None to keep the last panel image.
    pub fn frame(&mut self, input: &PointerInput, status: &Status) -> Option<PanelOutput> {
        use egui::{Event, Modifiers, MouseWheelUnit, PointerButton};
        let mut events = Vec::new();
        let raw_pos = input.uv.map(|(u, v)| pos2(u * SIZE.x, v * SIZE.y));
        // Trigger with hysteresis: down above 0.55, up below 0.35.
        let down = if self.button_down { input.trigger > 0.35 } else { input.trigger > 0.55 };

        // Smooth the laser: heavy when nearly still (tremor), light when moving fast.
        let pos = raw_pos.map(|p| {
            let s = match self.smoothed {
                Some(_) if input.touch => p,
                Some(prev) => {
                    let d = prev.distance(p);
                    let a = (d / 40.0).clamp(0.18, 1.0);
                    prev + (p - prev) * a
                }
                None => p,
            };
            self.smoothed = Some(s);
            s
        });
        if raw_pos.is_none() {
            self.smoothed = None;
        }
        // While pressed (and not grabbing the bar), hold the pointer where the press began
        // until it moves clearly away, which then becomes a drag (e.g. scrolling a list).
        let pos = match (pos, self.press_at) {
            (Some(p), Some(at)) if self.button_down && !self.grabbing => {
                if !self.press_released_lock && p.distance(at) < 22.0 {
                    Some(at)
                } else {
                    self.press_released_lock = true;
                    Some(p)
                }
            }
            (p, _) => p,
        };

        if self.release_next {
            if let Some(p) = self.pointer {
                events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
            }
            self.release_next = false;
        }
        if input.back {
            self.go_back();
            self.repaint_at = Instant::now();
        }
        match pos {
            Some(p) => {
                if self.pointer.is_none_or(|old| old.distance(p) > 0.05) {
                    events.push(Event::PointerMoved(p));
                    self.pointer = Some(p);
                }
                if down != self.button_down {
                    if down {
                        self.press_at = Some(p);
                        self.press_released_lock = false;
                        self.grabbing = !input.touch && HANDLE.contains(p);
                    } else {
                        self.press_at = None;
                        self.grabbing = false;
                    }
                    events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE });
                    self.button_down = down;
                }
                if input.click && !self.button_down {
                    events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
                    self.release_next = true;
                }
                if input.scroll.abs() > 0.25 && !self.grabbing {
                    events.push(Event::MouseWheel {
                        unit: MouseWheelUnit::Point,
                        delta: vec2(0.0, input.scroll * 14.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: Modifiers::NONE,
                    });
                }
            }
            None => {
                if self.grabbing && down {
                    // Keep grabbing even if the laser slips off the bar for a moment.
                } else if let Some(p) = self.pointer.take() {
                    if self.button_down {
                        events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
                        self.button_down = false;
                    }
                    self.grabbing = false;
                    self.press_at = None;
                    events.push(Event::PointerGone);
                }
            }
        }
        if !down && self.grabbing {
            self.grabbing = false;
            self.button_down = false;
        }

        // Live numbers refresh twice a second; otherwise only on input or animation.
        let now = Instant::now();
        let stats_due = now >= self.repaint_at || self.icons_pending();
        if events.is_empty() && !stats_due {
            return None;
        }

        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
            time: Some(self.start.elapsed().as_secs_f64()),
            max_texture_side: Some(4096),
            events,
            ..Default::default()
        };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(PPP);

        self.wm_ready = status.wm_ready;
        if self.helper_note != status.helper_note {
            self.helper_note = status.helper_note.clone();
        }
        let ctx = self.ctx.clone();
        let full = ctx.run_ui(raw, |ui| self.draw(ui, status));
        self.hovering_clickable = full.platform_output.cursor_icon == egui::CursorIcon::PointingHand;
        let delay = full
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |v| v.repaint_delay);
        self.repaint_at = now + delay.min(Duration::from_millis(500));
        Some(PanelOutput {
            primitives: ctx.tessellate(full.shapes, full.pixels_per_point),
            textures_delta: full.textures_delta,
            pixels_per_point: full.pixels_per_point,
        })
    }

    fn go(&mut self, page: Page) {
        if page != self.page {
            self.history.push(self.page);
            if self.history.len() > 20 {
                self.history.remove(0);
            }
            self.page = page;
        }
    }

    fn go_back(&mut self) {
        if let Some(p) = self.history.pop() {
            self.page = p;
        }
    }

    fn icons_pending(&self) -> bool {
        crate::android::APPS_GENERATION.load(std::sync::atomic::Ordering::Relaxed) != self.icons_generation
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    // ------------------------------------------------------------ layout

    fn draw(&mut self, ui: &mut Ui, st: &Status) {
        self.load_icons(ui.ctx());
        let full = Rect::from_min_size(Pos2::ZERO, vec2(SIZE.x, CARD_H));
        paint_background(ui.painter(), full);
        self.window_bar(ui);

        let rail = Rect::from_min_max(full.min, pos2(96.0, full.max.y));
        let top = Rect::from_min_max(pos2(rail.max.x + 8.0, 0.0), pos2(full.max.x - 24.0, 72.0));
        let content = Rect::from_min_max(pos2(rail.max.x + 8.0, top.max.y + 4.0), pos2(full.max.x - 24.0, full.max.y - 22.0));

        self.rail(ui, rail);
        self.top_bar(ui, top, st);
        ui.scope_builder(UiBuilder::new().max_rect(content), |ui| match self.page {
            Page::Home => self.home(ui, st),
            Page::Library => self.library(ui),
            Page::Apps => self.apps_page(ui),
            Page::Headset => self.headset(ui, st),
            Page::Stream => self.stream(ui, st),
            Page::Settings => self.settings_page(ui, st),
        });
        if self.keypad.is_some() {
            self.keypad(ui, content);
        }
        self.dock(ui, st);

        if let Some((msg, at)) = &self.toast {
            let age = at.elapsed().as_secs_f32();
            if age < 4.0 {
                let a = ((4.0 - age) * 2.0).min(1.0);
                let p = ui.painter();
                let galley = p.layout_no_wrap(msg.clone(), FontId::proportional(18.0), TEXT.gamma_multiply(a));
                let r = Rect::from_center_size(pos2(content.center().x, full.max.y - 46.0), galley.size() + vec2(40.0, 22.0));
                p.rect(r, 22.0, Color32::from_rgb(34, 30, 92).gamma_multiply(0.96 * a), Stroke::new(1.0, ACCENT.gamma_multiply(a)), StrokeKind::Inside);
                p.galley(r.center() - galley.size() / 2.0, galley, TEXT);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            } else {
                self.toast = None;
            }
        }
    }

    /// Back · grab handle · close, floating under the card like a desktop window's bar.
    /// Every open window, under the card on every page: tap one to bring it in front of you
    /// (a put-away one comes back), tap the one in front to put it away, × closes it.
    fn dock(&mut self, ui: &mut Ui, st: &Status) {
        if st.windows.is_empty() {
            return;
        }
        let (item, gap, pad) = (60.0, 6.0, 7.0);
        let n = st.windows.len().min(12);
        let width = n as f32 * item + (n - 1) as f32 * gap + 2.0 * pad;
        let strip = Rect::from_center_size(pos2(SIZE.x / 2.0, DOCK.center().y), vec2(width, item + 2.0 * pad));
        let p = ui.painter().clone();
        p.rect(strip, 22.0, CARD, Stroke::new(1.0, BORDER), StrokeKind::Inside);
        let mut label: Option<(Rect, &str)> = None;
        for (i, w) in st.windows.iter().take(n).enumerate() {
            let r = Rect::from_min_size(pos2(strip.min.x + pad + i as f32 * (item + gap), strip.min.y + pad), vec2(item, item));
            let resp = ui.interact(r, egui::Id::new(("dock", w.id)), Sense::click());
            let x_rect = Rect::from_center_size(r.right_top() + vec2(-9.0, 9.0), vec2(20.0, 20.0));
            let x_resp = ui.interact(x_rect, egui::Id::new(("dock-x", w.id)), Sense::click());
            let hovered = resp.hovered() || x_resp.hovered();
            let h = ui.ctx().animate_bool_with_time(resp.id, hovered, 0.12);
            if h > 0.0 {
                p.rect_filled(r, 16.0, CARD_HI.gamma_multiply(h));
            }
            // Put away: faded. In front and acted on: an accent bar under it.
            let fade = if w.minimized { 0.4 } else { 1.0 };
            let icon = Rect::from_center_size(r.center() - vec2(0.0, 3.0), vec2(40.0, 40.0) * (1.0 + 0.05 * h));
            if let Some(t) = self.icons.get(&w.package) {
                egui::Image::new((t.id(), icon.size())).tint(Color32::WHITE.gamma_multiply(fade)).paint_at(ui, icon);
            } else {
                p.circle_filled(icon.center(), 19.0, ACCENT.gamma_multiply(0.5 * fade));
                let initial: String = w.label.chars().take(1).collect();
                p.text(icon.center(), Align2::CENTER_CENTER, initial, FontId::new(20.0, bold()), TEXT.gamma_multiply(fade));
            }
            let mark = pos2(r.center().x, r.max.y - 5.0);
            if w.focused && !w.minimized {
                p.rect_filled(Rect::from_center_size(mark, vec2(18.0, 3.0)), 1.5, ACCENT);
            } else if !w.minimized {
                p.circle_filled(mark, 2.0, DIM);
            }
            if hovered {
                let xh = ui.ctx().animate_bool_with_time(x_resp.id, x_resp.hovered(), 0.1);
                p.circle_filled(x_rect.center(), 9.0, mix(CARD_HI, RED, 0.4 + 0.6 * xh));
                let m = x_rect.center();
                p.line_segment([m + vec2(-3.5, -3.5), m + vec2(3.5, 3.5)], Stroke::new(1.8, TEXT));
                p.line_segment([m + vec2(-3.5, 3.5), m + vec2(3.5, -3.5)], Stroke::new(1.8, TEXT));
                label = Some((r, &w.label));
            }
            if x_resp.clicked() {
                self.commands.push(Command::CloseWindow(w.id));
            } else if resp.clicked() {
                self.commands.push(if w.focused && !w.minimized { Command::MinimizeWindow(w.id) } else { Command::FocusWindow(w.id) });
            }
        }
        // The hovered window's name, above it.
        if let Some((r, text)) = label {
            let g = p.layout_job(truncated(text, FontId::proportional(15.0), TEXT, 260.0));
            let tip = Rect::from_center_size(pos2(r.center().x, strip.min.y - 20.0), g.size() + vec2(22.0, 12.0));
            p.rect(tip, 12.0, Color32::from_rgb(34, 30, 92).gamma_multiply(0.97), Stroke::new(1.0, BORDER), StrokeKind::Inside);
            p.galley(tip.center() - g.size() / 2.0, g, TEXT);
        }
    }

    fn window_bar(&mut self, ui: &mut Ui) {
        let p = ui.painter().clone();
        p.rect(BAR, 26.0, CARD, Stroke::new(1.0, BORDER), StrokeKind::Inside);
        let back = Rect::from_min_max(BAR.min, pos2(HANDLE.min.x, BAR.max.y));
        let close = Rect::from_min_max(pos2(HANDLE.max.x, BAR.min.y), BAR.max);
        let can_back = !self.history.is_empty();
        let r = ui.interact(back, egui::Id::new("bar-back"), if can_back { Sense::click() } else { Sense::hover() });
        let h = ui.ctx().animate_bool_with_time(r.id, r.hovered() && can_back, 0.12);
        if h > 0.0 {
            p.rect_filled(back.shrink(5.0), 21.0, CARD_HI.gamma_multiply(h));
        }
        let c = if can_back { mix(DIM, TEXT, h) } else { FAINT };
        let m = back.center();
        p.add(Shape::line(vec![m + vec2(6.0, -10.0), m + vec2(-6.0, 0.0), m + vec2(6.0, 10.0)], Stroke::new(3.0, c)));
        if r.clicked() {
            self.go_back();
        }
        let hh = HANDLE.contains(self.pointer.unwrap_or(Pos2::ZERO)) || self.grabbing;
        let grip = Rect::from_center_size(HANDLE.center(), vec2(if self.grabbing { 150.0 } else { 120.0 }, 8.0));
        p.rect_filled(grip, 4.0, if self.grabbing { ACCENT } else if hh { TEXT } else { DIM });
        let r = ui.interact(close, egui::Id::new("bar-close"), Sense::click());
        let h = ui.ctx().animate_bool_with_time(r.id, r.hovered(), 0.12);
        if h > 0.0 {
            p.rect_filled(close.shrink(5.0), 21.0, RED.gamma_multiply(0.35 * h));
        }
        let m = close.center();
        let c = mix(DIM, TEXT, h);
        p.line_segment([m + vec2(-8.0, -8.0), m + vec2(8.0, 8.0)], Stroke::new(3.0, c));
        p.line_segment([m + vec2(-8.0, 8.0), m + vec2(8.0, -8.0)], Stroke::new(3.0, c));
        if r.clicked() {
            self.commands.push(Command::Hide);
        }
    }

    fn rail(&mut self, ui: &mut Ui, rect: Rect) {
        let p = ui.painter().clone();
        draw_icon(&p, Icon::Star, pos2(rect.center().x, 42.0), 30.0, ACCENT);
        let mut y = 96.0;
        for (page, icon, label) in PAGES {
            let r = Rect::from_center_size(pos2(rect.center().x, y + 34.0), vec2(76.0, 70.0));
            let resp = ui.interact(r, egui::Id::new(("nav", label)), Sense::click());
            let selected = self.page == page;
            let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
            if selected {
                p.rect_filled(r, 16.0, ACCENT.gamma_multiply(0.28));
                p.rect_filled(Rect::from_min_size(pos2(rect.min.x + 4.0, r.min.y + 14.0), vec2(4.0, 42.0)), 2.0, ACCENT);
            } else if hover > 0.0 {
                p.rect_filled(r, 16.0, CARD_HI.gamma_multiply(0.6 * hover));
            }
            let color = if selected { TEXT } else { mix(DIM, TEXT, hover) };
            draw_icon(&p, icon, pos2(r.center().x, r.min.y + 26.0), 26.0, color);
            p.text(pos2(r.center().x, r.max.y - 12.0), Align2::CENTER_CENTER, label, FontId::proportional(14.0), color);
            if resp.clicked() {
                self.history.clear();
                self.page = page;
            }
            y += 78.0;
        }
    }

    fn top_bar(&mut self, ui: &mut Ui, rect: Rect, st: &Status) {
        let p = ui.painter();
        let title = PAGES.iter().find(|(pg, ..)| *pg == self.page).map_or("", |(.., l)| *l);
        let title = if self.page == Page::Home { "AstraVR" } else { title };
        p.text(pos2(rect.min.x + 8.0, rect.center().y), Align2::LEFT_CENTER, title, FontId::new(30.0, bold()), TEXT);

        // Right side, laid out right to left: clock, tablet battery, headset chip.
        let mut x = rect.max.x;
        let y = rect.center().y;
        let clock = local_clock();
        let g = p.layout_no_wrap(clock, FontId::proportional(20.0), TEXT);
        x -= g.size().x;
        p.galley(pos2(x, y - g.size().y / 2.0), g, TEXT);
        x -= 26.0;
        x = chip(p, x, y, "Tablet", st.tablet_battery.map(|b| b as f32 / 100.0), Some(GREEN));
        x -= 12.0;
        let (dot, _) = connection_state(st);
        chip(p, x, y, &headset_name(st), st.headset_battery, Some(dot));
    }

    // ------------------------------------------------------------ pages

    fn home(&mut self, ui: &mut Ui, st: &Status) {
        let r = ui.max_rect();
        let hero = Rect::from_min_size(r.min, vec2(r.width() * 0.6, 248.0));
        let side = Rect::from_min_max(pos2(hero.max.x + 16.0, r.min.y), pos2(r.max.x, hero.max.y));

        // Hero: the current environment, with a live render of it.
        let resp = ui.interact(hero, egui::Id::new("hero"), Sense::click());
        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.15);
        if let Some(t) = self.thumb {
            egui::Image::new((t, hero.size()))
                .uv(Rect::from_min_max(pos2(0.0, 1.0), pos2(1.0, 0.0)))
                .corner_radius(20)
                .paint_at(ui, hero);
        } else {
            ui.painter().rect_filled(hero, 20.0, CARD_HI);
        }
        let p = ui.painter();
        let shade = Rect::from_min_max(pos2(hero.min.x, hero.max.y - 96.0), hero.max);
        p.rect_filled(shade, CornerRadius { nw: 0, ne: 0, sw: 20, se: 20 }, Color32::from_rgba_premultiplied(6, 6, 22, 200));
        p.rect_stroke(hero, 20.0, Stroke::new(1.0 + hover, mix(BORDER, ACCENT, hover)), StrokeKind::Inside);
        p.text(shade.min + vec2(22.0, 26.0), Align2::LEFT_CENTER, "ENVIRONMENT", FontId::proportional(14.0), DIM);
        p.text(shade.min + vec2(22.0, 60.0), Align2::LEFT_CENTER, "Harbor", FontId::new(32.0, bold()), TEXT);
        let enter = Rect::from_center_size(pos2(hero.max.x - 82.0, shade.center().y), vec2(124.0, 48.0));
        p.rect_filled(enter, 24.0, mix(ACCENT, SKY, hover * 0.4));
        draw_icon(p, Icon::Play, enter.left_center() + vec2(30.0, 0.0), 18.0, TEXT);
        p.text(enter.center() + vec2(12.0, 0.0), Align2::CENTER_CENTER, "Enter", FontId::new(20.0, bold()), TEXT);
        if self.settings.scene == Scene::Harbor {
            badge(p, hero.min + vec2(18.0, 18.0), "Active", GREEN);
        }
        if resp.clicked() {
            self.commands.push(Command::SetScene(Scene::Harbor));
            self.commands.push(Command::Hide);
        }

        // Headset summary.
        card(ui, side, |ui| {
            let p = ui.painter();
            let r = ui.max_rect();
            draw_icon(p, Icon::Headset, r.min + vec2(30.0, 26.0), 44.0, TEXT);
            p.text(r.min + vec2(68.0, 14.0), Align2::LEFT_CENTER, headset_name(st), FontId::new(24.0, bold()), TEXT);
            let (dot, label) = connection_state(st);
            p.circle_filled(r.min + vec2(74.0, 42.0), 5.0, dot);
            p.text(r.min + vec2(86.0, 42.0), Align2::LEFT_CENTER, label, FontId::proportional(16.0), dot);
            let mut y = r.min.y + 84.0;
            let line = |y: f32, k: &str, v: String| {
                p.text(pos2(r.min.x, y), Align2::LEFT_CENTER, k, FontId::proportional(16.0), DIM);
                p.text(pos2(r.max.x, y), Align2::RIGHT_CENTER, v, FontId::proportional(17.0), TEXT);
            };
            line(y, "Display", if st.connected { format!("{:.0} Hz · {}×{}", st.hz, st.eye_size.0, st.eye_size.1) } else { "—".into() });
            y += 28.0;
            line(y, "Render time", if st.connected { format!("{:.1} of {:.1} ms", st.frame_ms, 1000.0 / st.hz.max(1.0)) } else { "—".into() });
            y += 28.0;
            line(y, "Battery", pct(st.headset_battery));
            let graph = Rect::from_min_max(pos2(r.min.x, r.max.y - 36.0), r.max);
            sparkline(p, graph, &st.frame_hist, 1000.0 / st.hz.max(1.0), SKY);
        });

        // Quick actions.
        let row = Rect::from_min_size(pos2(r.min.x, hero.max.y + 16.0), vec2(r.width(), 104.0));
        let n = 4.0;
        let w = (row.width() - 12.0 * (n - 1.0)) / n;
        let clarity = self.settings.scene == Scene::Grid;
        let tiles: [(Icon, &str, &str); 4] = [
            (Icon::Recenter, "Recenter", "Bring this panel to you"),
            (Icon::Grid, if clarity { "Harbor" } else { "Clarity Test" }, if clarity { "Back to the home world" } else { "Grid room for sharpness" }),
            (Icon::Stream, "Stream", "Live performance"),
            (Icon::Eye, "Hide Menu", "Menu button brings it back"),
        ];
        for (i, (icon, title, sub)) in tiles.into_iter().enumerate() {
            let t = Rect::from_min_size(pos2(row.min.x + i as f32 * (w + 12.0), row.min.y), vec2(w, row.height()));
            if tile(ui, t, title, |p, r, c| {
                draw_icon(p, icon, pos2(r.min.x + 32.0, r.center().y - 14.0), 28.0, c);
                p.text(pos2(r.min.x + 18.0, r.max.y - 38.0), Align2::LEFT_CENTER, title, FontId::new(19.0, bold()), TEXT);
                p.text(pos2(r.min.x + 18.0, r.max.y - 16.0), Align2::LEFT_CENTER, sub, FontId::proportional(13.5), DIM);
            })
            .clicked()
            {
                match i {
                    0 => self.commands.push(Command::Recenter),
                    1 => self.commands.push(Command::SetScene(if clarity { Scene::Harbor } else { Scene::Grid })),
                    2 => self.go(Page::Stream),
                    _ => self.commands.push(Command::Hide),
                }
            }
        }

        // Apps on this tablet.
        let shelf = Rect::from_min_max(pos2(r.min.x, row.max.y + 20.0), r.max);
        let p = ui.painter();
        p.text(shelf.min, Align2::LEFT_TOP, if self.wm_ready { "Open in VR" } else { "On this tablet" }, FontId::new(19.0, bold()), TEXT);
        let apps: Vec<_> = self.apps.lock().unwrap().clone().unwrap_or_default();
        let size = 86.0;
        let gap = (shelf.width() - size * 8.0) / 7.0;
        let y0 = shelf.min.y + 34.0;
        let apps: Vec<_> = apps.into_iter().filter(|a| a.launcher).collect();
        let shown: Vec<_> = apps.iter().filter(|a| a.is_game).chain(apps.iter().filter(|a| !a.is_game)).take(7).collect();
        for (i, a) in shown.iter().enumerate() {
            let t = Rect::from_min_size(pos2(shelf.min.x + i as f32 * (size + gap), y0), vec2(size, size));
            if self.app_icon_tile(ui, t, a, false).clicked() {
                self.launch(a);
            }
        }
        let more = Rect::from_min_size(pos2(shelf.min.x + 7.0 * (size + gap), y0), vec2(size, size));
        if tile(ui, more, "all-apps", |p, r, c| {
            draw_icon(p, Icon::Apps, r.center() - vec2(0.0, 10.0), 26.0, c);
            p.text(r.center() + vec2(0.0, 24.0), Align2::CENTER_CENTER, "All apps", FontId::proportional(14.0), DIM);
        })
        .clicked()
        {
            self.go(Page::Apps);
        }
        if apps.is_empty() {
            ui.painter().text(pos2(shelf.min.x, y0 + 40.0), Align2::LEFT_CENTER, "Scanning installed apps…", FontId::proportional(16.0), DIM);
        }
    }

    fn library(&mut self, ui: &mut Ui) {
        let r = ui.max_rect();
        let tabs = [(LibTab::All, "All"), (LibTab::Vr, "VR"), (LibTab::Cardboard, "Cardboard"), (LibTab::Pc, "PC")];
        let mut x = r.min.x;
        for (t, label) in tabs {
            let w = 26.0 + label.len() as f32 * 10.0;
            if pill(ui, Rect::from_min_size(pos2(x, r.min.y), vec2(w, 38.0)), label, self.lib_tab == t).clicked() {
                self.lib_tab = t;
            }
            x += w + 10.0;
        }

        struct Entry {
            title: String,
            kind: &'static str,
            note: &'static str,
            art: Art,
            action: Option<Command>,
        }
        enum Art {
            Thumb,
            Icon(Icon),
            App(String),
        }
        let mut entries = Vec::new();
        let show = |tab: LibTab| self.lib_tab == LibTab::All || self.lib_tab == tab;
        if show(LibTab::Vr) {
            entries.push(Entry { title: "Harbor".into(), kind: "Environment", note: "Built in", art: Art::Thumb, action: Some(Command::SetScene(Scene::Harbor)) });
            entries.push(Entry { title: "Clarity Test".into(), kind: "Environment", note: "Built in", art: Art::Icon(Icon::Grid), action: Some(Command::SetScene(Scene::Grid)) });
        }
        if show(LibTab::Cardboard) {
            for a in self.apps.lock().unwrap().iter().flatten().filter(|a| a.cardboard) {
                entries.push(Entry {
                    title: a.label.clone(),
                    kind: "Cardboard",
                    note: if self.wm_ready { "Opens in VR" } else { "Opens on the tablet" },
                    art: Art::App(a.package.clone()),
                    action: Some(Command::LaunchApp { package: a.package.clone(), activity: a.activity.clone(), label: a.label.clone() }),
                });
            }
            entries.push(Entry { title: "Cardboard in VR".into(), kind: "Cardboard", note: "Planned", art: Art::Icon(Icon::Cardboard), action: None });
        }
        // OpenXR apps run through AstraVR's OpenXR runtime. They are started on a window
        // helper display, so they need the helper.
        let xr_note = if self.wm_ready { "Opens in VR" } else { "Needs the window helper" };
        let openxr: Vec<_> = self.apps.lock().unwrap().iter().flatten().filter(|a| a.openxr).cloned().collect();
        let launch = |a: &crate::android::AppInfo, label: &str| Command::LaunchApp { package: a.package.clone(), activity: a.activity.clone(), label: label.into() };
        if show(LibTab::Vr) {
            let mut any = false;
            for a in openxr.iter().filter(|a| !a.is_droiddeck()) {
                any = true;
                entries.push(Entry { title: a.label.clone(), kind: "OpenXR", note: xr_note, art: Art::App(a.package.clone()), action: Some(launch(a, &a.label)) });
            }
            if !any {
                entries.push(Entry { title: "OpenXR apps".into(), kind: "VR", note: "None installed", art: Art::Icon(Icon::Headset), action: None });
            }
        }
        if show(LibTab::Pc) {
            // DroidDeck runs Steam on the tablet; its SteamVR view comes through AstraVR's
            // OpenXR runtime once Steam is running there.
            match openxr.iter().find(|a| a.is_droiddeck()) {
                Some(a) => entries.push(Entry {
                    title: "SteamVR".into(),
                    kind: "PC games · start Steam in DroidDeck first",
                    note: xr_note,
                    art: Art::App(a.package.clone()),
                    action: Some(launch(a, "SteamVR")),
                }),
                None => entries.push(Entry { title: "SteamVR".into(), kind: "PC games · needs DroidDeck", note: "Not installed", art: Art::Icon(Icon::Library), action: None }),
            }
        }

        let area = Rect::from_min_max(pos2(r.min.x, r.min.y + 54.0), r.max);
        ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let cols = 3.0;
                let w = (area.width() - 12.0 - 14.0 * (cols - 1.0)) / cols;
                ui.spacing_mut().item_spacing = vec2(14.0, 14.0);
                ui.horizontal_wrapped(|ui| {
                    for (i, e) in entries.into_iter().enumerate() {
                        let (rect, _) = ui.allocate_exact_size(vec2(w, 178.0), Sense::hover());
                        let planned = e.action.is_none();
                        let resp = ui.interact(rect, egui::Id::new(("lib", i)), if planned { Sense::hover() } else { Sense::click() });
                        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() && !planned, 0.12);
                        let p = ui.painter();
                        p.rect(rect, 18.0, mix(CARD, CARD_HI, hover), Stroke::new(1.0, mix(BORDER, ACCENT, hover)), StrokeKind::Inside);
                        let art = Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(w - 20.0, 104.0));
                        match &e.art {
                            Art::Thumb if self.thumb.is_some() => {
                                egui::Image::new((self.thumb.unwrap(), art.size()))
                                    .uv(Rect::from_min_max(pos2(0.0, 0.85), pos2(1.0, 0.15)))
                                    .corner_radius(12)
                                    .paint_at(ui, art);
                            }
                            Art::App(pkg) if self.icons.contains_key(pkg) => {
                                p.rect_filled(art, 12.0, Color32::from_rgb(30, 32, 78));
                                let t = &self.icons[pkg];
                                egui::Image::new((t.id(), vec2(72.0, 72.0))).paint_at(ui, Rect::from_center_size(art.center(), vec2(72.0, 72.0)));
                            }
                            Art::Icon(icon) => {
                                p.rect_filled(art, 12.0, Color32::from_rgb(22, 26, 70));
                                draw_icon(p, *icon, art.center(), 46.0, if planned { FAINT } else { SKY });
                            }
                            _ => {
                                p.rect_filled(art, 12.0, Color32::from_rgb(22, 26, 70));
                            }
                        }
                        let p = ui.painter();
                        p.text(pos2(rect.min.x + 16.0, art.max.y + 22.0), Align2::LEFT_CENTER, &e.title, FontId::new(18.0, bold()), if planned { DIM } else { TEXT });
                        p.text(pos2(rect.min.x + 16.0, art.max.y + 46.0), Align2::LEFT_CENTER, e.kind, FontId::proportional(14.0), DIM);
                        let color = if planned { AMBER } else if e.note == "Built in" { GREEN } else { SKY };
                        badge_right(p, pos2(rect.max.x - 14.0, art.max.y + 46.0), e.note, color);
                        if resp.clicked() {
                            if let Some(cmd) = e.action {
                                if let Command::LaunchApp { label, .. } = &cmd {
                                    let msg = if self.wm_ready { format!("Opening {label} in VR") } else { format!("Opening {label} on the tablet") };
                                    self.toast(msg);
                                }
                                self.commands.push(cmd);
                            }
                        }
                    }
                });
            });
        });
    }

    fn apps_page(&mut self, ui: &mut Ui) {
        let r = ui.max_rect();
        let apps: Vec<_> = self.apps.lock().unwrap().clone().unwrap_or_default().into_iter().filter(|a| a.launcher).collect();
        let count = |f: &dyn Fn(&crate::android::AppInfo) -> bool| apps.iter().filter(|a| f(a)).count();
        let tabs = [
            (AppTab::All, format!("All  {}", apps.len())),
            (AppTab::Games, format!("Games  {}", count(&|a| a.is_game))),
            (AppTab::Cardboard, format!("Cardboard  {}", count(&|a| a.cardboard))),
        ];
        let mut x = r.min.x;
        for (t, label) in tabs {
            let w = 30.0 + label.len() as f32 * 9.5;
            if pill(ui, Rect::from_min_size(pos2(x, r.min.y), vec2(w, 38.0)), &label, self.app_tab == t).clicked() {
                self.app_tab = t;
            }
            x += w + 10.0;
        }
        let (dot, note) = if self.wm_ready {
            (GREEN, "Apps open in VR windows")
        } else if !self.helper_note.is_empty() {
            (AMBER, self.helper_note.as_str())
        } else {
            (AMBER, "Window helper not running · apps open on the tablet")
        };
        let p = ui.painter();
        let tr = p.text(pos2(r.max.x, r.min.y + 19.0), Align2::RIGHT_CENTER, note, FontId::proportional(14.0), if self.wm_ready { DIM } else { AMBER });
        p.circle_filled(pos2(tr.min.x - 10.0, r.min.y + 19.0), 4.0, dot);

        let area = Rect::from_min_max(pos2(r.min.x, r.min.y + 54.0), r.max);
        if self.apps.lock().unwrap().is_none() {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, "Scanning installed apps…", FontId::proportional(20.0), DIM);
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            return;
        }
        let tab = self.app_tab;
        let shown: Vec<_> = apps
            .iter()
            .filter(|a| match tab {
                AppTab::All => true,
                AppTab::Games => a.is_game,
                AppTab::Cardboard => a.cardboard,
            })
            .collect();
        ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let cols = 7.0;
                let w = ((area.width() - 12.0 - 12.0 * (cols - 1.0)) / cols).floor();
                ui.spacing_mut().item_spacing = vec2(12.0, 12.0);
                ui.horizontal_wrapped(|ui| {
                    for a in shown {
                        let (rect, _) = ui.allocate_exact_size(vec2(w, w + 20.0), Sense::hover());
                        if self.app_icon_tile(ui, rect, a, true).clicked() {
                            self.launch(a);
                        }
                    }
                });
                if apps.is_empty() {
                    ui.label("No launchable apps were found.");
                }
            });
        });
    }

    fn headset(&mut self, ui: &mut Ui, st: &Status) {
        let r = ui.max_rect();
        let left = Rect::from_min_size(r.min, vec2(r.width() * 0.4, r.height()));
        let right = Rect::from_min_max(pos2(left.max.x + 16.0, r.min.y), r.max);
        card(ui, left, |ui| {
            let p = ui.painter();
            let r = ui.max_rect();
            draw_icon(p, Icon::Headset, pos2(r.center().x, r.min.y + 52.0), 104.0, mix(DIM, SKY, 0.5));
            p.text(pos2(r.center().x, r.min.y + 122.0), Align2::CENTER_CENTER, headset_name(st), FontId::new(24.0, bold()), TEXT);
            let (dot, label) = connection_state(st);
            p.text(pos2(r.center().x, r.min.y + 150.0), Align2::CENTER_CENTER, label, FontId::proportional(16.0), dot);
            let names = ["Headset", "Left", "Right"];
            let vals = [st.headset_battery, st.hand_battery[0], st.hand_battery[1]];
            for (i, (n, v)) in names.iter().zip(vals).enumerate() {
                let y = r.min.y + 192.0 + i as f32 * 30.0;
                p.text(pos2(r.min.x, y), Align2::LEFT_CENTER, *n, FontId::proportional(15.0), DIM);
                battery_bar(p, Rect::from_min_size(pos2(r.min.x + 74.0, y - 5.0), vec2(r.width() - 128.0, 10.0)), v);
                p.text(pos2(r.max.x, y), Align2::RIGHT_CENTER, pct(v), FontId::proportional(15.0), TEXT);
            }
            let tracked = |b: bool| if b { "tracked" } else { "—" };
            let rates = st.headset.as_ref().map(|h| rate_list(&h.refresh_rates)).unwrap_or_default();
            let rows: Vec<(&str, String)> = vec![
                ("Refresh rate", if st.connected { format!("{:.0} Hz", st.hz) } else { "—".into() }),
                ("Offers", if rates.is_empty() { "—".into() } else { rates.iter().map(|f| format!("{f:.0}")).collect::<Vec<_>>().join(" · ") + " Hz" }),
                ("Stream per eye", if st.connected { format!("{} × {}", st.eye_size.0, st.eye_size.1) } else { "—".into() }),
                ("IPD · FOV", if st.connected { format!("{:.1} mm · {:.0}°×{:.0}°", st.ipd_mm, st.fov_deg.0, st.fov_deg.1) } else { "—".into() }),
                ("Controllers", format!("{} · {}", tracked(st.hands_tracked[0]), tracked(st.hands_tracked[1]))),
            ];
            for (i, (k, v)) in rows.iter().enumerate() {
                let y = r.min.y + 300.0 + i as f32 * 36.0;
                p.line_segment([pos2(r.min.x, y - 18.0), pos2(r.max.x, y - 18.0)], Stroke::new(1.0, BORDER.gamma_multiply(0.5)));
                p.text(pos2(r.min.x, y), Align2::LEFT_CENTER, *k, FontId::proportional(15.0), DIM);
                let job = truncated(v, FontId::proportional(15.0), TEXT, r.width() - 112.0);
                let g = p.layout_job(job);
                p.galley(pos2(r.max.x - g.size().x, y - g.size().y / 2.0), g, TEXT);
            }
        });
        card(ui, right, |ui| {
            let r = ui.max_rect();
            let p = ui.painter().clone();
            p.text(r.min, Align2::LEFT_TOP, "Headsets", FontId::new(20.0, bold()), TEXT);
            p.text(r.min + vec2(0.0, 30.0), Align2::LEFT_TOP, "Only allowed headsets can stream from this device.", FontId::proportional(14.0), DIM);
            let list_top = r.min.y + 66.0;
            let row_h = 58.0;
            let max_rows = ((r.max.y - 112.0 - list_top) / row_h).floor().max(1.0) as usize;
            if st.headsets.is_empty() {
                let msg = "None yet. Start the ALVR client on a headset on this\nnetwork, or add one by its IP address.";
                p.text(pos2(r.min.x, list_top + 10.0), Align2::LEFT_TOP, msg, FontId::proportional(15.0), FAINT);
            }
            for (i, h) in st.headsets.iter().take(max_rows).enumerate() {
                let y = list_top + i as f32 * row_h;
                let row = Rect::from_min_size(pos2(r.min.x, y), vec2(r.width(), row_h - 8.0));
                p.rect_filled(row, 14.0, CARD_HI.gamma_multiply(0.45));
                let (dot, state) = if h.streaming {
                    (GREEN, "Streaming")
                } else if !h.trusted {
                    (AMBER, "Wants to connect")
                } else if h.manual {
                    (SKY, "Allowed · added by IP")
                } else {
                    (SKY, "Allowed")
                };
                p.circle_filled(pos2(row.min.x + 18.0, row.center().y), 5.0, dot);
                let title = if h.name.is_empty() { h.hostname.as_str() } else { h.name.as_str() };
                let sub = match h.ip {
                    Some(ip) => format!("{ip} · {state}"),
                    None => state.to_string(),
                };
                let buttons_w = if h.trusted { 96.0 } else { 196.0 };
                let text_w = row.width() - 40.0 - buttons_w;
                p.galley(pos2(row.min.x + 34.0, row.min.y + 6.0), p.layout_job(truncated(title, FontId::proportional(16.5), TEXT, text_w)), TEXT);
                p.galley(pos2(row.min.x + 34.0, row.min.y + 27.0), p.layout_job(truncated(&sub, FontId::proportional(13.5), DIM, text_w)), DIM);
                let mut x = row.max.x - 8.0;
                let forget = Rect::from_min_max(pos2(x - 88.0, row.center().y - 16.0), pos2(x, row.center().y + 16.0));
                if pill_id(ui, forget, ("forget", &h.hostname), "Forget", false).clicked() {
                    self.commands.push(Command::Headset(HeadsetAction::Forget(h.keys.clone())));
                    self.toast(format!("Forgot {title}"));
                }
                x = forget.min.x - 8.0;
                if !h.trusted {
                    let allow = Rect::from_min_max(pos2(x - 92.0, forget.min.y), pos2(x, forget.max.y));
                    if pill_id(ui, allow, ("allow", &h.hostname), "Allow", true).clicked() {
                        self.commands.push(Command::Headset(HeadsetAction::Allow(h.keys.clone())));
                        self.toast(format!("{title} can now stream"));
                    }
                }
            }
            if st.headsets.len() > max_rows {
                let y = list_top + max_rows as f32 * row_h;
                p.text(pos2(r.min.x, y), Align2::LEFT_TOP, format!("+{} more", st.headsets.len() - max_rows), FontId::proportional(13.5), FAINT);
            }

            let y = r.max.y - 84.0;
            p.text(pos2(r.min.x, y - 8.0), Align2::LEFT_CENTER, "Allow new headsets automatically", FontId::proportional(16.0), TEXT);
            p.text(pos2(r.min.x, y + 12.0), Align2::LEFT_CENTER, "Any ALVR headset on this network could stream", FontId::proportional(13.0), DIM);
            let t = Rect::from_center_size(pos2(r.max.x - 28.0, y), vec2(56.0, 30.0));
            if toggle(ui, t, self.prefs.auto_trust).clicked() {
                self.prefs.auto_trust = !self.prefs.auto_trust;
                self.pending.auto_trust = self.prefs.auto_trust;
                self.commands.push(Command::SavePrefs(self.prefs));
            }
            let b = Rect::from_min_size(pos2(r.min.x, r.max.y - 44.0), vec2(190.0, 44.0));
            if button(ui, b, Icon::Headset, "Add by IP").clicked() {
                self.keypad = Some(Keypad { field: KeyField::HeadsetIp, text: String::new(), error: false });
            }
        });
    }

    fn stream(&mut self, ui: &mut Ui, st: &Status) {
        let r = ui.max_rect();
        let budget = 1000.0 / st.hz.max(1.0);
        let left = Rect::from_min_size(r.min, vec2(r.width() * 0.54, r.height()));
        let right = Rect::from_min_max(pos2(left.max.x + 16.0, r.min.y), r.max);
        let stats = [
            ("Frame rate", format!("{:.0}", st.fps), format!("of {:.0} Hz", st.hz), if st.fps >= st.hz * 0.97 { GREEN } else { AMBER }),
            ("Render time", format!("{:.1}", st.frame_ms), format!("ms of {budget:.1} available"), if st.frame_ms < budget * 0.7 { GREEN } else { AMBER }),
            ("Bitrate", format!("{:.0}", st.bitrate_mbps), "Mbps".to_string(), SKY),
        ];
        let w = (left.width() - 24.0) / 3.0;
        for (i, (k, v, sub, c)) in stats.iter().enumerate() {
            let rect = Rect::from_min_size(pos2(left.min.x + i as f32 * (w + 12.0), left.min.y), vec2(w, 104.0));
            card(ui, rect, |ui| {
                let p = ui.painter();
                let r = ui.max_rect();
                p.text(r.min, Align2::LEFT_TOP, *k, FontId::proportional(15.0), DIM);
                p.text(pos2(r.min.x, r.center().y + 6.0), Align2::LEFT_CENTER, v, FontId::new(32.0, bold()), *c);
                p.text(pos2(r.min.x, r.max.y), Align2::LEFT_BOTTOM, sub, FontId::proportional(13.5), FAINT);
            });
        }
        let graph = Rect::from_min_max(pos2(left.min.x, left.min.y + 120.0), left.max);
        card(ui, graph, |ui| {
            let p = ui.painter();
            let r = ui.max_rect();
            p.text(r.min, Align2::LEFT_TOP, "This device's render + encode time, last 5 s", FontId::proportional(15.0), DIM);
            let g = Rect::from_min_max(pos2(r.min.x, r.min.y + 30.0), pos2(r.max.x, r.max.y - 64.0));
            let top = budget * 1.25;
            let by = g.max.y - g.height() * (budget / top);
            p.line_segment([pos2(g.min.x, by), pos2(g.max.x, by)], Stroke::new(1.0, AMBER.gamma_multiply(0.6)));
            p.text(pos2(g.max.x, by - 4.0), Align2::RIGHT_BOTTOM, format!("{budget:.1} ms available per frame"), FontId::proportional(13.0), AMBER);
            sparkline(p, g, &st.frame_hist, top, SKY);
            let rows = [
                ("Stream", format!("{} × {} per eye · {:.0} Hz", st.eye_size.0, st.eye_size.1, st.hz)),
                ("Encoder", st.encoder.clone()),
            ];
            for (i, (k, v)) in rows.iter().enumerate() {
                let y = r.max.y - 44.0 + i as f32 * 26.0;
                p.text(pos2(r.min.x, y), Align2::LEFT_CENTER, *k, FontId::proportional(14.0), DIM);
                p.text(pos2(r.min.x + 80.0, y), Align2::LEFT_CENTER, v, FontId::proportional(15.5), TEXT);
            }
        });

        card(ui, right, |ui| {
            let r = ui.max_rect();
            let p = ui.painter().clone();
            p.text(r.min, Align2::LEFT_TOP, "Quality", FontId::new(20.0, bold()), TEXT);
            let label = |y: f32, k: &str, v: &str| {
                p.text(pos2(r.min.x, y), Align2::LEFT_TOP, k, FontId::proportional(14.5), DIM);
                p.text(pos2(r.max.x, y), Align2::RIGHT_TOP, v, FontId::proportional(14.5), SKY);
            };
            let pills = |ui: &mut Ui, y: f32, group: &str, items: &[(String, bool, bool)]| -> Option<usize> {
                let mut x = r.min.x;
                let mut hit = None;
                for (i, (text, sel, enabled)) in items.iter().enumerate() {
                    let w = 22.0 + text.len() as f32 * 8.4;
                    let rect = Rect::from_min_size(pos2(x, y), vec2(w, 32.0));
                    if *enabled {
                        if pill_id(ui, rect, (group, i), text, *sel).clicked() {
                            hit = Some(i);
                        }
                    } else {
                        ui.painter().rect_stroke(rect, 16.0, Stroke::new(1.0, BORDER.gamma_multiply(0.5)), StrokeKind::Inside);
                        ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(16.0), FAINT);
                    }
                    x += w + 8.0;
                }
                hit
            };
            let caps = st.headset.as_ref();
            let pd = &mut self.pending;
            // What this device's encoder can deliver for the chosen codec (and, with a
            // headset connected, at the chosen refresh rate).
            let ci = Codec::ALL.iter().position(|c| *c == pd.codec).unwrap_or(0);
            let max_mbps = match st.enc_max_mbps[ci] {
                0 => 500,
                m => m.min(500),
            };
            let max_scale = st
                .enc_max_scale
                .iter()
                .filter(|(i, hz, _)| *i == ci && (hz - pd.fps).abs() < 0.5)
                .map(|e| e.2)
                .next()
                .filter(|s| *s >= 0.5)
                .unwrap_or(2.0);
            pd.scale = pd.scale.min(max_scale);
            pd.bitrate_mbps = pd.bitrate_mbps.min(max_mbps);

            // Resolution: a share of what the headset recommends per eye.
            let mut y = r.min.y + 40.0;
            let pct_label = match caps.map(|h| h.default_view_resolution).filter(|d| d.0 > 0) {
                Some((w, h)) => {
                    // ALVR rounds each eye down to a multiple of 32.
                    let a = |v: u32| ((v as f32 * pd.scale / 32.0).floor() * 32.0) as u32;
                    format!("{:.0}% · {}×{}", pd.scale * 100.0, a(w), a(h))
                }
                None => format!("{:.0}%", pd.scale * 100.0),
            };
            let limit = if max_scale < 2.0 { format!("{pct_label} · max {:.0}%", max_scale * 100.0) } else { pct_label };
            label(y, "Resolution", &limit);
            // 50% of what the headset recommends, up to 200% or the encoder's limit.
            let span = (max_scale - 0.5).max(0.05);
            if let Some(v) = slider(ui, Rect::from_min_size(pos2(r.min.x, y + 22.0), vec2(r.width(), 26.0)), (pd.scale - 0.5) / span) {
                pd.scale = (0.5 + (v * span * 20.0).round() / 20.0).min(max_scale);
            }

            // Refresh rate: what the headset offers, or common rates before one has connected.
            y += 66.0;
            let offered = caps.map(|h| rate_list(&h.refresh_rates)).filter(|r| !r.is_empty());
            label(y, "Refresh rate", if offered.is_some() { "" } else { "closest the headset offers" });
            let rates = offered.unwrap_or_else(|| vec![60.0, 72.0, 80.0, 90.0, 120.0]);
            let items: Vec<_> = rates.iter().map(|f| (format!("{f:.0}"), (pd.fps - f).abs() < 0.5, true)).collect();
            if let Some(i) = pills(ui, y + 22.0, "fps", &items) {
                pd.fps = rates[i];
            }

            y += 70.0;
            let av1 = caps.is_none_or(|h| h.av1);
            let encodes = |c: Codec| st.enc_max_mbps.iter().all(|m| *m == 0) || st.enc_max_mbps[Codec::ALL.iter().position(|x| *x == c).unwrap_or(0)] > 0;
            let note = if !encodes(Codec::Av1) {
                "this device can't encode AV1"
            } else if !av1 {
                "headset can't decode AV1"
            } else {
                ""
            };
            label(y, "Codec", note);
            let items: Vec<_> = Codec::ALL.iter().map(|c| (c.label().to_string(), pd.codec == *c, encodes(*c) && (*c != Codec::Av1 || av1))).collect();
            if let Some(i) = pills(ui, y + 22.0, "codec", &items) {
                pd.codec = Codec::ALL[i];
            }

            y += 70.0;
            label(y, "Bitrate", &format!("{} Mbps · max {max_mbps}", pd.bitrate_mbps));
            // 10 Mbps to the encoder's top on a square-law track, so the low end isn't cramped.
            let span = (max_mbps as f32 - 10.0).max(5.0);
            let t = ((pd.bitrate_mbps as f32 - 10.0) / span).max(0.0).sqrt();
            if let Some(v) = slider(ui, Rect::from_min_size(pos2(r.min.x, y + 22.0), vec2(r.width(), 26.0)), t) {
                let raw = (10.0 + span * v * v).min(max_mbps as f32);
                let step = if raw < 100.0 { 5.0 } else { 10.0 };
                pd.bitrate_mbps = (((raw / step).round() * step) as u32).min(max_mbps);
            }

            y += 66.0;
            label(y, "Transport · stream port", "");
            if let Some(i) = pills(ui, y + 22.0, "proto", &[("UDP".into(), !pd.tcp, true), ("TCP".into(), pd.tcp, true)]) {
                pd.tcp = i == 1;
            }
            let port = Rect::from_min_max(pos2(r.max.x - 118.0, y + 22.0), pos2(r.max.x, y + 54.0));
            let port_label = pd.stream_port.to_string();
            if pill_id(ui, port, "port-field", &port_label, false).clicked() {
                self.keypad = Some(Keypad { field: KeyField::StreamPort, text: port_label, error: false });
            }

            let changed = self.pending != self.prefs;
            let b = Rect::from_min_size(pos2(r.min.x, r.max.y - 44.0), vec2(r.width(), 44.0));
            if changed {
                if button(ui, b, Icon::Stream, "Apply · reconnects headset").clicked() {
                    self.prefs = self.pending;
                    self.commands.push(Command::ApplyStream(self.prefs));
                    self.toast("Reconnecting with the new stream settings…");
                }
            } else {
                p.text(b.left_center(), Align2::LEFT_CENTER, "Saved on this device · applies on reconnect", FontId::proportional(13.5), FAINT);
            }
        });
    }

    /// The number pad for the IP and port fields, over the page. Both fields are numeric, so
    /// a pad is faster than a keyboard and works the same with a laser or a finger.
    fn keypad(&mut self, ui: &mut Ui, area: Rect) {
        let Some(kp) = &mut self.keypad else { return };
        let p = ui.painter().clone();
        let backdrop = ui.interact(area, egui::Id::new("keypad-backdrop"), Sense::click());
        p.rect_filled(area, 20.0, BG.gamma_multiply(0.82));
        let card_r = Rect::from_center_size(area.center(), vec2(360.0, 470.0));
        p.rect(card_r, 22.0, Color32::from_rgb(28, 30, 76), Stroke::new(1.0, ACCENT.gamma_multiply(0.7)), StrokeKind::Inside);
        let inner = card_r.shrink2(vec2(30.0, 22.0));
        let (title, hint) = match kp.field {
            KeyField::HeadsetIp => ("Headset IP address", "Shown in the ALVR client on the headset"),
            KeyField::StreamPort => ("Stream port", "1024 – 65535 · the headset must match"),
        };
        p.text(inner.min, Align2::LEFT_TOP, title, FontId::new(19.0, bold()), TEXT);
        let field = Rect::from_min_size(inner.min + vec2(0.0, 34.0), vec2(inner.width(), 52.0));
        p.rect(field, 12.0, BG, Stroke::new(1.5, if kp.error { RED } else { ACCENT }), StrokeKind::Inside);
        let shown = if kp.text.is_empty() { " " } else { kp.text.as_str() };
        let g = p.layout_no_wrap(shown.to_string(), FontId::new(24.0, bold()), TEXT);
        let tx = field.min.x + 16.0;
        let caret_x = tx + if kp.text.is_empty() { 0.0 } else { g.size().x } + 2.0;
        p.galley(pos2(tx, field.center().y - g.size().y / 2.0), g, TEXT);
        let blink = (ui.input(|i| i.time) * 2.0) as i64 % 2 == 0;
        if blink {
            p.line_segment([pos2(caret_x, field.min.y + 13.0), pos2(caret_x, field.max.y - 13.0)], Stroke::new(2.0, SKY));
        }
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        p.text(field.left_bottom() + vec2(0.0, 8.0), Align2::LEFT_TOP, if kp.error { "That doesn't look right" } else { hint }, FontId::proportional(13.0), if kp.error { RED } else { DIM });

        let keys = ["1", "2", "3", "4", "5", "6", "7", "8", "9", if kp.field == KeyField::HeadsetIp { "." } else { "" }, "0", "⌫"];
        let (kw, kh, gap) = ((inner.width() - 20.0) / 3.0, 50.0, 10.0);
        let top = field.max.y + 36.0;
        for (i, k) in keys.iter().enumerate() {
            if k.is_empty() {
                continue;
            }
            let (c, rw) = (i % 3, i / 3);
            let kr = Rect::from_min_size(pos2(inner.min.x + c as f32 * (kw + gap), top + rw as f32 * (kh + gap)), vec2(kw, kh));
            let resp = ui.interact(kr, egui::Id::new(("key", i)), Sense::click());
            let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.08);
            p.rect(kr, 12.0, mix(CARD, CARD_HI, h), Stroke::new(1.0, mix(BORDER, ACCENT, h)), StrokeKind::Inside);
            let kc = mix(DIM, TEXT, 0.6 + 0.4 * h);
            if *k == "⌫" {
                // The font has no erase glyph: a left-pointing tag with an x.
                let c = kr.center();
                let pts = vec![c + vec2(-17.0, 0.0), c + vec2(-8.0, -10.0), c + vec2(15.0, -10.0), c + vec2(15.0, 10.0), c + vec2(-8.0, 10.0)];
                p.add(Shape::closed_line(pts, Stroke::new(2.0, kc)));
                p.line_segment([c + vec2(-1.0, -4.5), c + vec2(8.0, 4.5)], Stroke::new(2.0, kc));
                p.line_segment([c + vec2(-1.0, 4.5), c + vec2(8.0, -4.5)], Stroke::new(2.0, kc));
            } else {
                p.text(kr.center(), Align2::CENTER_CENTER, *k, FontId::new(22.0, bold()), kc);
            }
            if resp.clicked() {
                kp.error = false;
                match *k {
                    "⌫" => {
                        kp.text.pop();
                    }
                    d if kp.text.len() < 15 => kp.text.push_str(d),
                    _ => {}
                }
            }
        }
        let by = top + 4.0 * (kh + gap) + 2.0;
        let half = (inner.width() - 10.0) / 2.0;
        let cancel = Rect::from_min_size(pos2(inner.min.x, by), vec2(half, 44.0));
        let done = Rect::from_min_size(pos2(inner.min.x + half + 10.0, by), vec2(half, 44.0));
        let cancelled = pill_id(ui, cancel, "kp-cancel", "Cancel", false).clicked() || (backdrop.clicked() && !card_r.contains(backdrop.interact_pointer_pos().unwrap_or(card_r.center())));
        if pill_id(ui, done, "kp-done", "Done", true).clicked() {
            match kp.field {
                KeyField::HeadsetIp => match kp.text.parse::<std::net::IpAddr>() {
                    Ok(ip) => {
                        self.commands.push(Command::Headset(HeadsetAction::Add(ip)));
                        self.toast(format!("Added {ip} · it connects when the ALVR client is open"));
                        self.sounds.push(crate::audio::Sfx::Success);
                        self.keypad = None;
                    }
                    Err(_) => {
                        kp.error = true;
                        self.sounds.push(crate::audio::Sfx::Error);
                    }
                },
                KeyField::StreamPort => match kp.text.parse::<u16>() {
                    Ok(port) if port >= 1024 => {
                        self.pending.stream_port = port;
                        self.keypad = None;
                    }
                    _ => {
                        kp.error = true;
                        self.sounds.push(crate::audio::Sfx::Error);
                    }
                },
            }
        } else if cancelled {
            self.keypad = None;
        }
    }

    fn settings_page(&mut self, ui: &mut Ui, st: &Status) {
        let r = ui.max_rect();
        let left = Rect::from_min_size(r.min, vec2(r.width() * 0.58, r.height()));
        let right = Rect::from_min_max(pos2(left.max.x + 16.0, r.min.y), r.max);
        card(ui, left, |ui| {
            let r = ui.max_rect();
            ui.painter().text(r.min, Align2::LEFT_TOP, "Comfort & controls", FontId::new(20.0, bold()), TEXT);
            let mut y = r.min.y + 60.0;
            let mut row = |ui: &mut Ui, title: &str, sub: &str, value: &mut bool| {
                let p = ui.painter();
                p.text(pos2(r.min.x, y - 9.0), Align2::LEFT_CENTER, title, FontId::proportional(18.0), TEXT);
                p.text(pos2(r.min.x, y + 13.0), Align2::LEFT_CENTER, sub, FontId::proportional(13.5), DIM);
                let t = Rect::from_center_size(pos2(r.max.x - 28.0, y), vec2(56.0, 30.0));
                if toggle(ui, t, *value).clicked() {
                    *value = !*value;
                }
                y += 58.0;
            };
            let s = &mut self.settings;
            row(ui, "Haptic ticks", "Pulse on hover and click", &mut s.haptics);
            row(ui, "Interface sounds", "Clicks, keys and panels, in the headset", &mut s.ui_sounds);
            row(ui, "Environment sound", "Music and ambience of the Harbor", &mut s.env_sound);
            row(ui, "Bring menu to me", "Recenter the panel when it opens", &mut s.recenter_on_open);
            row(ui, "Curved windows", "App windows bend around you", &mut s.curved_windows);
            let test = Rect::from_center_size(pos2(r.max.x - 104.0, r.min.y + 60.0), vec2(72.0, 32.0));
            if pill(ui, test, "Test", false).clicked() {
                self.commands.push(Command::TestHaptics);
            }
            let s = &mut self.settings;

            let p = ui.painter();
            p.text(pos2(r.min.x, y - 9.0), Align2::LEFT_CENTER, "Environment volume", FontId::proportional(18.0), TEXT);
            p.text(pos2(r.max.x, y - 9.0), Align2::RIGHT_CENTER, format!("{:.0}%", s.env_volume * 100.0), FontId::proportional(18.0), SKY);
            let track = Rect::from_min_size(pos2(r.min.x, y + 12.0), vec2(r.width(), 26.0));
            if let Some(v) = slider(ui, track, s.env_volume) {
                s.env_volume = (v * 20.0).round() / 20.0;
            }
            y += 74.0;

            let p = ui.painter();
            p.text(pos2(r.min.x, y - 9.0), Align2::LEFT_CENTER, "Panel distance", FontId::proportional(18.0), TEXT);
            p.text(pos2(r.max.x, y - 9.0), Align2::RIGHT_CENTER, format!("{:.1} m", s.panel_distance), FontId::proportional(18.0), SKY);
            let track = Rect::from_min_size(pos2(r.min.x, y + 12.0), vec2(r.width(), 26.0));
            if let Some(v) = slider(ui, track, (s.panel_distance - 1.0) / 1.5) {
                s.panel_distance = 1.0 + (v * 15.0).round() / 10.0;
                self.commands.push(Command::Recenter);
            }
        });
        card(ui, right, |ui| {
            let p = ui.painter();
            let r = ui.max_rect();
            draw_icon(p, Icon::Star, pos2(r.min.x + 22.0, r.min.y + 22.0), 34.0, ACCENT);
            p.text(pos2(r.min.x + 54.0, r.min.y + 12.0), Align2::LEFT_CENTER, "AstraVR", FontId::new(22.0, bold()), TEXT);
            p.text(pos2(r.min.x + 54.0, r.min.y + 36.0), Align2::LEFT_CENTER, concat!("Version ", env!("CARGO_PKG_VERSION")), FontId::proportional(14.0), DIM);
            let rows = [
                ("Streamer", "ALVR 20.14.1 protocol".to_string()),
                ("Device", st.device_model.clone()),
                ("GPU", st.gpu.clone()),
                ("Battery", st.tablet_battery.map_or("—".into(), |b| format!("{b}%"))),
                ("Config", "Android/data/dev.astravr.host/files".to_string()),
            ];
            for (i, (k, v)) in rows.iter().enumerate() {
                let y = r.min.y + 84.0 + i as f32 * 50.0;
                p.text(pos2(r.min.x, y), Align2::LEFT_CENTER, *k, FontId::proportional(14.0), DIM);
                let job = truncated(v, FontId::proportional(16.5), TEXT, r.width());
                p.galley(pos2(r.min.x, y + 10.0), p.layout_job(job), TEXT);
            }
            let restart = Rect::from_min_size(pos2(r.min.x, r.max.y - 44.0), vec2(r.width(), 44.0));
            if pill(ui, restart, "Restart AstraVR", false).clicked() {
                self.toast("Restarting…");
                self.commands.push(Command::Restart);
            }
        });
    }

    // ------------------------------------------------------------ app helpers

    /// Icon textures for the current app list, reloaded when the list changes.
    fn load_icons(&mut self, ctx: &egui::Context) {
        let generation = crate::android::APPS_GENERATION.load(std::sync::atomic::Ordering::Relaxed);
        if generation == self.icons_generation {
            return;
        }
        let guard = self.apps.lock().unwrap();
        let Some(apps) = guard.as_ref() else { return };
        self.icons.clear();
        for a in apps {
            let img = egui::ColorImage::from_rgba_unmultiplied([crate::android::ICON_PX; 2], &a.icon);
            self.icons.insert(a.package.clone(), ctx.load_texture(format!("icon:{}", a.package), img, TextureOptions::LINEAR));
        }
        self.icons_generation = generation;
    }

    fn app_icon_tile(&self, ui: &mut Ui, rect: Rect, a: &crate::android::AppInfo, with_label: bool) -> Response {
        let resp = ui.interact(rect, egui::Id::new(("app", &a.package, with_label)), Sense::click());
        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
        let p = ui.painter();
        p.rect(rect, 16.0, mix(CARD, CARD_HI, hover), Stroke::new(1.0, mix(BORDER, ACCENT, hover)), StrokeKind::Inside);
        let icon_size = if with_label { rect.width() * 0.52 } else { rect.width() * 0.66 };
        let c = if with_label { pos2(rect.center().x, rect.min.y + 14.0 + icon_size / 2.0) } else { rect.center() };
        if let Some(t) = self.icons.get(&a.package) {
            let s = icon_size * (1.0 + 0.06 * hover);
            egui::Image::new((t.id(), vec2(s, s))).paint_at(ui, Rect::from_center_size(c, vec2(s, s)));
        }
        if with_label {
            let job = truncated(&a.label, FontId::proportional(14.5), TEXT, rect.width() - 14.0);
            let g = p.layout_job(job);
            p.galley(pos2(rect.center().x - g.size().x / 2.0, rect.max.y - 30.0), g, TEXT);
        }
        if a.cardboard {
            p.circle_filled(rect.right_top() + vec2(-14.0, 14.0), 6.0, SKY);
        }
        resp
    }

    fn launch(&mut self, a: &crate::android::AppInfo) {
        if self.wm_ready {
            self.toast(format!("Opening {} in VR", a.label));
        } else {
            self.toast(format!("Opening {} on the tablet · {}", a.label, if self.helper_note.is_empty() { "start the window helper for VR windows" } else { &self.helper_note }));
        }
        self.commands.push(Command::LaunchApp { package: a.package.clone(), activity: a.activity.clone(), label: a.label.clone() });
    }
}

// ---------------------------------------------------------------- VR window bars

/// The bar under each app window: back · title (grab to move) · minimize · close.
pub const WBAR: Vec2 = vec2(620.0, 60.0);
pub const WBAR_TEX_W: u32 = (WBAR.x * PPP) as u32;
pub const WBAR_TEX_H: u32 = (WBAR.y * PPP) as u32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarPart {
    Back,
    Grab,
    Keyboard,
    Minimize,
    Close,
}

impl BarPart {
    /// Which part of the bar is at `u` (0..1 across it).
    pub fn at(u: f32) -> Self {
        let x = u * WBAR.x;
        if x < 72.0 {
            Self::Back
        } else if x < WBAR.x - 219.0 {
            Self::Grab
        } else if x < WBAR.x - 146.0 {
            Self::Keyboard
        } else if x < WBAR.x - 73.0 {
            Self::Minimize
        } else {
            Self::Close
        }
    }
}

pub fn bar_context() -> egui::Context {
    let ctx = egui::Context::default();
    install_fonts(&ctx);
    install_style(&ctx);
    ctx
}

/// Lays out one window bar. `hover` is the part under the laser; `grabbing` while moved.
pub fn paint_bar(ctx: &egui::Context, label: &str, hover: Option<BarPart>, grabbing: bool, focused: bool) -> PanelOutput {
    let mut raw = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, WBAR)),
        max_texture_side: Some(4096),
        ..Default::default()
    };
    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(PPP);
    let full = ctx.run_ui(raw, |ui| {
        let p = ui.painter();
        let bar = Rect::from_min_size(Pos2::ZERO, WBAR).shrink(2.0);
        p.rect(bar, 28.0, CARD, Stroke::new(1.0, if focused { mix(BORDER, ACCENT, 0.6) } else { BORDER }), StrokeKind::Inside);
        let seg = |x0: f32, x1: f32| Rect::from_min_max(pos2(x0, bar.min.y), pos2(x1, bar.max.y)).shrink(5.0);
        let back = seg(bar.min.x, 72.0);
        let grab = seg(72.0, WBAR.x - 219.0);
        let kb = seg(WBAR.x - 219.0, WBAR.x - 146.0);
        let min = seg(WBAR.x - 146.0, WBAR.x - 73.0);
        let close = seg(WBAR.x - 73.0, bar.max.x);
        let hl = |r: Rect, c: Color32| {
            p.rect_filled(r, 23.0, c);
        };
        match hover {
            Some(BarPart::Back) => hl(back, CARD_HI),
            Some(BarPart::Grab) => hl(grab, CARD_HI),
            Some(BarPart::Keyboard) => hl(kb, CARD_HI),
            Some(BarPart::Minimize) => hl(min, CARD_HI),
            Some(BarPart::Close) => hl(close, RED.gamma_multiply(0.4)),
            None => {}
        }
        let lit = |part: BarPart| if hover == Some(part) { TEXT } else { DIM };
        let m = back.center();
        p.add(Shape::line(vec![m + vec2(6.0, -10.0), m + vec2(-6.0, 0.0), m + vec2(6.0, 10.0)], Stroke::new(3.0, lit(BarPart::Back))));
        let title = truncated(label, FontId::new(19.0, bold()), if focused { TEXT } else { DIM }, grab.width() - 110.0);
        let galley = p.layout_job(title);
        p.galley(pos2(grab.min.x + 14.0, grab.center().y - galley.size().y / 2.0), galley, TEXT);
        let grip = Rect::from_center_size(pos2(grab.max.x - 52.0, grab.center().y), vec2(if grabbing { 84.0 } else { 64.0 }, 7.0));
        p.rect_filled(grip, 3.5, if grabbing { ACCENT } else { lit(BarPart::Grab) });
        let m = kb.center();
        let c = lit(BarPart::Keyboard);
        p.rect_stroke(Rect::from_center_size(m, vec2(30.0, 20.0)), 4.0, Stroke::new(2.2, c), StrokeKind::Middle);
        for (i, dx) in [-8.0f32, 0.0, 8.0].iter().enumerate() {
            p.circle_filled(m + vec2(*dx, -3.5), 1.8, c);
            if i < 2 {
                p.circle_filled(m + vec2(dx + 4.0, 1.5), 1.8, c);
            }
        }
        p.line_segment([m + vec2(-6.0, 6.0), m + vec2(6.0, 6.0)], Stroke::new(2.0, c));
        let m = min.center();
        p.line_segment([m + vec2(-9.0, 0.0), m + vec2(9.0, 0.0)], Stroke::new(3.0, lit(BarPart::Minimize)));
        let m = close.center();
        let c = lit(BarPart::Close);
        p.line_segment([m + vec2(-8.0, -8.0), m + vec2(8.0, 8.0)], Stroke::new(3.0, c));
        p.line_segment([m + vec2(-8.0, 8.0), m + vec2(8.0, -8.0)], Stroke::new(3.0, c));
    });
    PanelOutput {
        primitives: ctx.tessellate(full.shapes, full.pixels_per_point),
        textures_delta: full.textures_delta,
        pixels_per_point: full.pixels_per_point,
    }
}

// ---------------------------------------------------------------- VR keyboard

/// Keyboard panel size in points: a strip (voice, suggestions, move grip) over four rows.
pub const KB: Vec2 = vec2(1100.0, 470.0);
const KB_STRIP: f32 = 66.0;
pub const KB_TEX_W: u32 = (KB.x * PPP) as u32;
pub const KB_TEX_H: u32 = (KB.y * PPP) as u32;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum KeyAction {
    Char(char),
    Backspace,
    Enter,
    Shift,
    Symbols,
    Letters,
    Space,
    Left,
    Right,
    Hide,
    /// Voice typing on / off.
    Mic,
    /// A slot of the suggestion strip.
    Suggest(usize),
    /// The grip: drags the keyboard (not a key press).
    Move,
}

/// What the strip's middle shows while voice typing is involved.
#[derive(Clone, Default, PartialEq, Debug)]
pub enum VoiceUi {
    #[default]
    Off,
    /// Listening; what has been heard so far.
    Listening(String),
    /// A short message (nothing heard, no recognizer, ...).
    Note(String),
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct KeyboardState {
    pub symbols: bool,
    pub shift: bool,
    pub caps: bool,
    pub hover: Option<usize>,
    /// Briefly lit after a press.
    pub flash: Option<usize>,
    /// Suggestion slots, left to right: the word as typed, the best fix, another.
    pub suggestions: [Option<String>; 3],
    /// The slot that space would put in (autocorrect), drawn emphasised.
    pub autocorrect: Option<usize>,
    pub voice: VoiceUi,
    pub dragging: bool,
}

pub struct Key {
    pub rect: Rect,
    pub action: KeyAction,
}

/// The middle of the strip, where suggestions and voice text go.
fn strip_middle() -> Rect {
    let unit = (KB.x - 24.0) / 11.0;
    Rect::from_min_max(pos2(12.0 + unit + 8.0, 12.0), pos2(KB.x - 12.0 - unit - 8.0, 12.0 + KB_STRIP)).shrink2(vec2(0.0, 4.0))
}

/// The keys for the current mode, in panel points.
pub fn keyboard_keys(st: &KeyboardState) -> Vec<Key> {
    let unit = (KB.x - 24.0) / 11.0;
    let row_h = (KB.y - 24.0 - KB_STRIP) / 4.0;
    let mut keys = Vec::new();
    // The strip: voice at the left, the grip at the right, suggestions between.
    keys.push(Key { rect: Rect::from_min_size(pos2(12.0, 12.0), vec2(unit, KB_STRIP)).shrink(4.0), action: KeyAction::Mic });
    keys.push(Key { rect: Rect::from_min_size(pos2(KB.x - 12.0 - unit, 12.0), vec2(unit, KB_STRIP)).shrink(4.0), action: KeyAction::Move });
    if st.voice == VoiceUi::Off {
        let mid = strip_middle();
        let w = mid.width() / 3.0;
        for (i, s) in st.suggestions.iter().enumerate() {
            if s.is_some() {
                let rect = Rect::from_min_size(pos2(mid.min.x + i as f32 * w, mid.min.y), vec2(w, mid.height())).shrink2(vec2(3.0, 0.0));
                keys.push(Key { rect, action: KeyAction::Suggest(i) });
            }
        }
    }
    let mut row = |r: usize, items: &[(f32, KeyAction)]| {
        let mut x = 12.0;
        for (w, a) in items {
            if !matches!(a, KeyAction::Char('\0')) {
                let rect = Rect::from_min_size(pos2(x, 12.0 + KB_STRIP + r as f32 * row_h), vec2(w * unit, row_h)).shrink(4.0);
                keys.push(Key { rect, action: *a });
            }
            x += w * unit;
        }
    };
    let chars = |s: &str| s.chars().map(|c| (1.0, KeyAction::Char(c))).collect::<Vec<_>>();
    let gap = (0.5, KeyAction::Char('\0'));
    if st.symbols {
        let mut r0 = chars("1234567890");
        r0.push((1.0, KeyAction::Backspace));
        row(0, &r0);
        let mut r1 = vec![gap];
        r1.extend(chars("@#$%&*-+("));
        r1.push((1.5, KeyAction::Enter));
        row(1, &r1);
        row(2, &chars(")/\\'\":;!?_="));
        row(3, &[(1.5, KeyAction::Letters), (1.0, KeyAction::Left), (5.5, KeyAction::Space), (1.0, KeyAction::Right), (2.0, KeyAction::Hide)]);
    } else {
        let mut r0 = chars("qwertyuiop");
        r0.push((1.0, KeyAction::Backspace));
        row(0, &r0);
        let mut r1 = vec![gap];
        r1.extend(chars("asdfghjkl"));
        r1.push((1.5, KeyAction::Enter));
        row(1, &r1);
        let mut r2 = vec![(1.0, KeyAction::Shift)];
        r2.extend(chars("zxcvbnm,."));
        r2.push((1.0, KeyAction::Shift));
        row(2, &r2);
        row(3, &[(1.5, KeyAction::Symbols), (1.0, KeyAction::Left), (5.5, KeyAction::Space), (1.0, KeyAction::Right), (2.0, KeyAction::Hide)]);
    }
    keys
}

pub fn paint_keyboard(ctx: &egui::Context, st: &KeyboardState) -> PanelOutput {
    let mut raw = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, KB)),
        max_texture_side: Some(4096),
        ..Default::default()
    };
    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(PPP);
    let upper = st.shift || st.caps;
    let full = ctx.run_ui(raw, |ui| {
        let p = ui.painter();
        p.rect(Rect::from_min_size(Pos2::ZERO, KB).shrink(2.0), 30.0, CARD, Stroke::new(1.0, BORDER), StrokeKind::Inside);
        // The strip's middle: voice text, or the separators between suggestion slots.
        let mid = strip_middle();
        match &st.voice {
            VoiceUi::Off => {
                let w = mid.width() / 3.0;
                for i in 1..3 {
                    let x = mid.min.x + i as f32 * w;
                    p.line_segment([pos2(x, mid.min.y + 14.0), pos2(x, mid.max.y - 14.0)], Stroke::new(1.0, BORDER));
                }
            }
            VoiceUi::Listening(heard) => {
                let (text, col) = if heard.is_empty() { ("Listening…", DIM) } else { (heard.as_str(), TEXT) };
                let galley = p.layout_no_wrap(text.to_string(), FontId::proportional(24.0), col);
                // Keep the end of a long utterance in view.
                let x = if galley.size().x > mid.width() - 24.0 { mid.max.x - 12.0 - galley.size().x } else { mid.center().x - galley.size().x / 2.0 };
                p.with_clip_rect(mid).galley(pos2(x, mid.center().y - galley.size().y / 2.0), galley, col);
            }
            VoiceUi::Note(n) => {
                p.text(mid.center(), Align2::CENTER_CENTER, n, FontId::proportional(21.0), DIM);
            }
        }
        for (i, k) in keyboard_keys(st).iter().enumerate() {
            match k.action {
                KeyAction::Suggest(slot) => {
                    let text = st.suggestions[slot].as_deref().unwrap_or("");
                    let hot = st.autocorrect == Some(slot);
                    if st.hover == Some(i) || st.flash == Some(i) {
                        p.rect_filled(k.rect, 12.0, if st.flash == Some(i) { ACCENT } else { CARD_HI });
                    }
                    let font = if hot { FontId::new(25.0, bold()) } else { FontId::proportional(24.0) };
                    let col = if slot == 0 { DIM } else if hot { SKY } else { TEXT };
                    p.with_clip_rect(k.rect).text(k.rect.center(), Align2::CENTER_CENTER, text, font, col);
                    continue;
                }
                KeyAction::Mic => {
                    let on = matches!(st.voice, VoiceUi::Listening(_));
                    let fill = if on { ACCENT } else if st.hover == Some(i) { CARD_HI } else { mix(CARD, BG, 0.5) };
                    p.rect_filled(k.rect, 14.0, fill);
                    let c = k.rect.center();
                    let s = Stroke::new(2.6, if on { TEXT } else { DIM });
                    p.rect_stroke(Rect::from_center_size(c + vec2(0.0, -6.0), vec2(14.0, 24.0)), 7.0, s, StrokeKind::Middle);
                    p.add(Shape::line(vec![c + vec2(-11.0, -2.0), c + vec2(-11.0, 3.0), c + vec2(-6.0, 10.0), c + vec2(0.0, 12.0), c + vec2(6.0, 10.0), c + vec2(11.0, 3.0), c + vec2(11.0, -2.0)], s));
                    p.line_segment([c + vec2(0.0, 12.0), c + vec2(0.0, 18.0)], s);
                    continue;
                }
                KeyAction::Move => {
                    let fill = if st.dragging { ACCENT } else if st.hover == Some(i) { CARD_HI } else { mix(CARD, BG, 0.5) };
                    p.rect_filled(k.rect, 14.0, fill);
                    let c = k.rect.center();
                    for dx in [-7.0, 7.0] {
                        for dy in [-10.0, 0.0, 10.0] {
                            p.circle_filled(c + vec2(dx, dy), 3.2, if st.dragging { TEXT } else { DIM });
                        }
                    }
                    continue;
                }
                _ => {}
            }
            let special = !matches!(k.action, KeyAction::Char(_) | KeyAction::Space);
            let lit = st.flash == Some(i);
            let fill = if lit {
                ACCENT
            } else if st.hover == Some(i) {
                CARD_HI
            } else if special {
                mix(CARD, BG, 0.5)
            } else {
                mix(CARD, CARD_HI, 0.45)
            };
            p.rect_filled(k.rect, 14.0, fill);
            let c = k.rect.center();
            let col = if lit { TEXT } else if special { DIM } else { TEXT };
            let text = |s: &str, size: f32| {
                p.text(c, Align2::CENTER_CENTER, s, FontId::proportional(size), col);
            };
            match k.action {
                KeyAction::Char(ch) => {
                    let s: String = if upper { ch.to_uppercase().collect() } else { ch.to_string() };
                    text(&s, 30.0);
                }
                KeyAction::Space => {
                    p.line_segment([c + vec2(-60.0, 10.0), c + vec2(60.0, 10.0)], Stroke::new(2.5, DIM));
                }
                KeyAction::Backspace => {
                    let s = Stroke::new(2.6, col);
                    p.add(Shape::line(vec![c + vec2(-16.0, 0.0), c + vec2(-6.0, -11.0), c + vec2(16.0, -11.0), c + vec2(16.0, 11.0), c + vec2(-6.0, 11.0), c + vec2(-16.0, 0.0)], s));
                    p.line_segment([c + vec2(0.0, -5.0), c + vec2(9.0, 5.0)], s);
                    p.line_segment([c + vec2(0.0, 5.0), c + vec2(9.0, -5.0)], s);
                }
                KeyAction::Enter => {
                    let s = Stroke::new(2.6, col);
                    p.add(Shape::line(vec![c + vec2(16.0, -12.0), c + vec2(16.0, 4.0), c + vec2(-14.0, 4.0)], s));
                    p.add(Shape::line(vec![c + vec2(-6.0, -4.0), c + vec2(-14.0, 4.0), c + vec2(-6.0, 12.0)], s));
                }
                KeyAction::Shift => {
                    let on = st.shift || st.caps;
                    let s = Stroke::new(2.6, if on { SKY } else { col });
                    p.add(Shape::line(vec![c + vec2(-13.0, 2.0), c + vec2(0.0, -13.0), c + vec2(13.0, 2.0), c + vec2(6.0, 2.0), c + vec2(6.0, 12.0), c + vec2(-6.0, 12.0), c + vec2(-6.0, 2.0), c + vec2(-13.0, 2.0)], s));
                    if st.caps {
                        p.line_segment([c + vec2(-6.0, 17.0), c + vec2(6.0, 17.0)], s);
                    }
                }
                KeyAction::Symbols => text("?123", 22.0),
                KeyAction::Letters => text("ABC", 22.0),
                KeyAction::Left => text("‹", 34.0),
                KeyAction::Right => text("›", 34.0),
                KeyAction::Hide => {
                    let s = Stroke::new(2.6, col);
                    p.rect_stroke(Rect::from_center_size(c + vec2(0.0, -5.0), vec2(34.0, 20.0)), 4.0, s, StrokeKind::Middle);
                    p.add(Shape::line(vec![c + vec2(-7.0, 11.0), c + vec2(0.0, 17.0), c + vec2(7.0, 11.0)], s));
                }
                KeyAction::Mic | KeyAction::Move | KeyAction::Suggest(_) => {}
            }
        }
    });
    PanelOutput {
        primitives: ctx.tessellate(full.shapes, full.pixels_per_point),
        textures_delta: full.textures_delta,
        pixels_per_point: full.pixels_per_point,
    }
}

// ---------------------------------------------------------------- style

fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let load = |path: &str| std::fs::read(path).ok();
    let regular = load("/system/fonts/Roboto-Regular.ttf").or_else(|| load("/system/fonts/RobotoStatic-Regular.ttf"));
    let medium = load("/system/fonts/Roboto-Medium.ttf").or_else(|| load("/system/fonts/RobotoStatic-Medium.ttf"));
    if let Some(bytes) = regular {
        fonts.font_data.insert("roboto".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "roboto".into());
    } else {
        log::warn!("Roboto not found; using egui's built-in font");
    }
    let mut bold_family = Vec::new();
    if let Some(bytes) = medium {
        fonts.font_data.insert("roboto-medium".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        bold_family.push("roboto-medium".to_string());
    }
    bold_family.extend(fonts.families[&FontFamily::Proportional].iter().cloned());
    fonts.families.insert(bold(), bold_family);
    ctx.set_fonts(fonts);
}

fn install_style(ctx: &egui::Context) {
    use egui::TextStyle;
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Heading, FontId::new(30.0, bold())),
            (TextStyle::Body, FontId::proportional(19.0)),
            (TextStyle::Button, FontId::proportional(19.0)),
            (TextStyle::Small, FontId::proportional(15.0)),
            (TextStyle::Monospace, FontId::monospace(16.0)),
        ]
        .into();
        let v = &mut s.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = Color32::TRANSPARENT;
        v.window_fill = BG;
        v.override_text_color = Some(TEXT);
        v.selection.bg_fill = ACCENT;
        v.interact_cursor = Some(egui::CursorIcon::PointingHand);
        s.spacing.item_spacing = vec2(12.0, 12.0);
        s.spacing.scroll.bar_width = 8.0;
        s.spacing.scroll.floating = true;
        s.animation_time = 0.12;
    });
}

// ---------------------------------------------------------------- widgets

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()), f(a.a(), b.a()))
}

/// What to call the headset: its own name for itself once one has streamed.
fn headset_name(st: &Status) -> String {
    let named = |h: &&Headset| !h.name.is_empty();
    st.headsets
        .iter()
        .filter(named)
        .find(|h| h.streaming)
        .or_else(|| st.headset.as_ref().and_then(|c| st.headsets.iter().filter(named).find(|h| h.keys.contains(&c.hostname))))
        .map_or_else(|| "Headset".to_string(), |h| h.name.clone())
}

/// Refresh rates sorted, with near-duplicates (89.9 / 90) merged.
fn rate_list(rates: &[f32]) -> Vec<f32> {
    let mut v: Vec<f32> = rates.iter().copied().filter(|r| *r > 1.0).collect();
    v.sort_by(|a, b| a.total_cmp(b));
    v.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    v
}

fn pct(v: Option<f32>) -> String {
    v.map_or("—".into(), |b| format!("{:.0}%", b * 100.0))
}

fn connection_state(st: &Status) -> (Color32, &'static str) {
    if st.connected {
        (GREEN, if st.link == "USB" { "Streaming · USB" } else { "Streaming · Wi-Fi" })
    } else {
        (RED, "Waiting for headset")
    }
}

fn truncated(text: &str, font: FontId, color: Color32, width: f32) -> LayoutJob {
    let mut job = LayoutJob::simple(text.to_owned(), font, color, width);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job
}

fn paint_background(p: &Painter, r: Rect) {
    p.rect(r, 30.0, BG, Stroke::new(1.5, Color32::from_rgba_premultiplied(110, 104, 230, 140)), StrokeKind::Inside);
    // Soft nebula glows and a scatter of stars, echoing the Harbor sky.
    for (c, rad, col) in [
        (pos2(760.0, 120.0), 230.0, Color32::from_rgba_premultiplied(40, 26, 92, 60)),
        (pos2(300.0, 520.0), 200.0, Color32::from_rgba_premultiplied(18, 30, 90, 50)),
    ] {
        for k in 0..6 {
            let f = 1.0 - k as f32 / 6.0;
            p.circle_filled(c, rad * f, col.gamma_multiply(0.35));
        }
    }
    let mut seed = 0x2545_f491u32;
    for _ in 0..70 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let x = 120.0 + (seed % 860) as f32;
        let y = 20.0 + ((seed >> 10) % 580) as f32;
        let b = 40 + (seed >> 20) % 90;
        p.circle_filled(pos2(x, y), 0.9, Color32::from_rgba_premultiplied(b as u8, b as u8, (b + 30).min(255) as u8, b as u8));
    }
    p.line_segment([pos2(96.0, 28.0), pos2(96.0, r.max.y - 28.0)], Stroke::new(1.0, BORDER.gamma_multiply(0.6)));
}

fn card<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.painter().rect(rect, 20.0, CARD, Stroke::new(1.0, BORDER), StrokeKind::Inside);
    ui.scope_builder(UiBuilder::new().max_rect(rect.shrink2(vec2(20.0, 18.0))), add).inner
}

fn tile(ui: &mut Ui, rect: Rect, id: &str, paint: impl FnOnce(&Painter, Rect, Color32)) -> Response {
    let resp = ui.interact(rect, egui::Id::new(("tile", id)), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let p = ui.painter();
    p.rect(rect, 18.0, mix(CARD, CARD_HI, hover), Stroke::new(1.0, mix(BORDER, ACCENT, hover)), StrokeKind::Inside);
    paint(p, rect, mix(SKY, TEXT, hover));
    resp
}

fn pill(ui: &mut Ui, rect: Rect, label: &str, selected: bool) -> Response {
    pill_id(ui, rect, label, label, selected)
}

/// A pill with its own id, for labels that repeat on one page ("Forget" on each row).
fn pill_id(ui: &mut Ui, rect: Rect, id: impl std::hash::Hash + std::fmt::Debug, label: &str, selected: bool) -> Response {
    let resp = ui.interact(rect, egui::Id::new(("pill", id)), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let p = ui.painter();
    let fill = if selected { ACCENT } else { mix(CARD, CARD_HI, hover) };
    p.rect(rect, rect.height() / 2.0, fill, Stroke::new(1.0, if selected { ACCENT } else { BORDER }), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(16.0), if selected { TEXT } else { mix(DIM, TEXT, hover) });
    resp
}

fn button(ui: &mut Ui, rect: Rect, icon: Icon, label: &str) -> Response {
    let resp = ui.interact(rect, egui::Id::new(("btn", label)), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let p = ui.painter();
    p.rect_filled(rect, rect.height() / 2.0, mix(ACCENT, SKY, hover * 0.4));
    draw_icon(p, icon, rect.left_center() + vec2(28.0, 0.0), 20.0, TEXT);
    p.text(rect.left_center() + vec2(50.0, 0.0), Align2::LEFT_CENTER, label, FontId::new(17.0, bold()), TEXT);
    resp
}

fn toggle(ui: &mut Ui, rect: Rect, on: bool) -> Response {
    let resp = ui.interact(rect, egui::Id::new(("toggle", rect.min.y as i32)), Sense::click());
    let t = ui.ctx().animate_bool_with_time(resp.id, on, 0.15);
    let p = ui.painter();
    p.rect_filled(rect, rect.height() / 2.0, mix(Color32::from_rgb(52, 54, 96), ACCENT, t));
    let r = rect.height() / 2.0 - 4.0;
    let x = egui::lerp((rect.min.x + r + 4.0)..=(rect.max.x - r - 4.0), t);
    p.circle_filled(pos2(x, rect.center().y), r, TEXT);
    resp
}

/// A horizontal slider; returns the new 0..1 value while dragged or clicked.
fn slider(ui: &mut Ui, rect: Rect, value: f32) -> Option<f32> {
    let resp = ui.interact(rect, egui::Id::new(("slider", rect.min.y as i32)), Sense::click_and_drag());
    let p = ui.painter();
    let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 6.0));
    p.rect_filled(track, 3.0, Color32::from_rgb(52, 54, 96));
    let x = egui::lerp(track.min.x..=track.max.x, value.clamp(0.0, 1.0));
    p.rect_filled(Rect::from_min_max(track.min, pos2(x, track.max.y)), 3.0, ACCENT);
    p.circle_filled(pos2(x, rect.center().y), if resp.hovered() || resp.dragged() { 12.0 } else { 10.0 }, TEXT);
    if resp.dragged() || resp.clicked() {
        resp.interact_pointer_pos().map(|pos| ((pos.x - track.min.x) / track.width()).clamp(0.0, 1.0))
    } else {
        None
    }
}

fn chip(p: &Painter, right: f32, y: f32, label: &str, battery: Option<f32>, dot: Option<Color32>) -> f32 {
    let text = match battery {
        Some(b) => format!("{label}  {:.0}%", b * 100.0),
        None => label.to_string(),
    };
    let g = p.layout_no_wrap(text, FontId::proportional(16.0), TEXT);
    let w = g.size().x + if dot.is_some() { 40.0 } else { 26.0 };
    let r = Rect::from_min_size(pos2(right - w, y - 17.0), vec2(w, 34.0));
    p.rect(r, 17.0, CARD, Stroke::new(1.0, BORDER), StrokeKind::Inside);
    let mut x = r.min.x + 13.0;
    if let Some(c) = dot {
        p.circle_filled(pos2(x + 4.0, y), 5.0, c);
        x += 14.0;
    }
    p.galley(pos2(x, y - g.size().y / 2.0), g, TEXT);
    r.min.x
}

fn badge(p: &Painter, at: Pos2, label: &str, color: Color32) {
    let g = p.layout_no_wrap(label.to_string(), FontId::proportional(13.0), color);
    let r = Rect::from_min_size(at, g.size() + vec2(18.0, 8.0));
    p.rect(r, 11.0, Color32::from_rgba_premultiplied(8, 10, 30, 200), Stroke::new(1.0, color.gamma_multiply(0.7)), StrokeKind::Inside);
    p.galley(r.min + vec2(9.0, 4.0), g, color);
}

fn badge_right(p: &Painter, right_center: Pos2, label: &str, color: Color32) {
    let g = p.layout_no_wrap(label.to_string(), FontId::proportional(13.0), color);
    let size = g.size() + vec2(18.0, 8.0);
    badge(p, pos2(right_center.x - size.x, right_center.y - size.y / 2.0), label, color);
}

fn battery_bar(p: &Painter, r: Rect, v: Option<f32>) {
    p.rect_filled(r, 6.0, Color32::from_rgb(40, 42, 84));
    if let Some(v) = v {
        let c = if v > 0.3 { GREEN } else if v > 0.15 { AMBER } else { RED };
        p.rect_filled(Rect::from_min_size(r.min, vec2(r.width() * v.clamp(0.02, 1.0), r.height())), 6.0, c);
    }
}

fn sparkline(p: &Painter, r: Rect, data: &VecDeque<f32>, top: f32, color: Color32) {
    if data.len() < 2 {
        return;
    }
    let n = data.len();
    let pts: Vec<Pos2> = data
        .iter()
        .enumerate()
        .map(|(i, v)| pos2(r.min.x + r.width() * i as f32 / (n - 1) as f32, r.max.y - r.height() * (v / top).clamp(0.0, 1.0)))
        .collect();
    p.add(Shape::line(pts, Stroke::new(1.6, color)));
}

fn local_clock() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let h = tm.tm_hour % 12;
        format!("{}:{:02} {}", if h == 0 { 12 } else { h }, tm.tm_min, if tm.tm_hour < 12 { "AM" } else { "PM" })
    }
}

// ---------------------------------------------------------------- icons

#[derive(Clone, Copy)]
enum Icon {
    Home,
    Library,
    Apps,
    Headset,
    Stream,
    Settings,
    Recenter,
    Grid,
    Eye,
    Play,
    Star,
    Cardboard,
}

/// Simple line icons, drawn at `c` inside a `s` x `s` box.
fn draw_icon(p: &Painter, icon: Icon, c: Pos2, s: f32, col: Color32) {
    let w = (s * 0.075).max(1.6);
    let st = Stroke::new(w, col);
    let h = s / 2.0;
    let at = |x: f32, y: f32| c + vec2(x * h, y * h);
    match icon {
        Icon::Home => {
            p.add(Shape::line(vec![at(-0.85, 0.0), at(0.0, -0.8), at(0.85, 0.0)], st));
            p.add(Shape::line(vec![at(-0.6, -0.2), at(-0.6, 0.8), at(0.6, 0.8), at(0.6, -0.2)], st));
            p.rect_stroke(Rect::from_min_max(at(-0.18, 0.3), at(0.18, 0.8)), 1.0, st, StrokeKind::Middle);
        }
        Icon::Library => {
            p.rect_stroke(Rect::from_min_max(at(-0.8, -0.7), at(-0.35, 0.8)), 2.0, st, StrokeKind::Middle);
            p.rect_stroke(Rect::from_min_max(at(-0.2, -0.7), at(0.25, 0.8)), 2.0, st, StrokeKind::Middle);
            p.add(Shape::line(vec![at(0.42, -0.62), at(0.82, -0.72), at(0.95, 0.72), at(0.55, 0.82), at(0.42, -0.62)], st));
        }
        Icon::Apps => {
            for i in -1..=1 {
                for j in -1..=1 {
                    p.rect_filled(Rect::from_center_size(at(i as f32 * 0.62, j as f32 * 0.62), vec2(s * 0.2, s * 0.2)), s * 0.05, col);
                }
            }
        }
        Icon::Headset => {
            let visor = Rect::from_min_max(at(-0.92, -0.45), at(0.92, 0.42));
            p.rect_stroke(visor, s * 0.16, st, StrokeKind::Middle);
            p.circle_stroke(at(-0.42, 0.0), s * 0.15, st);
            p.circle_stroke(at(0.42, 0.0), s * 0.15, st);
            p.add(Shape::line(vec![at(-0.12, 0.42), at(0.0, 0.25), at(0.12, 0.42)], st));
            p.line_segment([at(-0.92, -0.1), at(-1.0, -0.1)], st);
            p.line_segment([at(0.92, -0.1), at(1.0, -0.1)], st);
        }
        Icon::Stream => {
            p.circle_filled(at(0.0, 0.55), s * 0.08, col);
            for (k, r) in [0.45f32, 0.8, 1.15].into_iter().enumerate() {
                let pts: Vec<Pos2> = (0..=12)
                    .map(|i| {
                        let a = -std::f32::consts::FRAC_PI_2 + (i as f32 / 12.0 - 0.5) * 1.6;
                        at(0.0, 0.55) + vec2(a.cos(), a.sin()) * r * h
                    })
                    .collect();
                p.add(Shape::line(pts, Stroke::new(w, col.gamma_multiply(1.0 - k as f32 * 0.15))));
            }
        }
        Icon::Settings => {
            p.circle_stroke(c, h * 0.55, st);
            p.circle_stroke(c, h * 0.2, st);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::TAU / 8.0;
                let d = vec2(a.cos(), a.sin());
                p.line_segment([c + d * h * 0.62, c + d * h * 0.92], Stroke::new(w * 1.8, col));
            }
        }
        Icon::Recenter => {
            p.circle_stroke(c, h * 0.55, st);
            p.circle_filled(c, h * 0.14, col);
            for d in [vec2(1.0, 0.0), vec2(-1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, -1.0)] {
                p.line_segment([c + d * h * 0.65, c + d * h * 0.98], st);
            }
        }
        Icon::Grid => {
            for i in 0..=3 {
                let t = -0.8 + i as f32 * 0.533;
                p.line_segment([at(t, -0.8), at(t, 0.8)], st);
                p.line_segment([at(-0.8, t), at(0.8, t)], st);
            }
        }
        Icon::Eye => {
            let top: Vec<Pos2> = (0..=16).map(|i| { let t = i as f32 / 16.0 * 2.0 - 1.0; at(t * 0.95, -0.55 * (1.0 - t * t)) }).collect();
            let bot: Vec<Pos2> = (0..=16).map(|i| { let t = i as f32 / 16.0 * 2.0 - 1.0; at(t * 0.95, 0.55 * (1.0 - t * t)) }).collect();
            p.add(Shape::line(top, st));
            p.add(Shape::line(bot, st));
            p.circle_stroke(c, h * 0.25, st);
            p.line_segment([at(-0.8, 0.8), at(0.8, -0.8)], st);
        }
        Icon::Play => {
            p.add(Shape::convex_polygon(vec![at(-0.5, -0.7), at(0.75, 0.0), at(-0.5, 0.7)], col, Stroke::NONE));
        }
        Icon::Star => {
            let mut pts = Vec::new();
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::TAU / 8.0 - std::f32::consts::FRAC_PI_2;
                let r = if i % 2 == 0 { 1.0 } else { 0.28 };
                pts.push(c + vec2(a.cos(), a.sin()) * r * h);
            }
            pts.push(pts[0]);
            p.add(Shape::line(pts, st));
            p.circle_filled(c, h * 0.12, col);
        }
        Icon::Cardboard => {
            p.add(Shape::line(vec![at(-0.95, -0.5), at(0.95, -0.5), at(0.95, 0.6), at(0.25, 0.6), at(0.0, 0.25), at(-0.25, 0.6), at(-0.95, 0.6), at(-0.95, -0.5)], st));
            p.circle_stroke(at(-0.45, 0.0), s * 0.13, st);
            p.circle_stroke(at(0.45, 0.0), s * 0.13, st);
        }
    }
}
