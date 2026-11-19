#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod ambient;
mod ui;
mod wiz;

use eframe::egui;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Must match the installed .desktop file name (see local.lights.Lights.desktop).
#[cfg(target_os = "linux")]
const APP_ID: &str = "local.lights.Lights";

#[derive(Clone)]
struct Bulb {
    ip: String,
    on: bool,
    rgb: [u8; 3],
    bri: u8, // 1..=100 %
    wiz: wiz::Extra,
    ambient: bool, // followed by ambient mode
}

enum Msg {
    Found(Vec<Bulb>),
    Status(String),
    Ambient([u8; 3], egui::ColorImage),
    Shortcut(String),
}

type Bulbs = Arc<Mutex<Vec<Bulb>>>;

struct App {
    bulbs: Bulbs,
    ambient_on: Arc<AtomicBool>,
    ambient_secs: Arc<AtomicU64>,
    ambient_last: Option<([u8; 3], egui::TextureHandle, String)>,
    history: Vec<[u8; 3]>, // captured colors, most recent first
    shortcut: String,
    status: String,
    searching: bool,
    all_rgb: [u8; 3],
    all_bri: u8,
    all_wiz: wiz::Extra,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    cmd: Sender<Bulb>,
}

/// Sends commands off the UI thread; keeps only the latest state per bulb
/// so dragging a slider doesn't flood the network.
fn worker(rx: Receiver<Bulb>, tx: Sender<Msg>, ctx: egui::Context) {
    while let Ok(first) = rx.recv() {
        let mut latest = HashMap::new();
        for b in std::iter::once(first).chain(rx.try_iter()) {
            latest.insert(b.ip.clone(), b);
        }
        for b in latest.into_values() {
            if let Err(e) = wiz::set(&b.ip, b.on, b.rgb, b.bri, &b.wiz) {
                tx.send(Msg::Status(format!("WiZ {}: {e}", b.ip))).ok();
                ctx.request_repaint();
            }
        }
    }
}

/// Ambient mode: runs on its own thread, since the UI may stop repainting while the window is hidden.
fn ambient_loop(bulbs: Bulbs, on: Arc<AtomicBool>, secs: Arc<AtomicU64>, cmd: Sender<Bulb>, tx: Sender<Msg>, ctx: egui::Context) {
    let mut last: Option<[u8; 3]> = None;
    loop {
        let was_on = on.load(Relaxed);
        if !was_on {
            // Bulbs may have been changed by hand meanwhile: reapply when re-enabled.
            last = None;
        }
        if was_on && !bulbs.lock().unwrap().is_empty() {
            match ambient::capture() {
                Ok(thumb) => {
                    let rgb = ambient::ambient_color(&thumb);
                    let skip = last.is_some_and(|l| ambient::is_close(l, rgb));
                    if !skip {
                        last = Some(rgb);
                    }
                    for b in bulbs.lock().unwrap().iter_mut().filter(|b| !skip && b.ambient && b.on) {
                        b.rgb = rgb;
                        (b.wiz.mode, b.wiz.c, b.wiz.w) = (wiz::Mode::Color, 0, 0);
                        cmd.send(b.clone()).ok();
                    }
                    let size = [thumb.width() as usize, thumb.height() as usize];
                    tx.send(Msg::Ambient(rgb, egui::ColorImage::from_rgb(size, thumb.as_raw()))).ok();
                }
                Err(e) => {
                    // Otherwise a refusal in the portal dialog would reopen it every interval.
                    on.store(false, Relaxed);
                    tx.send(Msg::Status(format!("Ambient disabled: {e}"))).ok();
                }
            }
            ctx.request_repaint();
        }
        // Sleep in small steps to react immediately to an on/off change.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(secs.load(Relaxed)) && on.load(Relaxed) == was_on {
            thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Global shortcut via the XDG GlobalShortcuts portal; KDE asks for confirmation on first launch.
#[cfg(target_os = "linux")]
fn shortcut_loop(bulbs: Bulbs, on: Arc<AtomicBool>, tx: Sender<Msg>, ctx: egui::Context) {
    use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut, Shortcut};
    use futures_util::StreamExt;
    const ID: &str = "toggle-ambient";
    let show = |list: &[Shortcut]| {
        if let Some(s) = list.iter().find(|s| s.id() == ID) {
            tx.send(Msg::Shortcut(s.trigger_description().to_string())).ok();
            ctx.request_repaint();
        }
    };
    let res = zruntime::block_on(async {
        // May fail on an old portal: carry on without an app id.
        if let Ok(id) = APP_ID.try_into() {
            ashpd::register_host_app(id).await.ok();
        }
        let gs = GlobalShortcuts::new().await?;
        let session = gs.create_session(Default::default()).await?;
        let new = NewShortcut::new(ID, "Ambient mode on/off").preferred_trigger("CTRL+ALT+L");
        show(gs.bind_shortcuts(&session, &[new], None, Default::default()).await?.response()?.shortcuts());
        let activated = gs.receive_activated().await?.map(|a| a.shortcut_id() == ID);
        let changed = gs.receive_shortcuts_changed().await?.map(|c| {
            show(c.shortcuts());
            false
        });
        let mut events = futures_util::stream::select(activated, changed);
        while let Some(toggle) = events.next().await {
            if toggle && !bulbs.lock().unwrap().is_empty() {
                on.fetch_xor(true, Relaxed);
                ctx.request_repaint();
            }
        }
        Ok::<_, ashpd::Error>(())
    });
    if let Err(e) = res {
        tx.send(Msg::Status(format!("Global shortcut unavailable: {e}"))).ok();
        ctx.request_repaint();
    }
}

impl App {
    fn new(cc: &eframe::CreationContext) -> Self {
        let secs = cc.storage.and_then(|s| eframe::get_value::<u64>(s, "ambient_secs")).unwrap_or(60);
        let history = cc.storage.and_then(|s| eframe::get_value(s, "history")).unwrap_or_default();
        ui::theme(&cc.egui_ctx);
        let (tx, rx) = channel();
        let (cmd, cmd_rx) = channel();
        let (wtx, ctx) = (tx.clone(), cc.egui_ctx.clone());
        thread::spawn(move || worker(cmd_rx, wtx, ctx));
        let bulbs = Bulbs::default();
        let (ambient_on, ambient_secs) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(secs)));
        let (b, o, s, c, t, ctx) =
            (bulbs.clone(), ambient_on.clone(), ambient_secs.clone(), cmd.clone(), tx.clone(), cc.egui_ctx.clone());
        thread::spawn(move || ambient_loop(b, o, s, c, t, ctx));
        #[cfg(target_os = "linux")]
        {
            let (b, o, t, ctx) = (bulbs.clone(), ambient_on.clone(), tx.clone(), cc.egui_ctx.clone());
            thread::spawn(move || shortcut_loop(b, o, t, ctx));
        }
        let mut app = App {
            bulbs,
            ambient_on,
            ambient_secs,
            ambient_last: None,
            history,
            shortcut: "…".into(),
            status: String::new(),
            searching: false,
            all_rgb: [255, 255, 255],
            all_bri: 100,
            all_wiz: wiz::Extra::default(),
            tx,
            rx,
            cmd,
        };
        app.search(&cc.egui_ctx);
        app
    }

    fn search(&mut self, ctx: &egui::Context) {
        self.searching = true;
        self.status = "Searching…".into();
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            match wiz::discover() {
                Ok(found) => {
                    let bulbs = found.into_iter().map(|s| Bulb {
                        ip: s.ip,
                        on: s.on,
                        rgb: s.rgb,
                        bri: s.dimming,
                        wiz: s.extra,
                        ambient: true,
                    });
                    tx.send(Msg::Found(bulbs.collect())).ok();
                }
                Err(e) => {
                    tx.send(Msg::Found(Vec::new())).ok();
                    tx.send(Msg::Status(format!("WiZ: {e}"))).ok();
                }
            }
            ctx.request_repaint();
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Found(mut bulbs) => {
                    self.searching = false;
                    self.status = format!("{} bulb(s) found", bulbs.len());
                    if bulbs.is_empty() {
                        self.ambient_on.store(false, Relaxed);
                    }
                    let mut old = self.bulbs.lock().unwrap();
                    for b in bulbs.iter_mut() {
                        if let Some(o) = old.iter().find(|o| o.ip == b.ip) {
                            b.ambient = o.ambient;
                        }
                    }
                    *old = bulbs;
                }
                Msg::Status(s) => self.status = s,
                Msg::Ambient(rgb, img) => {
                    let tex = ctx.load_texture("ambient", img, Default::default());
                    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    // shortcut: UTC time (no timezone crate); add chrono/time if local time matters.
                    let time = format!("{:02}:{:02}:{:02} UTC", secs / 3600 % 24, secs / 60 % 60, secs % 60);
                    self.ambient_last = Some((rgb, tex, time));
                    if !self.history.first().is_some_and(|&h| ambient::is_close(h, rgb)) {
                        self.history.insert(0, rgb);
                        self.history.truncate(25);
                    }
                }
                Msg::Shortcut(s) => self.shortcut = s,
            }
        }

        use egui::{Align, Layout, Margin, RichText, Slider, Stroke, vec2};
        let rtl = || Layout::right_to_left(Align::Center);
        let bulbs_arc = self.bulbs.clone();
        let mut bulbs = bulbs_arc.lock().unwrap();
        let ambient_on = self.ambient_on.load(Relaxed);

        egui::Panel::top("header")
            .frame(egui::Frame::new().fill(ui::BG).inner_margin(Margin { left: 24, right: 24, top: 20, bottom: 12 }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    egui::Frame::new()
                        .fill(ui::CONTROL)
                        .stroke(Stroke::new(1.0, ui::STROKE))
                        .corner_radius(12)
                        .inner_margin(10)
                        .show(ui, |ui| ui.label(RichText::new("💡").size(20.0).color(ui::ACCENT)));
                    ui.vertical(|ui| {
                        let n = bulbs.iter().filter(|b| b.on).count();
                        let s = if n > 1 { "s" } else { "" };
                        let amb = if ambient_on { "active" } else { "paused" };
                        ui.label(RichText::new("Lights").size(22.0).strong());
                        ui.label(ui::muted(format!("{n} bulb{s} on · ambient {amb}")));
                    });
                    ui.with_layout(rtl(), |ui| {
                        let search = egui::Button::new(RichText::new("Search").color(ui::ON_ACCENT).strong())
                            .fill(ui::ACCENT)
                            .stroke(Stroke::NONE)
                            .min_size(vec2(0.0, 40.0));
                        if ui.add_enabled(!self.searching, search).clicked() {
                            self.search(ctx);
                        }
                        if self.searching {
                            ui.spinner();
                        }
                    });
                });
            });

        egui::Panel::bottom("status")
            .frame(egui::Frame::new().fill(egui::Color32::from_rgb(0x12, 0x14, 0x19)).inner_margin(Margin::symmetric(24, 10)))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui::dot(ui, if bulbs.is_empty() { ui::GREY } else { ui::GREEN });
                    ui.label(ui::muted(format!("{} WiZ bulbs detected", bulbs.len())).size(12.0));
                    ui.add_space(14.0);
                    ui.label(ui::muted(&self.status).size(12.0));
                });
            });

        egui::Panel::right("aside")
            .exact_size(384.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(ui::BG).inner_margin(Margin { left: 0, right: 24, top: 8, bottom: 16 }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui::card(ui, 18, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Ambient").size(16.0).strong());
                                ui.label(ui::muted("Main screen color"));
                            });
                            ui.with_layout(rtl(), |ui| {
                                let mut on = ambient_on;
                                let r = ui.add_enabled_ui(!bulbs.is_empty(), |ui| ui::toggle_switch(ui, &mut on)).inner;
                                if r.on_disabled_hover_text("No bulbs found").changed() {
                                    self.ambient_on.store(on, Relaxed);
                                }
                            });
                        });
                        if let Some((c, tex, time)) = &self.ambient_last {
                            let img = egui::Image::new(tex)
                                .max_width(ui.available_width())
                                .corner_radius(12)
                                .tint(egui::Color32::WHITE.gamma_multiply(if ambient_on { 1.0 } else { 0.45 }));
                            let rect = ui.add(img).rect;
                            let p = ui.painter();
                            let text = format!("Extracted color {}", ui::hex(*c));
                            let galley = p.layout_no_wrap(text, egui::FontId::proportional(12.0), ui::TEXT);
                            let pill = egui::Rect::from_min_size(
                                rect.left_bottom() + vec2(10.0, -40.0),
                                vec2(galley.size().x + 40.0, 30.0),
                            );
                            p.rect_filled(pill, 15.0, egui::Color32::from_rgba_unmultiplied(14, 16, 20, 210));
                            p.circle_filled(pill.left_center() + vec2(15.0, 0.0), 9.0, ui::rgb(*c));
                            p.galley(pill.left_center() + vec2(30.0, -galley.size().y / 2.0), galley, ui::TEXT);
                            ui.label(ui::muted(format!("Last capture: {time}")));
                        } else {
                            ui.label(ui::muted("No capture yet."));
                        }
                        let mut secs = self.ambient_secs.load(Relaxed);
                        if ui::labeled(ui, "Capture interval", format!("{secs} s"), Slider::new(&mut secs, 5..=600)) {
                            self.ambient_secs.store(secs, Relaxed);
                        }
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.label(ui::muted("Shortcut"));
                            for k in self.shortcut.split('+') {
                                ui::kbd(ui, k.trim());
                            }
                            ui.with_layout(rtl(), |ui| {
                                if ui.button("Edit…").on_hover_text("Opens KDE shortcuts; search for \"Lights\"").clicked() {
                                    if let Err(e) = std::process::Command::new("systemsettings").arg("kcm_keys").spawn() {
                                        self.status = format!("Could not open shortcuts: {e}");
                                    }
                                }
                            });
                        });
                    });
                    ui.add_space(12.0);

                    ui::card(ui, 18, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Color history").size(16.0).strong());
                            ui.with_layout(rtl(), |ui| {
                                if ui.add(egui::Button::new(ui::muted("Clear")).frame(false)).clicked() {
                                    self.history.clear();
                                }
                            });
                        });
                        let gap = 10.0;
                        let cell = (ui.available_width() - 5.0 * gap) / 6.0;
                        ui.spacing_mut().item_spacing = vec2(gap, gap);
                        let mut picked = None;
                        for row in self.history.chunks(6) {
                            ui.horizontal(|ui| {
                                for &c in row {
                                    let (rect, resp) = ui.allocate_exact_size(vec2(cell, cell), egui::Sense::click());
                                    if c == self.all_rgb {
                                        let ring = Stroke::new(2.0, ui::ACCENT);
                                        ui.painter().rect_stroke(rect.expand(3.0), 14, ring, egui::StrokeKind::Outside);
                                    }
                                    ui.painter().rect_filled(rect, 12, ui::rgb(c));
                                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(ui::hex(c)).clicked() {
                                        picked = Some(c);
                                    }
                                }
                            });
                        }
                        if let Some(c) = picked {
                            // Otherwise the next capture would overwrite the picked color.
                            self.ambient_on.store(false, Relaxed);
                            self.all_rgb = c;
                            for bulb in bulbs.iter_mut().filter(|b| b.ambient) {
                                (bulb.on, bulb.rgb) = (true, c);
                                (bulb.wiz.mode, bulb.wiz.c, bulb.wiz.w) = (wiz::Mode::Color, 0, 0);
                                self.cmd.send(bulb.clone()).ok();
                            }
                        }
                        ui.label(ui::muted("Click a swatch to apply it to the bulbs that follow ambient mode.").size(12.0));
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ui::BG).inner_margin(Margin { left: 24, right: 20, top: 8, bottom: 16 }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // "All bulbs" card: every change is applied to all bulbs.
                    let mut apply: Option<Box<dyn Fn(&mut Bulb)>> = None;
                    let mut all_on = bulbs.iter().any(|b| b.on);
                    ui::card(ui, 18, |ui| {
                        ui.horizontal_top(|ui| {
                            egui::Frame::new()
                                .fill(ui::BG)
                                .corner_radius(66)
                                .inner_margin(18)
                                .show(ui, |ui| ui::orb(ui, 96.0, self.all_rgb, all_on, self.all_bri));
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    if ui::toggle_switch(ui, &mut all_on).changed() {
                                        apply = Some(Box::new(move |b| b.on = all_on));
                                    }
                                    ui.label(RichText::new("All bulbs").size(18.0).strong());
                                });
                                if ui::wiz_controls(ui, &mut self.all_rgb, &mut self.all_wiz) {
                                    let (c, x) = (self.all_rgb, self.all_wiz);
                                    apply = Some(Box::new(move |b| (b.on, b.rgb, b.wiz) = (true, c, x)));
                                }
                                let value = format!("{} %", self.all_bri);
                                if ui::labeled(ui, "Brightness", value, Slider::new(&mut self.all_bri, 1..=100)) {
                                    let bri = self.all_bri;
                                    apply = Some(Box::new(move |b| (b.on, b.bri) = (true, bri)));
                                }
                                ui.horizontal(|ui| {
                                    let (rect, _) = ui.allocate_exact_size(vec2(22.0, 22.0), egui::Sense::hover());
                                    ui.painter().rect_filled(rect, 6, ui::rgb(self.all_rgb));
                                    ui.label(ui::muted("Applied color"));
                                    ui.label(ui::hex(self.all_rgb));
                                });
                            });
                        });
                    });
                    if let Some(f) = apply {
                        for b in bulbs.iter_mut() {
                            f(b);
                            self.cmd.send(b.clone()).ok();
                        }
                    }
                    ui.add_space(12.0);

                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Bulbs").size(15.0).strong());
                        let n = bulbs.iter().filter(|b| b.on).count();
                        ui.with_layout(rtl(), |ui| ui.label(ui::muted(format!("{n} on of {}", bulbs.len()))));
                    });
                    if bulbs.is_empty() {
                        ui.label(ui::muted("No bulbs. Run a search."));
                    }
                    let cols = ((ui.available_width() + 14.0) / 264.0).floor().max(1.0) as usize;
                    ui.columns(cols, |cs| {
                        for (i, b) in bulbs.iter_mut().enumerate() {
                            let ui = &mut cs[i % cols];
                            ui.push_id(b.ip.clone(), |ui| {
                                ui::card(ui, 16, |ui| {
                                    let mut changed = false;
                                    ui.horizontal(|ui| {
                                        ui::orb(ui, 40.0, b.rgb, b.on, b.bri);
                                        ui.vertical(|ui| {
                                            let mode = ui::mode_name(b.wiz.mode);
                                            let status = if b.on { format!("{mode} · {}", ui::hex(b.rgb)) } else { "Off".into() };
                                            ui.label(RichText::new(format!("WiZ {}", b.ip)).strong());
                                            ui.label(ui::muted(status).size(12.0));
                                        });
                                        ui.with_layout(rtl(), |ui| changed |= ui::toggle_switch(ui, &mut b.on).changed());
                                    });
                                    let value = format!("{} %", b.bri);
                                    changed |= ui::labeled(ui, "Brightness", value, Slider::new(&mut b.bri, 1..=100));
                                    changed |= ui::wiz_controls(ui, &mut b.rgb, &mut b.wiz);
                                    ui.checkbox(&mut b.ambient, "Follows ambient");
                                    if changed {
                                        self.cmd.send(b.clone()).ok();
                                    }
                                });
                            });
                            ui.add_space(6.0);
                        }
                    });
                });
            });
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "ambient_secs", &self.ambient_secs.load(Relaxed));
        eframe::set_value(storage, "history", &self.history);
    }
}

fn main() -> eframe::Result {
    // The Vulkan backend crashes on some Windows drivers; use DX12 unless the user sets WGPU_BACKEND.
    if cfg!(windows) && std::env::var_os("WGPU_BACKEND").is_none() {
        // SAFETY: no other thread exists yet.
        unsafe { std::env::set_var("WGPU_BACKEND", "dx12") };
    }
    eframe::run_native(
        "Lights",
        eframe::NativeOptions::default(),
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}
