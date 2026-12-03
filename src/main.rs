#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod ambient;
mod ui;
mod wiz;

use eframe::egui;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Must match the installed .desktop file name (see local.lights.Lights.desktop).
#[cfg(target_os = "linux")]
const APP_ID: &str = "local.lights.Lights";

/// Max ambient colors; always extracted so the UI can reapply without a new capture.
const MAX_COLORS: usize = 5;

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
    Ambient(Palette, egui::ColorImage),
    Shortcut(String),
}

type Bulbs = Arc<Mutex<Vec<Bulb>>>;
/// Ambient colors, most used first, with their share in %.
type Palette = Vec<([u8; 3], u8)>;

struct App {
    bulbs: Bulbs,
    ambient_on: Arc<AtomicBool>,
    ambient_secs: Arc<AtomicU64>,
    ambient_n: Arc<AtomicUsize>,
    ambient_last: Option<(Palette, egui::TextureHandle, String)>,
    order: Vec<String>, // bulb IPs, primary first; keeps offline bulbs
    history: Vec<Vec<[u8; 3]>>, // applied ambients, most recent first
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

/// Bulb n°i gets color i; the last color repeats on the remaining bulbs, extra colors are ignored.
fn apply_ambient(bulbs: &mut [Bulb], colors: &[[u8; 3]], cmd: &Sender<Bulb>) {
    for (i, b) in bulbs.iter_mut().enumerate().filter(|(_, b)| b.ambient && b.on) {
        b.rgb = colors[i.min(colors.len() - 1)];
        (b.wiz.mode, b.wiz.c, b.wiz.w) = (wiz::Mode::Color, 0, 0);
        cmd.send(b.clone()).ok();
    }
}

/// Same colors in the same order, within `is_close` tolerance.
fn same_ambient(a: &[[u8; 3]], b: &[[u8; 3]]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| ambient::is_close(x, y))
}

/// Current bulb IPs first, then the saved ones not found this time.
fn sync_order(order: &mut Vec<String>, bulbs: &[Bulb]) {
    let mut ips: Vec<String> = bulbs.iter().map(|b| b.ip.clone()).collect();
    ips.extend(order.drain(..).filter(|ip| !bulbs.iter().any(|b| b.ip == *ip)));
    *order = ips;
}

/// Ambient mode: runs on its own thread, since the UI may stop repainting while the window is hidden.
fn ambient_loop(
    bulbs: Bulbs,
    on: Arc<AtomicBool>,
    secs: Arc<AtomicU64>,
    n: Arc<AtomicUsize>,
    cmd: Sender<Bulb>,
    tx: Sender<Msg>,
    ctx: egui::Context,
) {
    let mut last: Option<Vec<[u8; 3]>> = None;
    loop {
        let was_on = on.load(Relaxed);
        if !was_on {
            // Bulbs may have been changed by hand meanwhile: reapply when re-enabled.
            last = None;
        }
        if was_on && !bulbs.lock().unwrap().is_empty() {
            match ambient::capture() {
                Ok(thumb) => {
                    let top = ambient::top_colors(&thumb, MAX_COLORS);
                    let colors: Vec<_> = top.iter().take(n.load(Relaxed)).map(|c| c.0).collect();
                    let skip = last.as_ref().is_some_and(|l| same_ambient(l, &colors));
                    if !skip {
                        apply_ambient(&mut bulbs.lock().unwrap(), &colors, &cmd);
                        last = Some(colors);
                    }
                    let size = [thumb.width() as usize, thumb.height() as usize];
                    tx.send(Msg::Ambient(top, egui::ColorImage::from_rgb(size, thumb.as_raw()))).ok();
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
        let history = cc.storage.and_then(|s| eframe::get_value(s, "ambient_history")).unwrap_or_default();
        let order = cc.storage.and_then(|s| eframe::get_value(s, "order")).unwrap_or_default();
        let n = cc.storage.and_then(|s| eframe::get_value::<usize>(s, "ambient_colors")).unwrap_or(1).clamp(1, MAX_COLORS);
        ui::theme(&cc.egui_ctx);
        let (tx, rx) = channel();
        let (cmd, cmd_rx) = channel();
        let (wtx, ctx) = (tx.clone(), cc.egui_ctx.clone());
        thread::spawn(move || worker(cmd_rx, wtx, ctx));
        let bulbs = Bulbs::default();
        let (ambient_on, ambient_secs) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(secs)));
        let ambient_n = Arc::new(AtomicUsize::new(n));
        let (b, o, s, n, c, t, ctx) = (
            bulbs.clone(),
            ambient_on.clone(),
            ambient_secs.clone(),
            ambient_n.clone(),
            cmd.clone(),
            tx.clone(),
            cc.egui_ctx.clone(),
        );
        thread::spawn(move || ambient_loop(b, o, s, n, c, t, ctx));
        #[cfg(target_os = "linux")]
        {
            let (b, o, t, ctx) = (bulbs.clone(), ambient_on.clone(), tx.clone(), cc.egui_ctx.clone());
            thread::spawn(move || shortcut_loop(b, o, t, ctx));
        }
        let mut app = App {
            bulbs,
            ambient_on,
            ambient_secs,
            ambient_n,
            ambient_last: None,
            order,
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
                    bulbs.sort_by_key(|b| self.order.iter().position(|ip| *ip == b.ip).unwrap_or(usize::MAX));
                    sync_order(&mut self.order, &bulbs);
                    *old = bulbs;
                }
                Msg::Status(s) => self.status = s,
                Msg::Ambient(top, img) => {
                    let colors: Vec<_> = top.iter().take(self.ambient_n.load(Relaxed)).map(|c| c.0).collect();
                    let tex = ctx.load_texture("ambient", img, Default::default());
                    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    // shortcut: UTC time (no timezone crate); add chrono/time if local time matters.
                    let time = format!("{:02}:{:02}:{:02} UTC", secs / 3600 % 24, secs / 60 % 60, secs % 60);
                    self.ambient_last = Some((top, tex, time));
                    if !self.history.first().is_some_and(|h| same_ambient(h, &colors)) {
                        self.history.insert(0, colors);
                        self.history.truncate(10);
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
        let n_colors = self.ambient_n.load(Relaxed);
        // Colors actually used: the screen may show fewer hues than asked.
        let n_used = self.ambient_last.as_ref().map_or(n_colors, |l| l.0.len().min(n_colors));
        let color_of = |i: usize| i.min(n_used - 1);
        let mut reapply = false; // ambient colors must follow a new order or color count
        let mut moved: Option<(usize, usize)> = None;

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
                        if let Some((top, tex, time)) = &self.ambient_last {
                            let c = &top[0].0;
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
                        let mut n = n_colors;
                        if ui::labeled(ui, "Most used colors", n.to_string(), Slider::new(&mut n, 1..=MAX_COLORS)) {
                            self.ambient_n.store(n, Relaxed);
                            reapply = true;
                        }
                        let nb = bulbs.len();
                        if let Some((top, ..)) = &self.ambient_last {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                let w = (ui.available_width() - 4.0 * 8.0) / MAX_COLORS as f32;
                                for (k, (c, pct)) in top.iter().take(n_colors).enumerate() {
                                    let ignored = k >= nb;
                                    ui.vertical(|ui| {
                                        ui.set_width(w);
                                        let (rect, _) = ui.allocate_exact_size(vec2(w, 36.0), egui::Sense::hover());
                                        let alpha = if ignored { 0.35 } else { 1.0 };
                                        ui.painter().rect_filled(rect, 10, ui::rgb(*c).gamma_multiply(alpha));
                                        ui.label(RichText::new(format!("Color {}", k + 1)).size(12.0).strong());
                                        let note = if ignored { "ignored".into() } else { format!("{pct} %") };
                                        ui.label(ui::muted(note).size(12.0));
                                    });
                                }
                            });
                        }
                        if nb > 0 {
                            let rule = if n_used == 1 {
                                "Color 1 is applied to all bulbs.".to_string()
                            } else if n_used > nb {
                                format!("Color 1 on the primary bulb, then in order. Colors after {nb} are ignored.")
                            } else if n_used < nb {
                                format!("Color 1 on the primary bulb, then in order. Color {n_used} repeats on the remaining bulbs.")
                            } else {
                                "Color 1 on the primary bulb, then one color per bulb in order.".to_string()
                            };
                            ui.label(ui::muted(rule).size(12.0));
                            ui.separator();
                            ui.label(RichText::new("Bulb mapping").strong());
                            for (i, b) in bulbs.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui::badge(ui, i);
                                    ui.label(format!("WiZ {}", b.ip));
                                    ui.with_layout(rtl(), |ui| {
                                        ui.label(ui::muted(format!("Color {}", color_of(i) + 1)));
                                        if let Some((top, ..)) = &self.ambient_last {
                                            let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
                                            ui.painter().circle_filled(rect.center(), 8.0, ui::rgb(top[color_of(i)].0));
                                        }
                                    });
                                });
                            }
                            ui.separator();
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
                            ui.label(RichText::new("Ambient history").size(16.0).strong());
                            ui.with_layout(rtl(), |ui| {
                                if ui.add(egui::Button::new(ui::muted("Clear")).frame(false)).clicked() {
                                    self.history.clear();
                                }
                            });
                        });
                        let gap = 8.0;
                        let w = (ui.available_width() - (MAX_COLORS - 1) as f32 * gap) / MAX_COLORS as f32;
                        ui.spacing_mut().item_spacing = vec2(gap, gap);
                        let mut picked = None;
                        for (k, colors) in self.history.iter().enumerate() {
                            let row = ui.horizontal(|ui| {
                                for &c in colors {
                                    let (rect, _) = ui.allocate_exact_size(vec2(w, 28.0), egui::Sense::hover());
                                    ui.painter().rect_filled(rect, 8, ui::rgb(c));
                                }
                            });
                            let tip = colors.iter().map(|&c| ui::hex(c)).collect::<Vec<_>>().join("  ");
                            let resp = ui.interact(row.response.rect, egui::Id::unique(("ambient_history", k)), egui::Sense::click());
                            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked() {
                                picked = Some(k);
                            }
                        }
                        if let Some(colors) = picked.map(|k| self.history[k].clone()) {
                            // Otherwise the next capture would overwrite the picked ambient.
                            self.ambient_on.store(false, Relaxed);
                            self.all_rgb = colors[0];
                            for bulb in bulbs.iter_mut().filter(|b| b.ambient) {
                                bulb.on = true;
                            }
                            apply_ambient(&mut bulbs, &colors, &self.cmd);
                        }
                        ui.label(ui::muted("Click an ambient to apply it to the bulbs that follow ambient mode.").size(12.0));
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
                        let text = format!("{n} on of {} · drag to reorder, #1 = primary", bulbs.len());
                        ui.with_layout(rtl(), |ui| ui.label(ui::muted(text)));
                    });
                    if bulbs.is_empty() {
                        ui.label(ui::muted("No bulbs. Run a search."));
                    }
                    let cols = ((ui.available_width() + 14.0) / 264.0).floor().max(1.0) as usize;
                    let dragging = egui::DragAndDrop::has_payload_of_type::<usize>(ctx);
                    ui.columns(cols, |cs| {
                        for (i, b) in bulbs.iter_mut().enumerate() {
                            let ui = &mut cs[i % cols];
                            let card = ui.push_id(b.ip.clone(), |ui| {
                                ui::card(ui, 16, |ui| {
                                    ui.horizontal(|ui| {
                                        ui::drag_handle(ui).dnd_set_drag_payload(i);
                                        ui::badge(ui, i);
                                        ui.with_layout(rtl(), |ui| {
                                            if i == 0 {
                                                ui.label(RichText::new("★ Primary").color(ui::ACCENT).strong());
                                            } else if ui.button("☆ Set primary").clicked() {
                                                moved = Some((i, 0));
                                            }
                                        });
                                    });
                                    let mut changed = false;
                                    ui.horizontal(|ui| {
                                        ui::orb(ui, 40.0, b.rgb, b.on, b.bri);
                                        ui.vertical(|ui| {
                                            let mode = ui::mode_name(b.wiz.mode);
                                            let status = match (b.on, ambient_on && b.ambient) {
                                                (false, _) => "Off".into(),
                                                (true, true) => format!("Ambient · color {}", color_of(i) + 1),
                                                (true, false) => format!("{mode} · {}", ui::hex(b.rgb)),
                                            };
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
                            })
                            .response;
                            if dragging && card.container_contains_pointer() {
                                let ring = Stroke::new(2.0, ui::ACCENT);
                                ui.painter().rect_stroke(card.rect, 16, ring, egui::StrokeKind::Inside);
                                if ui.input(|i| i.pointer.any_released())
                                    && let Some(from) = egui::DragAndDrop::take_payload::<usize>(ctx)
                                {
                                    moved = Some((*from, i));
                                }
                            }
                            ui.add_space(6.0);
                        }
                    });
                });
            });

        // Payload index may be stale if a search replaced the list mid-drag.
        if let Some((from, to)) = moved
            && from != to
            && from.max(to) < bulbs.len()
        {
            let b = bulbs.remove(from);
            bulbs.insert(to, b);
            sync_order(&mut self.order, &bulbs);
            reapply = true;
        }
        if reapply
            && ambient_on
            && let Some((top, ..)) = &self.ambient_last
        {
            let colors: Vec<_> = top.iter().take(self.ambient_n.load(Relaxed)).map(|c| c.0).collect();
            apply_ambient(&mut bulbs, &colors, &self.cmd);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "ambient_secs", &self.ambient_secs.load(Relaxed));
        eframe::set_value(storage, "ambient_history", &self.history);
        eframe::set_value(storage, "order", &self.order);
        eframe::set_value(storage, "ambient_colors", &self.ambient_n.load(Relaxed));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn bulbs(n: usize) -> Vec<Bulb> {
        let b = |i| Bulb { ip: format!("10.0.0.{i}"), on: true, rgb: [0; 3], bri: 100, wiz: Default::default(), ambient: true };
        (0..n).map(b).collect()
    }

    #[test]
    fn ambient_spread() {
        let (cmd, _rx) = channel();
        let (r, g, b) = ([255, 0, 0], [0, 255, 0], [0, 0, 255]);
        let rgbs = |bs: &[Bulb]| bs.iter().map(|b| b.rgb).collect::<Vec<_>>();
        // More bulbs than colors: the last color repeats.
        let mut bs = bulbs(3);
        apply_ambient(&mut bs, &[r, g], &cmd);
        assert_eq!(rgbs(&bs), [r, g, g]);
        // More colors than bulbs: extra colors ignored.
        let mut bs = bulbs(2);
        apply_ambient(&mut bs, &[r, g, b], &cmd);
        assert_eq!(rgbs(&bs), [r, g]);
        // Fixed rank: an excluded bulb keeps its slot.
        let mut bs = bulbs(3);
        bs[0].ambient = false;
        apply_ambient(&mut bs, &[r, g, b], &cmd);
        assert_eq!(rgbs(&bs), [[0; 3], g, b]);
    }

    #[test]
    fn ambient_equality() {
        let (r, g) = ([255, 0, 0], [0, 255, 0]);
        assert!(same_ambient(&[r, g], &[[254, 1, 0], g]));
        assert!(!same_ambient(&[r, g], &[r]));
        assert!(!same_ambient(&[r, g], &[g, r]));
    }

    #[test]
    fn order_keeps_offline() {
        let mut order = vec!["10.0.0.9".to_string(), "10.0.0.1".to_string()];
        sync_order(&mut order, &bulbs(2));
        assert_eq!(order, ["10.0.0.0", "10.0.0.1", "10.0.0.9"]);
    }
}
