//! Shared colors, typography and controls for the desktop studio.

use egui::{Color32, CornerRadius, Margin, Shadow, Stroke, Theme, Vec2};

/// Window background.
pub const BG: Color32 = Color32::from_rgb(0x0c, 0x0d, 0x10);
/// Section cards.
pub const CARD: Color32 = Color32::from_rgb(0x15, 0x17, 0x1b);
/// Controls at rest.
pub const CONTROL: Color32 = Color32::from_rgb(0x20, 0x23, 0x29);
/// Controls under the pointer.
pub const CONTROL_HOVER: Color32 = Color32::from_rgb(0x2b, 0x2f, 0x34);
/// Hairlines between things.
pub const LINE: Color32 = Color32::from_rgb(0x27, 0x2a, 0x2f);
pub const TEXT: Color32 = Color32::from_rgb(0xf0, 0xf2, 0xf5);
pub const DIM: Color32 = Color32::from_rgb(0xa5, 0xab, 0xb5);
/// Selection, focus, and interactive controls.
pub const ACCENT: Color32 = Color32::from_rgb(0x70, 0xae, 0xff);
/// Tally light: something is recording Mico Mic.
pub const LIVE: Color32 = Color32::from_rgb(0xff, 0x4f, 0x3f);
pub const OK: Color32 = Color32::from_rgb(0x5f, 0xcf, 0x7a);
pub const WARN: Color32 = Color32::from_rgb(0xf2, 0xc1, 0x3a);
/// Unlit LED segment.
pub const LED_OFF: Color32 = Color32::from_rgb(0x1f, 0x22, 0x25);

/// Installs the dark style for every theme the platform may ask for.
pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_visuals_of(Theme::Dark, visuals());
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(6.0, 5.0);
        s.spacing.button_padding = Vec2::new(8.0, 4.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.slider_rail_height = 4.0;
        s.spacing.window_margin = Margin::same(16);
        s.spacing.menu_margin = Margin::same(6);
        s.spacing.combo_width = 150.0;
        s.visuals = visuals();
    });
}

fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    let r = CornerRadius::same(6);
    v.override_text_color = Some(TEXT);
    v.weak_text_color = Some(DIM);
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.window_stroke = Stroke::new(1.0, LINE);
    v.window_corner_radius = CornerRadius::same(10);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(140),
    };
    v.popup_shadow = v.window_shadow;
    v.menu_corner_radius = r;
    v.extreme_bg_color = Color32::from_rgb(0x0a, 0x0b, 0x0c);
    v.faint_bg_color = CARD;
    v.selection.bg_fill = Color32::from_rgb(0x25, 0x49, 0x76);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = WARN;
    v.error_fg_color = LIVE;
    v.slider_trailing_fill = true;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = CARD;
    w.noninteractive.weak_bg_fill = CARD;
    w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = r;

    w.inactive.bg_fill = CONTROL;
    w.inactive.weak_bg_fill = CONTROL;
    w.inactive.bg_stroke = Stroke::new(1.0, LINE);
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = r;

    w.hovered.bg_fill = CONTROL_HOVER;
    w.hovered.weak_bg_fill = CONTROL_HOVER;
    w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x3a, 0x3e, 0x44));
    w.hovered.fg_stroke = Stroke::new(1.5, TEXT);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = CONTROL_HOVER;
    w.active.weak_bg_fill = CONTROL_HOVER;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.fg_stroke = Stroke::new(1.5, TEXT);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;

    w.open = w.hovered;
    v
}

/// A section: a card with a small spaced-out caption.
pub fn card<R>(
    ui: &mut egui::Ui,
    title: &str,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(10)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(caption(title));
                ui.add_space(2.0);
            }
            add(ui)
        })
}

/// Compact label used for field names.
pub fn caption(s: &str) -> egui::RichText {
    egui::RichText::new(s).size(12.0).color(DIM)
}
