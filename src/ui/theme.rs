//! Дизайн-система LumaCam.
//!
//! Собрана по гайду ui-ux-pro-max: тип продукта «редактор фото/видео» → «Minimalism & Swiss
//! + Dark Mode», шрифт Inter, один акцентный цвет. Поверх этого — свой язык: картинка стоит
//! на «сцене» с мягкой подсветкой её же цветами, всё, что лежит поверх картинки, — тёмное
//! стекло; панели — тональные поверхности без рамок, крупные скругления.
//! Серые нейтральные без оттенка: рядом с цветным фоном глаз неверно оценивает баланс белого.
//! Все цвета — только отсюда (семантические токены).

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke, TextStyle};
use std::sync::Arc;

// ---- поверхности (от дальней к ближней)
pub const STAGE: Color32 = Color32::from_rgb(0x07, 0x08, 0x0A);
/// фон окна в прежней раскладке (пока экраны не переведены на сцену)
pub const BG: Color32 = STAGE;
pub const RAIL: Color32 = Color32::from_rgb(0x0B, 0x0C, 0x0F);
pub const PANEL: Color32 = Color32::from_rgb(0x10, 0x12, 0x15);
pub const CARD: Color32 = Color32::from_rgb(0x18, 0x1B, 0x20);
pub const FIELD: Color32 = Color32::from_rgb(0x23, 0x27, 0x2E);
pub const FIELD_HOVER: Color32 = Color32::from_rgb(0x2C, 0x31, 0x3A);
pub const FIELD_ACTIVE: Color32 = Color32::from_rgb(0x38, 0x3E, 0x49);
pub const BORDER: Color32 = Color32::from_rgb(0x25, 0x29, 0x30);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x3D, 0x43, 0x4E);

// ---- текст (контраст к CARD: 15 / 7.6 / 5.0)
pub const TEXT: Color32 = Color32::from_rgb(0xF1, 0xF3, 0xF5);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0xAA, 0xB0, 0xBA);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(0x8B, 0x92, 0x9D);

// ---- смысловые цвета
pub const ACCENT: Color32 = Color32::from_rgb(0xFF, 0xB2, 0x24);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0xFF, 0xC6, 0x56);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(0x3F, 0x2E, 0x0C);
pub const ON_ACCENT: Color32 = Color32::from_rgb(0x1A, 0x12, 0x03);
pub const OK: Color32 = Color32::from_rgb(0x3D, 0xD6, 0x8C);
pub const DANGER: Color32 = Color32::from_rgb(0xFF, 0x5C, 0x5C);
pub const DANGER_DIM: Color32 = Color32::from_rgb(0x4A, 0x1A, 0x1C);
pub const INFO: Color32 = Color32::from_rgb(0x6C, 0xB2, 0xFF);

/// Тёмное стекло — для всего, что лежит поверх картинки и сцены.
pub fn glass() -> Color32 {
    Color32::from_rgba_unmultiplied(14, 16, 20, 214)
}
pub fn glass_border() -> Color32 {
    Color32::from_rgba_unmultiplied(255, 255, 255, 26)
}

// ---- размеры: сетка 4/8, высота элементов управления 34
pub const R_SM: u8 = 8;
pub const R_MD: u8 = 10;
pub const R_LG: u8 = 16;
pub const CONTROL_H: f32 = 34.0;
pub const GAP: f32 = 8.0;
pub const PAD: i8 = 16;
pub const RAIL_W: f32 = 78.0;
pub const INSPECTOR_W: f32 = 396.0;

pub fn regular() -> FontFamily {
    FontFamily::Proportional
}
pub fn medium() -> FontFamily {
    FontFamily::Name("medium".into())
}
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, regular())
}
pub fn font_medium(size: f32) -> FontId {
    FontId::new(size, medium())
}
pub fn font_semibold(size: f32) -> FontId {
    FontId::new(size, semibold())
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let add = |fonts: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        fonts.font_data.insert(name.to_string(), Arc::new(FontData::from_static(bytes)));
    };
    add(&mut fonts, "inter", include_bytes!("../../assets/Inter-Regular.ttf"));
    add(&mut fonts, "inter-medium", include_bytes!("../../assets/Inter-Medium.ttf"));
    add(&mut fonts, "inter-semibold", include_bytes!("../../assets/Inter-SemiBold.ttf"));
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    let fallback: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let chain = |first: &str| {
        let mut v = vec![first.to_string(), "phosphor".to_string()];
        v.extend(fallback.iter().filter(|f| f.as_str() != "phosphor").cloned());
        v
    };
    fonts.families.insert(FontFamily::Proportional, chain("inter"));
    fonts.families.insert(medium(), chain("inter-medium"));
    fonts.families.insert(semibold(), chain("inter-semibold"));
    ctx.set_fonts(fonts);

    ctx.style_mut(|s| {
        s.text_styles = [
            (TextStyle::Heading, font_semibold(20.0)),
            (TextStyle::Body, font(14.0)),
            (TextStyle::Button, font_medium(14.0)),
            (TextStyle::Small, font(12.0)),
            (TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(GAP, GAP);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
        s.spacing.interact_size = egui::vec2(40.0, CONTROL_H);
        s.spacing.menu_margin = Margin::same(6);
        s.spacing.window_margin = Margin::same(18);
        s.spacing.scroll.bar_width = 8.0;
        s.spacing.scroll.floating = true;
        s.spacing.combo_height = 320.0;
        s.spacing.icon_width = 18.0;
        s.animation_time = 0.16;
        s.interaction.tooltip_delay = 0.35;
        s.interaction.selectable_labels = false;

        let v = &mut s.visuals;
        v.dark_mode = true;
        v.override_text_color = Some(TEXT);
        v.panel_fill = PANEL;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
        v.window_corner_radius = CornerRadius::same(R_LG);
        v.menu_corner_radius = CornerRadius::same(R_MD + 2);
        v.extreme_bg_color = Color32::from_rgb(0x0C, 0x0E, 0x11);
        v.faint_bg_color = CARD;
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = ACCENT_DIM;
        v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
        v.popup_shadow = egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(130) };
        v.window_shadow = egui::Shadow { offset: [0, 14], blur: 40, spread: 0, color: Color32::from_black_alpha(150) };
        let r = CornerRadius::same(R_MD);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = CARD;
        w.noninteractive.weak_bg_fill = CARD;
        w.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
        w.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_DIM);
        w.noninteractive.corner_radius = r;
        w.inactive.bg_fill = FIELD;
        w.inactive.weak_bg_fill = FIELD;
        w.inactive.bg_stroke = Stroke::NONE;
        w.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
        w.inactive.corner_radius = r;
        w.hovered.bg_fill = FIELD_HOVER;
        w.hovered.weak_bg_fill = FIELD_HOVER;
        w.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
        w.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);
        w.hovered.corner_radius = r;
        w.hovered.expansion = 0.0;
        w.active.bg_fill = FIELD_ACTIVE;
        w.active.weak_bg_fill = FIELD_ACTIVE;
        w.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
        w.active.fg_stroke = Stroke::new(1.0_f32, TEXT);
        w.active.corner_radius = r;
        w.active.expansion = 0.0;
        w.open.bg_fill = FIELD_ACTIVE;
        w.open.weak_bg_fill = FIELD_ACTIVE;
        w.open.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
        w.open.fg_stroke = Stroke::new(1.0_f32, TEXT);
        w.open.corner_radius = r;
    });
}

/// Значок окна: янтарное кольцо «объектива» на тёмной плашке.
pub fn app_icon() -> egui::IconData {
    let n = 64usize;
    let mut rgba = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = (x as f32 + 0.5 - 32.0, y as f32 + 0.5 - 32.0);
            let d = (fx * fx + fy * fy).sqrt();
            let (ax, ay) = (fx.abs() - 18.0, fy.abs() - 18.0);
            let rr = (ax.max(0.0).powi(2) + ay.max(0.0).powi(2)).sqrt() + ax.max(ay).min(0.0) - 13.0;
            let plate = (0.5 - rr).clamp(0.0, 1.0);
            let ring = (0.5 - ((d - 12.0).abs() - 4.5)).clamp(0.0, 1.0);
            let dot = (4.7 - d).clamp(0.0, 1.0);
            let k = ring.max(dot);
            let o = (y * n + x) * 4;
            rgba[o] = (22.0 + (255.0 - 22.0) * k) as u8;
            rgba[o + 1] = (24.0 + (178.0 - 24.0) * k) as u8;
            rgba[o + 2] = (28.0 + (36.0 - 28.0) * k) as u8;
            rgba[o + 3] = (plate * 255.0) as u8;
        }
    }
    egui::IconData { rgba, width: n as u32, height: n as u32 }
}
