use std::sync::Arc;

use egui::{
    Color32, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Vec2, Visuals,
};

pub const BG: Color32 = Color32::from_rgb(10, 12, 15);
pub const BG_SOFT: Color32 = Color32::from_rgb(14, 17, 21);
pub const PANEL: Color32 = Color32::from_rgb(17, 20, 25);
pub const PANEL_RAISED: Color32 = Color32::from_rgb(23, 27, 33);
pub const CARD: Color32 = Color32::from_rgb(20, 24, 29);
pub const CARD_HOVER: Color32 = Color32::from_rgb(27, 32, 39);
pub const INPUT: Color32 = Color32::from_rgb(12, 15, 19);
pub const LINE: Color32 = Color32::from_rgb(38, 44, 53);
pub const LINE_SOFT: Color32 = Color32::from_rgb(29, 34, 41);
pub const TEXT: Color32 = Color32::from_rgb(236, 238, 241);
pub const TEXT_DIM: Color32 = Color32::from_rgb(148, 156, 169);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(99, 108, 121);
pub const ACCENT: Color32 = Color32::from_rgb(235, 190, 102);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(65, 54, 34);
pub const DANGER: Color32 = Color32::from_rgb(232, 112, 104);
pub const CHECKER_A: Color32 = Color32::from_rgb(21, 24, 29);
pub const CHECKER_B: Color32 = Color32::from_rgb(27, 31, 37);

pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);

    let mut style = (*ctx.style()).clone();
    let mut visuals = Visuals::dark();

    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = INPUT;
    visuals.faint_bg_color = CARD;
    visuals.override_text_color = Some(TEXT);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(235, 190, 102, 72);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.window_corner_radius = egui::CornerRadius::same(14);
    visuals.menu_corner_radius = egui::CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0_f32, LINE);

    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = egui::CornerRadius::same(9);
    }

    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.weak_bg_fill = PANEL;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE_SOFT);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_DIM);

    visuals.widgets.inactive.weak_bg_fill = PANEL_RAISED;
    visuals.widgets.inactive.bg_fill = PANEL_RAISED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);

    visuals.widgets.hovered.weak_bg_fill = CARD_HOVER;
    visuals.widgets.hovered.bg_fill = CARD_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(64, 72, 84));
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);

    visuals.widgets.active.weak_bg_fill = ACCENT_SOFT;
    visuals.widgets.active.bg_fill = ACCENT_SOFT;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, ACCENT);

    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(10.0, 10.0);
    style.spacing.button_padding = Vec2::new(14.0, 8.0);
    style.spacing.scroll = egui::style::ScrollStyle::thin();
    style.spacing.scroll.bar_width = 9.0;
    style.spacing.scroll.floating_width = 4.0;
    style.spacing.scroll.floating_allocated_width = 0.0;
    style.spacing.scroll.foreground_color = true;
    style.spacing.scroll.dormant_handle_opacity = 0.55;
    style.spacing.scroll.active_handle_opacity = 0.85;
    style.spacing.scroll.interact_handle_opacity = 1.0;
    style.spacing.interact_size.y = 34.0;
    style.animation_time = 0.12;

    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(28.0, FontFamily::Name("heading".into())),
    );
    style
        .text_styles
        .insert(TextStyle::Body, FontId::new(14.5, FontFamily::Proportional));
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(14.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(12.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(13.0, FontFamily::Monospace),
    );

    ctx.set_style(style);
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let regular = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows"))
        .join("Fonts")
        .join("segoeui.ttf");
    let semibold = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows"))
        .join("Fonts")
        .join("seguisb.ttf");

    if let Ok(bytes) = std::fs::read(&regular) {
        fonts
            .font_data
            .insert("segoe".to_owned(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe".to_owned());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .push("segoe".to_owned());
    }

    if let Ok(bytes) = std::fs::read(&semibold) {
        fonts.font_data.insert(
            "segoe-semibold".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        fonts.families.insert(
            FontFamily::Name("heading".into()),
            vec!["segoe-semibold".to_owned(), "segoe".to_owned()],
        );
    } else {
        fonts
            .families
            .insert(FontFamily::Name("heading".into()), vec!["segoe".to_owned()]);
    }

    ctx.set_fonts(fonts);
}
