//! Presentation: dark theme and small widgets for the main window.
use crate::wiz;
use eframe::egui::{self, Color32, CornerRadius, Frame, RichText, Stroke, vec2};

pub const BG: Color32 = Color32::from_rgb(0x0E, 0x10, 0x14);
pub const CARD: Color32 = Color32::from_rgb(0x16, 0x19, 0x1F);
pub const CONTROL: Color32 = Color32::from_rgb(0x1D, 0x21, 0x29);
pub const BORDER: Color32 = Color32::from_rgb(0x25, 0x2A, 0x33);
pub const STROKE: Color32 = Color32::from_rgb(0x2A, 0x2F, 0x38);
pub const TEXT: Color32 = Color32::from_rgb(0xE8, 0xEA, 0xED);
pub const MUTED: Color32 = Color32::from_rgb(0xA1, 0xA7, 0xB3);
pub const ACCENT: Color32 = Color32::from_rgb(0xF5, 0xA5, 0x24);
pub const ON_ACCENT: Color32 = Color32::from_rgb(0x1A, 0x12, 0x06);
pub const GREEN: Color32 = Color32::from_rgb(0x3F, 0xB9, 0x50);
pub const GREY: Color32 = Color32::from_rgb(0x6B, 0x72, 0x80);
const OFF: Color32 = Color32::from_rgb(0x2A, 0x2E, 0x36);
const TRACK_OFF: Color32 = Color32::from_rgb(0x3A, 0x40, 0x4B);

pub fn theme(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    (v.panel_fill, v.window_fill, v.extreme_bg_color, v.text_edit_bg_color) = (BG, CARD, BG, Some(CARD));
    (v.window_stroke, v.slider_trailing_fill) = (Stroke::new(1.0, STROKE), true);
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = Stroke::new(1.0, ON_ACCENT);
    let w = &mut v.widgets;
    for (s, fill) in [(&mut w.inactive, CONTROL), (&mut w.hovered, BORDER), (&mut w.active, STROKE), (&mut w.open, STROKE)] {
        (s.bg_fill, s.weak_bg_fill) = (fill, fill);
        s.bg_stroke = Stroke::new(1.0, STROKE);
        s.fg_stroke.color = Color32::WHITE;
        s.corner_radius = CornerRadius::same(10);
    }
    w.inactive.fg_stroke.color = TEXT;
    w.noninteractive.fg_stroke.color = TEXT;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(10.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
    });
}

pub fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

pub fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).color(MUTED)
}

/// "Card" background block that takes the full available width.
pub fn card<R>(ui: &mut egui::Ui, radius: u8, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(radius)
        .inner_margin(if radius > 16 { 20 } else { 18 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Glowing orb: bulb color, halo proportional to brightness.
pub fn orb(ui: &mut egui::Ui, size: f32, c: [u8; 3], on: bool, bri: u8) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    if !on {
        ui.painter().circle_filled(rect.center(), size / 2.0, OFF);
        return;
    }
    let alpha = 0.45 + bri as f32 / 180.0;
    let glow = egui::epaint::Shadow {
        offset: [0, 0],
        blur: (size * 0.6 * (0.3 + bri as f32 / 140.0)).min(255.0) as u8,
        spread: 0,
        color: rgb(c).gamma_multiply(0.6 * alpha),
    };
    ui.painter().add(glow.as_shape(rect, size / 2.0));
    ui.painter().circle_filled(rect.center(), size / 2.0, rgb(c).gamma_multiply(alpha));
}

/// Small colored dot for the status bar.
pub fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 8.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// Bulb number; the primary (index 0) stands out.
pub fn badge(ui: &mut egui::Ui, index: usize) {
    let (fill, text) = if index == 0 { (ACCENT, ON_ACCENT) } else { (STROKE, TEXT) };
    Frame::new()
        .fill(fill)
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| ui.label(RichText::new((index + 1).to_string()).strong().color(text)));
}

/// Six-dot grip to drag a card.
pub fn drag_handle(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(14.0, 20.0), egui::Sense::drag());
    let color = if resp.hovered() || resp.dragged() { TEXT } else { MUTED };
    for x in [-3.0, 3.0] {
        for y in [-6.0, 0.0, 6.0] {
            ui.painter().circle_filled(rect.center() + vec2(x, y), 1.5, color);
        }
    }
    resp.on_hover_text("Drag to reorder")
}

/// Framed keyboard key.
pub fn kbd(ui: &mut egui::Ui, text: &str) {
    Frame::new()
        .fill(CONTROL)
        .stroke(Stroke::new(1.0, Color32::from_rgb(0x34, 0x3A, 0x45)))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| ui.label(RichText::new(text).size(12.0)));
}

/// Label on the left, value on the right, full-width slider below; returns true if changed.
pub fn labeled(ui: &mut egui::Ui, label: &str, value: String, slider: egui::Slider) -> bool {
    ui.horizontal(|ui| {
        ui.label(muted(label));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(value));
    });
    ui.spacing_mut().slider_width = ui.available_width();
    ui.add(slider.show_value(false)).changed()
}

/// On/off switch, adapted from egui's toggle_switch demo.
pub fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(48.0, 28.0), egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *on, "on/off"));
    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
        let radius = 0.5 * rect.height();
        ui.painter().rect_filled(rect, radius, if *on { ACCENT } else { TRACK_OFF });
        let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        ui.painter().circle_filled(egui::pos2(x, rect.center().y), radius - 3.0, Color32::WHITE);
    }
    response
}

pub fn mode_name(m: wiz::Mode) -> &'static str {
    wiz::MODES.iter().find(|(k, _)| *k == m).map_or("", |(_, n)| *n)
}

/// Segmented mode picker, as in the mockup.
fn mode_picker(ui: &mut egui::Ui, mode: &mut wiz::Mode) -> bool {
    let mut changed = false;
    Frame::new()
        .fill(BG)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(10)
        .inner_margin(3)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.horizontal(|ui| {
                for (m, name) in wiz::MODES {
                    let sel = *mode == m;
                    let text = RichText::new(name).color(if sel { Color32::WHITE } else { MUTED });
                    let btn = egui::Button::new(text)
                        .fill(if sel { STROKE } else { Color32::TRANSPARENT })
                        .stroke(Stroke::NONE)
                        .corner_radius(8);
                    if ui.add(btn).clicked() && !sel {
                        (*mode, changed) = (m, true);
                    }
                }
            });
        });
    changed
}

/// WiZ mode + mode settings; returns true if anything changed.
pub fn wiz_controls(ui: &mut egui::Ui, c: &mut [u8; 3], x: &mut wiz::Extra) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        changed |= mode_picker(ui, &mut x.mode);
        if x.mode == wiz::Mode::Color {
            changed |= ui.color_edit_button_srgb(c).changed();
        }
    });
    match x.mode {
        wiz::Mode::Color => {
            ui.columns(2, |cols| {
                changed |= labeled(&mut cols[0], "Warm white", x.w.to_string(), egui::Slider::new(&mut x.w, 0..=255));
                changed |= labeled(&mut cols[1], "Cool white", x.c.to_string(), egui::Slider::new(&mut x.c, 0..=255));
            });
        }
        wiz::Mode::White => {
            let value = format!("{} K", x.temp);
            changed |= labeled(ui, "Temperature", value, egui::Slider::new(&mut x.temp, wiz::TEMP).step_by(100.0));
        }
        wiz::Mode::Scene => {
            let name = wiz::SCENES.iter().find(|(id, _)| *id == x.scene).map_or("?", |(_, n)| *n);
            egui::ComboBox::from_id_salt("scene").selected_text(name).show_ui(ui, |ui| {
                for (id, n) in wiz::SCENES {
                    changed |= ui.selectable_value(&mut x.scene, id, n).changed();
                }
            });
            changed |= labeled(ui, "Speed", x.speed.to_string(), egui::Slider::new(&mut x.speed, wiz::SPEED));
        }
    }
    changed
}
