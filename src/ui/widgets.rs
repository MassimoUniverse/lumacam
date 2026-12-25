//! Свои элементы управления. Правила из гайда: цель нажатия не меньше 32 px, видимый фокус
//! с клавиатуры, состояние не только цветом, отклик на наведение без сдвига соседей.

use egui::{
    pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, Frame, Key, Layout, Margin, Rect, Response, RichText,
    Sense, Stroke, StrokeKind, Ui, WidgetInfo, WidgetType,
};

use super::theme::*;

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()), f(a.a(), b.a()))
}

fn focus_ring(ui: &Ui, rect: Rect, radius: f32, resp: &Response) {
    if resp.has_focus() {
        ui.painter().rect_stroke(rect.expand(2.0), radius + 2.0, Stroke::new(2.0_f32, ACCENT), StrokeKind::Outside);
    }
}

// ───────────────────────────────────────────────────────────── карточка
pub fn card(ui: &mut Ui, icon: &str, title: &str, add: impl FnOnce(&mut Ui)) {
    card_with(ui, icon, title, |_| {}, add);
}

/// Тональная карточка без рамки; справа в заголовке — свой элемент (например «Сбросить»).
pub fn card_with(ui: &mut Ui, icon: &str, title: &str, header_right: impl FnOnce(&mut Ui), add: impl FnOnce(&mut Ui)) {
    Frame::new().fill(CARD).corner_radius(CornerRadius::same(R_LG)).inner_margin(Margin::same(PAD)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 12.0;
        ui.horizontal(|ui| {
            ui.set_height(28.0);
            ui.spacing_mut().item_spacing.x = 10.0;
            if !icon.is_empty() {
                let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                ui.painter().rect_filled(r, 9.0, FIELD);
                ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, font(16.0), ACCENT);
            }
            ui.label(RichText::new(title).font(font_semibold(15.0)).color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), header_right);
        });
        add(ui);
    });
}

pub fn hint(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(TEXT_FAINT)).wrap());
}

pub fn caption(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(13.0).color(TEXT_DIM));
}

pub fn separator(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, BORDER);
}

// ───────────────────────────────────────────────────────────── переключатель
pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(40.0, 24.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let (enabled, state) = (ui.is_enabled(), *on);
    resp.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, state, label));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(resp.id, *on);
        let mut bg = mix(BORDER_STRONG, ACCENT, t);
        if resp.hovered() {
            bg = mix(bg, Color32::WHITE, 0.10);
        }
        if !enabled {
            bg = mix(bg, CARD, 0.6);
        }
        ui.painter().rect_filled(rect, rect.height() / 2.0, bg);
        focus_ring(ui, rect, rect.height() / 2.0, &resp);
        let x = rect.left() + 12.0 + (rect.width() - 24.0) * t;
        let knob = if enabled { mix(TEXT, ON_ACCENT, t) } else { TEXT_FAINT };
        ui.painter().circle_filled(pos2(x, rect.center().y), 9.0, knob);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Строка «название + пояснение … переключатель». Нажимать можно и на название.
pub fn toggle_row(ui: &mut Ui, label: &str, help: &str, on: &mut bool) -> bool {
    let mut changed = false;
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        ui.add_space(1.0);
        changed |= toggle(ui, on, label).changed();
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let r = ui.add(egui::Label::new(RichText::new(label).size(14.0).color(TEXT)).sense(Sense::click()).wrap());
            if r.clicked() {
                *on = !*on;
                changed = true;
            }
            if !help.is_empty() {
                hint(ui, help);
            }
        });
    });
    changed
}

/// Большая плитка-переключатель: значок, название и состояние словами.
pub fn tile(ui: &mut Ui, width: f32, icon: &str, title: &str, on: &mut bool, tip: &str) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(width, 86.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let (enabled, state) = (ui.is_enabled(), *on);
    resp.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, state, title));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(resp.id, *on);
        let hover = ui.ctx().animate_bool_responsive(resp.id.with("h"), resp.hovered());
        let bg = mix(mix(FIELD, FIELD_HOVER, hover), ACCENT_DIM, t);
        let p = ui.painter();
        p.rect_filled(rect, 14.0, bg);
        p.rect_stroke(rect, 14.0, Stroke::new(1.0_f32, mix(Color32::TRANSPARENT, mix(ACCENT_DIM, ACCENT, 0.55), t)), StrokeKind::Inside);
        focus_ring(ui, rect, 14.0, &resp);
        let fg = mix(TEXT_DIM, ACCENT_HOVER, t);
        p.text(rect.left_top() + vec2(12.0, 12.0), Align2::LEFT_TOP, icon, font(22.0), fg);
        // точка состояния в углу
        p.circle_filled(rect.right_top() + vec2(-14.0, 14.0), 3.5, mix(BORDER_STRONG, ACCENT, t));
        p.text(rect.left_bottom() + vec2(12.0, -27.0), Align2::LEFT_BOTTOM, title, font_medium(13.0), TEXT);
        p.text(rect.left_bottom() + vec2(12.0, -11.0), Align2::LEFT_BOTTOM, if *on { "включено" } else { "выключено" }, font(11.5), mix(TEXT_FAINT, ACCENT_HOVER, t * 0.8));
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

// ───────────────────────────────────────────────────────────── ползунок
pub struct SliderSpec<'a> {
    pub label: &'a str,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    /// значение «по умолчанию»: от него рисуется заливка, к нему возвращает двойной щелчок
    pub default: f64,
    pub help: &'a str,
}

/// Ползунок с подписью и значением. Двойной щелчок или кнопка ↺ — сброс; стрелки — точная подстройка.
pub fn slider(ui: &mut Ui, spec: SliderSpec, value: &mut f64, fmt: impl Fn(f64) -> String) -> bool {
    let mut changed = false;
    let SliderSpec { label, min, max, step, default, help } = spec;
    let snap = |v: f64| ((v / step).round() * step).clamp(min, max);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        let modified = (*value - default).abs() > step * 0.5;
        ui.horizontal(|ui| {
            ui.set_height(20.0);
            ui.label(RichText::new(label).size(13.0).color(TEXT_DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new(fmt(*value)).font(font_medium(13.0)).color(if modified { TEXT } else { TEXT_FAINT }));
                if modified && ui.is_enabled() {
                    let r = ui
                        .add(egui::Label::new(RichText::new(egui_phosphor::regular::ARROW_COUNTER_CLOCKWISE).size(13.0).color(TEXT_FAINT)).sense(Sense::click()))
                        .on_hover_text("Сбросить")
                        .on_hover_cursor(CursorIcon::PointingHand);
                    if r.clicked() {
                        *value = default;
                        changed = true;
                    }
                }
            });
        });
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click_and_drag());
        let enabled = ui.is_enabled();
        let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 16.0, 6.0));
        if enabled {
            if resp.double_clicked() {
                *value = default;
                changed = true;
            } else if resp.is_pointer_button_down_on() || resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    let t = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64;
                    let v = snap(min + (max - min) * t);
                    if (v - *value).abs() > step * 0.01 {
                        *value = v;
                        changed = true;
                    }
                }
            }
            if resp.has_focus() {
                let big = ui.input(|i| i.modifiers.shift);
                let d = step * if big { 10.0 } else { 1.0 };
                let (l, r) = ui.input(|i| (i.key_pressed(Key::ArrowLeft), i.key_pressed(Key::ArrowRight)));
                if l || r {
                    *value = snap(*value + if r { d } else { -d });
                    changed = true;
                }
            }
            if resp.clicked() {
                resp.request_focus();
            }
        }
        let v = *value;
        resp.widget_info(|| WidgetInfo::slider(enabled, v, label));
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let pos = |v: f64| track.left() + track.width() * (((v - min) / (max - min)).clamp(0.0, 1.0) as f32);
            let active = resp.hovered() || resp.dragged() || resp.has_focus();
            p.rect_filled(track, 3.0, if active { FIELD_ACTIVE } else { FIELD });
            let (a, b) = (pos(default.clamp(min, max)), pos(*value));
            let fill = if enabled { ACCENT } else { TEXT_FAINT };
            if (a - b).abs() > 0.5 {
                p.rect_filled(Rect::from_x_y_ranges(a.min(b)..=a.max(b), track.y_range()), 3.0, fill);
            }
            if default > min && default < max {
                // риска на значении по умолчанию
                p.rect_filled(Rect::from_center_size(pos2(a, track.center().y), vec2(2.0, 10.0)), 1.0, BORDER_STRONG);
            }
            let grow = ui.ctx().animate_bool_responsive(resp.id.with("g"), active);
            let c = pos2(b, track.center().y);
            p.circle_filled(c, 8.0 + grow, Color32::from_black_alpha(90));
            p.circle_filled(c, 7.0 + grow, if enabled { TEXT } else { TEXT_FAINT });
            if resp.dragged() || resp.has_focus() {
                p.circle_stroke(c, 7.0 + grow, Stroke::new(2.0_f32, ACCENT));
            }
        }
        let resp = resp.on_hover_cursor(CursorIcon::ResizeHorizontal);
        if !help.is_empty() {
            resp.on_hover_text(help);
        }
    });
    changed
}

/// Целочисленный ползунок −100…100 / 0…100 для настроек картинки.
pub fn slider_i(ui: &mut Ui, label: &str, value: &mut i32, min: i32, max: i32, default: i32, help: &str) -> bool {
    let mut v = *value as f64;
    let signed = min < 0;
    let changed = slider(
        ui,
        SliderSpec { label, min: min as f64, max: max as f64, step: 1.0, default: default as f64, help },
        &mut v,
        |v| if signed && v > 0.0 { format!("+{v:.0}") } else { format!("{v:.0}") },
    );
    if changed {
        *value = v.round() as i32;
    }
    changed
}

// ───────────────────────────────────────────────────────────── сегменты
pub struct Seg<'a, T> {
    pub value: T,
    pub label: &'a str,
    /// если задано — вариант недоступен, а текст объясняет почему
    pub disabled: Option<&'a str>,
}

impl<'a, T> Seg<'a, T> {
    pub fn new(value: T, label: &'a str) -> Self {
        Self { value, label, disabled: None }
    }
}

/// Группа взаимоисключающих вариантов одной плашкой. `on_glass` — вариант для стекла поверх сцены.
pub fn segmented_styled<T: PartialEq + Clone>(ui: &mut Ui, current: &mut T, options: &[Seg<T>], stretch: bool, on_glass: bool) -> bool {
    let mut changed = false;
    let pad = 13.0;
    let widths: Vec<f32> = options
        .iter()
        .map(|o| ui.painter().layout_no_wrap(o.label.to_string(), font_medium(13.0), TEXT).size().x + pad * 2.0)
        .collect();
    let natural: f32 = widths.iter().sum::<f32>() + 6.0;
    let total = if stretch { ui.available_width().max(natural) } else { natural };
    let extra = (total - natural) / options.len() as f32;
    let (outer, _) = ui.allocate_exact_size(vec2(total, CONTROL_H), Sense::hover());
    let (bg, sel) = if on_glass { (Color32::from_white_alpha(14), Color32::from_white_alpha(38)) } else { (FIELD, FIELD_ACTIVE) };
    ui.painter().rect_filled(outer, R_MD as f32, bg);
    let mut x = outer.left() + 3.0;
    for (o, w) in options.iter().zip(&widths) {
        let w = w + extra;
        let rect = Rect::from_min_size(pos2(x, outer.top() + 3.0), vec2(w, CONTROL_H - 6.0));
        x += w;
        let id = ui.id().with(("seg", o.label, outer.left() as i32, outer.top() as i32));
        let enabled = o.disabled.is_none() && ui.is_enabled();
        let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
        let selected = *current == o.value;
        if resp.clicked() && !selected {
            *current = o.value.clone();
            changed = true;
        }
        resp.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, enabled, selected, o.label));
        let t = ui.ctx().animate_bool_responsive(id, selected);
        let mut fill = mix(Color32::TRANSPARENT, sel, t);
        if resp.hovered() && !selected && enabled {
            fill = Color32::from_white_alpha(12);
        }
        ui.painter().rect_filled(rect, (R_MD - 2) as f32, fill);
        focus_ring(ui, rect, (R_MD - 2) as f32, &resp);
        let color = if !enabled { mix(TEXT_FAINT, FIELD, 0.45) } else if selected { TEXT } else { TEXT_DIM };
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, o.label, font_medium(13.0), color);
        let resp = if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
        if let Some(why) = o.disabled {
            resp.on_hover_text(why);
        }
    }
    changed
}

pub fn segmented<T: PartialEq + Clone>(ui: &mut Ui, current: &mut T, options: &[Seg<T>], stretch: bool) -> bool {
    segmented_styled(ui, current, options, stretch, false)
}

// ───────────────────────────────────────────────────────────── кнопки
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
    Danger,
    /// «включено» — для кнопок-переключателей
    Active,
    /// на стекле поверх сцены
    Glass,
    /// запись идёт
    Recording,
}

pub struct Btn<'a> {
    pub text: &'a str,
    pub kind: Kind,
    pub height: f32,
    pub min_width: f32,
    pub tip: &'a str,
    pub round: bool,
}

impl<'a> Btn<'a> {
    pub fn new(text: &'a str, kind: Kind) -> Self {
        Self { text, kind, height: CONTROL_H, min_width: 0.0, tip: "", round: false }
    }
    pub fn tip(mut self, tip: &'a str) -> Self {
        self.tip = tip;
        self
    }
    pub fn height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }
    pub fn min_width(mut self, w: f32) -> Self {
        self.min_width = w;
        self
    }
    /// «таблетка» с полностью скруглёнными краями
    pub fn pill(mut self) -> Self {
        self.round = true;
        self
    }
    pub fn show(self, ui: &mut Ui) -> Response {
        let font = font_medium(14.0);
        let galley = ui.painter().layout_no_wrap(self.text.to_string(), font, TEXT);
        let size = vec2((galley.size().x + 28.0).max(self.min_width), self.height);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let enabled = ui.is_enabled();
        resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, self.text));
        if ui.is_rect_visible(rect) {
            let down = resp.is_pointer_button_down_on();
            let hot = ui.ctx().animate_bool_responsive(resp.id.with("h"), resp.hovered());
            let (mut bg, mut fg, mut stroke) = match self.kind {
                Kind::Primary => (mix(ACCENT, ACCENT_HOVER, hot), ON_ACCENT, Stroke::NONE),
                Kind::Secondary => (mix(FIELD, FIELD_HOVER, hot), TEXT, Stroke::NONE),
                Kind::Ghost => (mix(Color32::TRANSPARENT, FIELD, hot), mix(TEXT_DIM, TEXT, hot), Stroke::new(1.0_f32, BORDER_STRONG)),
                Kind::Danger => (mix(DANGER_DIM, mix(DANGER_DIM, DANGER, 0.3), hot), mix(DANGER, TEXT, 0.4), Stroke::new(1.0_f32, mix(DANGER_DIM, DANGER, 0.5))),
                Kind::Active => (mix(ACCENT_DIM, mix(ACCENT_DIM, ACCENT, 0.22), hot), ACCENT_HOVER, Stroke::new(1.0_f32, mix(ACCENT_DIM, ACCENT, 0.6))),
                Kind::Glass => (Color32::from_white_alpha((14.0 + 22.0 * hot) as u8), TEXT, Stroke::NONE),
                Kind::Recording => (mix(DANGER, Color32::WHITE, 0.08 * hot), Color32::WHITE, Stroke::NONE),
            };
            if down {
                bg = mix(bg, Color32::BLACK, 0.2);
            }
            if !enabled {
                bg = if self.kind == Kind::Glass { Color32::from_white_alpha(8) } else { mix(bg, CARD, 0.65) };
                fg = mix(fg, CARD, 0.55);
                stroke = Stroke::NONE;
            }
            let radius = if self.round { rect.height() / 2.0 } else { R_MD as f32 };
            ui.painter().rect_filled(rect, radius, bg);
            if stroke != Stroke::NONE {
                ui.painter().rect_stroke(rect, radius, stroke, StrokeKind::Inside);
            }
            focus_ring(ui, rect, radius, &resp);
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, self.text, font_medium(14.0), fg);
        }
        let resp = if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
        if self.tip.is_empty() {
            resp
        } else {
            resp.on_hover_text(self.tip)
        }
    }
}

/// Квадратная кнопка с одним значком. Подсказка обязательна — значок без подписи непонятен.
pub fn icon_btn(ui: &mut Ui, icon: &str, tip: &str, active: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(CONTROL_H, CONTROL_H), Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, tip));
    if ui.is_rect_visible(rect) {
        let bg = if active { ACCENT_DIM } else if resp.hovered() { FIELD_HOVER } else { FIELD };
        ui.painter().rect_filled(rect, R_MD as f32, bg);
        focus_ring(ui, rect, R_MD as f32, &resp);
        let fg = if !enabled { TEXT_FAINT } else if active { ACCENT_HOVER } else { TEXT };
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, font(17.0), fg);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip)
}

/// Пункт боковой навигации: значок и подпись под ним.
pub fn nav_item(ui: &mut Ui, icon: &str, label: &str, active: bool, tip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(RAIL_W - 16.0, 60.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, active, label));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(resp.id, active);
        let hover = ui.ctx().animate_bool_responsive(resp.id.with("h"), resp.hovered());
        let p = ui.painter();
        p.rect_filled(rect, 14.0, mix(mix(Color32::TRANSPARENT, Color32::from_white_alpha(12), hover), ACCENT_DIM, t));
        focus_ring(ui, rect, 14.0, &resp);
        let fg = mix(mix(TEXT_FAINT, TEXT, hover), ACCENT_HOVER, t);
        p.text(rect.center_top() + vec2(0.0, 21.0), Align2::CENTER_CENTER, icon, font(22.0), fg);
        p.text(rect.center_bottom() - vec2(0.0, 13.0), Align2::CENTER_CENTER, label, font_medium(11.0), mix(mix(TEXT_FAINT, TEXT_DIM, hover), TEXT, t));
    }
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip)
}

/// «Таблетка» выбора (профили, найденные телефоны, цвета фона).
/// Кружок цвета: помада, румяна.
pub fn swatch(ui: &mut Ui, hex: &str, selected: bool, name: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, enabled, selected, name));
    let color = Color32::from_hex(hex).unwrap_or(TEXT_DIM);
    let r = if resp.hovered() || selected { 12.0 } else { 11.0 };
    ui.painter().circle_filled(rect.center(), r, color);
    if selected || resp.has_focus() {
        ui.painter().circle_stroke(rect.center(), 15.0, Stroke::new(2.0_f32, if selected { ACCENT } else { TEXT }));
    }
    resp.on_hover_text(name)
}

pub fn chip(ui: &mut Ui, text: &str, selected: bool) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), font_medium(13.0), TEXT);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 24.0, 32.0), Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, enabled, selected, text));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(resp.id, selected);
        let mut bg = mix(FIELD, ACCENT, t);
        if resp.hovered() && !selected {
            bg = FIELD_HOVER;
        }
        ui.painter().rect_filled(rect, 16.0, bg);
        focus_ring(ui, rect, 16.0, &resp);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, font_medium(13.0), mix(TEXT_DIM, ON_ACCENT, t));
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Миниатюра образа: живая картинка, подпись и рамка у выбранного.
pub fn thumb(ui: &mut Ui, tex: Option<egui::TextureId>, label: &str, selected: bool, width: f32) -> Response {
    let img_h = (width * 9.0 / 16.0).round();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, img_h + 24.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, selected, label));
    if ui.is_rect_visible(rect) {
        let img = Rect::from_min_size(rect.min, vec2(width, img_h));
        let t = ui.ctx().animate_bool_responsive(resp.id, selected);
        match tex {
            Some(id) => {
                egui::Image::from_texture(egui::load::SizedTexture::new(id, img.size())).corner_radius(10.0).paint_at(ui, img);
            }
            None => {
                ui.painter().rect_filled(img, 10.0, FIELD);
            }
        }
        if resp.hovered() && !selected {
            ui.painter().rect_stroke(img, 10.0, Stroke::new(1.5_f32, Color32::from_white_alpha(90)), StrokeKind::Inside);
        }
        if t > 0.01 {
            ui.painter().rect_stroke(img, 10.0, Stroke::new(2.0_f32, mix(Color32::TRANSPARENT, ACCENT, t)), StrokeKind::Inside);
        }
        focus_ring(ui, img, 10.0, &resp);
        ui.painter().text(pos2(rect.center().x, img.bottom() + 13.0), Align2::CENTER_CENTER, label, font_medium(12.0), mix(TEXT_DIM, ACCENT_HOVER, t));
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

// ───────────────────────────────────────────────────────────── строки формы
/// «Подпись слева — элемент справа».
pub fn field_row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_height(CONTROL_H);
        ui.label(RichText::new(label).size(13.0).color(TEXT_DIM));
        ui.with_layout(Layout::right_to_left(Align::Center), add);
    });
}

pub fn text_field(ui: &mut Ui, text: &mut String, hint_text: &str, width: f32) -> Response {
    ui.add(
        egui::TextEdit::singleline(text)
            .desired_width(width)
            .hint_text(RichText::new(hint_text).color(TEXT_FAINT))
            .margin(Margin::symmetric(10, 8))
            .font(font(14.0)),
    )
}

/// Точка состояния с подписью: цвет дублируется текстом.
pub fn status(ui: &mut Ui, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(vec2(8.0, 18.0), Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.0, color);
        ui.add(egui::Label::new(RichText::new(text).size(13.0).color(TEXT)).wrap());
    });
}

/// Плашка-сообщение внутри карточки (ошибка с подсказкой, как исправить).
pub fn notice(ui: &mut Ui, color: Color32, icon: &str, text: &str) {
    Frame::new()
        .fill(mix(CARD, color, 0.12))
        .corner_radius(CornerRadius::same(R_MD))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.label(RichText::new(icon).size(16.0).color(color));
                ui.add(egui::Label::new(RichText::new(text).size(13.0).color(TEXT)).wrap());
            });
        });
}

/// Индикатор «идёт работа».
pub fn spinner(ui: &mut Ui, size: f32) {
    ui.add(egui::Spinner::new().size(size).color(ACCENT));
}

/// Стеклянная плашка поверх сцены.
pub fn glass_frame(radius: u8) -> Frame {
    Frame::new()
        .fill(glass())
        .stroke(Stroke::new(1.0_f32, glass_border()))
        .corner_radius(CornerRadius::same(radius))
        .shadow(egui::Shadow { offset: [0, 10], blur: 28, spread: 0, color: Color32::from_black_alpha(110) })
}
