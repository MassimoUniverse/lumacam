//! Camo на телефоне: окно с QR-кодом и карточка подключения.

use egui::{Align, Color32, CornerRadius, Layout, Rect, RichText, Sense, Ui};

use super::theme::*;
use super::widgets::*;
use super::{icon, App, Dialog};
use crate::camo::{Book, PairState, Pairing};
use crate::engine::ToastKind;

fn paint_qr(ui: &mut Ui, (n, cells): &(usize, Vec<bool>), side: f32) {
    // вокруг кода нужно белое поле в четыре клетки, иначе камера его не узнаёт
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Image, true, "QR-код для Camo на телефоне"));
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(12), Color32::WHITE);
    let ppp = ui.ctx().pixels_per_point();
    // клетка — целое число точек экрана: без серых швов между клетками
    let cell = (side * ppp / (*n as f32 + 8.0)).floor().max(1.0) / ppp;
    let start = rect.center() - egui::Vec2::splat(cell * *n as f32 / 2.0);
    let start = egui::pos2((start.x * ppp).round() / ppp, (start.y * ppp).round() / ppp);
    for (y, row) in cells.chunks(*n).enumerate() {
        let mut x = 0;
        while x < *n {
            let from = x;
            while x < *n && row[x] {
                x += 1;
            }
            if x > from {
                let min = start + egui::vec2(from as f32 * cell, y as f32 * cell);
                p.rect_filled(Rect::from_min_size(min, egui::vec2((x - from) as f32 * cell, cell)), 0.0, Color32::BLACK);
            }
            x += 1;
        }
    }
}

impl App {
    pub(super) fn open_camo_pairing(&mut self, ctx: &egui::Context) {
        let mut book = Book::load();
        if let Err(e) = book.save() {
            // имя компьютера должно пережить перезапуск, иначе телефон его не узнает
            self.toast(ToastKind::Error, e, None);
            return;
        }
        book.phones.clear();
        let ctx = ctx.clone();
        self.dialog = Some(Dialog::Camo(Pairing::start(book.my_id, move || ctx.request_repaint())));
    }

    /// true — окно пора закрыть.
    pub(super) fn camo_dialog(&mut self, ui: &mut Ui, pairing: &mut Pairing) -> bool {
        let mut close = false;
        let state = pairing.state();
        ui.label(RichText::new("Подключить телефон с Camo").font(font_semibold(17.0)));
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 20.0;
            paint_qr(ui, &pairing.qr, 236.0);
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 12.0;
                for (n, text) in [
                    "Откройте Camo на телефоне. Телефон и компьютер должны быть в одной сети Wi-Fi.",
                    "Нажмите значок подключения в правом верхнем углу и наведите камеру на этот код.",
                    "Дождитесь картинки. Код нужен один раз: дальше LumaCam найдёт телефон сама.",
                ]
                .iter()
                .enumerate()
                {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.label(RichText::new(format!("{}", n + 1)).font(font_semibold(14.0)).color(ACCENT));
                        ui.add(egui::Label::new(RichText::new(*text).size(14.0).color(TEXT_DIM)).wrap());
                    });
                }
            });
        });
        match &state {
            PairState::Waiting => {
                ui.horizontal(|ui| {
                    spinner(ui, 14.0);
                    ui.label(RichText::new("Жду, пока телефон прочитает код").size(13.0).color(TEXT_DIM));
                });
            }
            PairState::Talking => {
                ui.horizontal(|ui| {
                    spinner(ui, 14.0);
                    ui.label(RichText::new("Телефон откликнулся, знакомлюсь с ним").size(13.0).color(TEXT));
                });
            }
            PairState::Failed(e) => notice(ui, DANGER, icon::WARNING_CIRCLE, e),
            PairState::Done(phone) => {
                let mut book = Book::load();
                book.remember(phone.clone());
                match book.save() {
                    Ok(()) => {
                        self.toast(ToastKind::Ok, format!("Телефон «{}» подключён", phone.name), None);
                        self.camo_book = book;
                        self.s.transport = "camo".into();
                        self.s.camo_lens.clear();
                        self.connect();
                    }
                    Err(e) => self.toast(ToastKind::Error, e, None),
                }
                close = true;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if matches!(state, PairState::Failed(_)) && Btn::new("Новый код", Kind::Primary).show(ui).clicked() {
                let ctx = ui.ctx().clone();
                *pairing = Pairing::start(Book::load().my_id, move || ctx.request_repaint());
            }
            close |= Btn::new("Отмена", Kind::Ghost).show(ui).clicked();
        });
        close
    }

    /// Телефоны, которые уже подключали.
    pub(super) fn camo_phones(&mut self, ui: &mut Ui) {
        if self.camo_book.phones.is_empty() {
            hint(ui, "LumaCam берёт картинку прямо из приложения Camo на телефоне — Camo Studio на компьютере не нужна. Один раз подключите телефон по QR-коду.");
            return;
        }
        let mut forget = None;
        for p in &self.camo_book.phones {
            ui.horizontal(|ui| {
                ui.set_height(CONTROL_H);
                ui.label(RichText::new(icon::DEVICE_MOBILE).size(18.0).color(TEXT_DIM));
                ui.label(RichText::new(&p.name).font(font_medium(14.0)).color(TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_btn(ui, icon::TRASH, &format!("Забыть «{}». Чтобы подключить его снова, понадобится QR-код", p.name), false).clicked() {
                        forget = Some(p.id.clone());
                    }
                });
            });
        }
        if let Some(id) = forget {
            let mut book = Book::load();
            book.forget(&id);
            match book.save() {
                Ok(()) => self.camo_book = book,
                Err(e) => self.toast(ToastKind::Error, e, None),
            }
        }
        hint(ui, "Откройте Camo на телефоне — картинка появится сама. Camo Studio на компьютере должна быть закрыта: телефон работает только с одной программой.");
    }
}
