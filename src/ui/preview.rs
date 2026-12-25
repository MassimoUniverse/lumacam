//! Центр окна: предпросмотр и полоса быстрых действий под ним.

use egui::{pos2, vec2, Align, Align2, Color32, Layout, Painter, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder};

use super::theme::*;
use super::widgets::*;
use super::{icon, App, Tab};
use crate::droidcam::{CamState, State, Status};
use crate::engine::{Cmd, Stats, ToastKind};

const BAR_H: f32 = CONTROL_H * 2.0 + 10.0;

fn overlay_chip(p: &Painter, anchor: Pos2, align: Align2, text: &str, fg: Color32) -> Rect {
    let galley = p.layout_no_wrap(text.to_string(), font_medium(12.5), fg);
    let rect = align.anchor_size(anchor, galley.size() + vec2(20.0, 10.0));
    p.rect_filled(rect, 8.0, Color32::from_black_alpha(165));
    p.galley(rect.min + vec2(10.0, 5.0), galley, fg);
    rect
}

fn battery_icon(level: u8) -> &'static str {
    match level {
        0..=15 => icon::BATTERY_WARNING,
        16..=40 => icon::BATTERY_LOW,
        41..=65 => icon::BATTERY_MEDIUM,
        66..=90 => icon::BATTERY_HIGH,
        _ => icon::BATTERY_FULL,
    }
}

fn clock(seconds: f32) -> String {
    let s = seconds.max(0.0) as u32;
    format!("{:02}:{:02}", s / 60, s % 60)
}

impl App {
    pub(super) fn center(&mut self, ui: &mut Ui, st: &Status, stats: &Stats, cam: &CamState) {
        let avail = ui.available_rect_before_wrap();
        let bar_h = if self.has_phone_row(cam) { BAR_H + CONTROL_H + 10.0 } else { BAR_H };
        let area = Rect::from_min_max(avail.min, pos2(avail.max.x, avail.max.y - bar_h - 14.0));
        let bar = Rect::from_min_max(pos2(avail.min.x, avail.max.y - bar_h), avail.max);
        self.preview(ui, area, st, stats);
        ui.scope_builder(UiBuilder::new().max_rect(bar), |ui| self.quick_bar(ui, st, stats, cam));
    }

    fn preview(&mut self, ui: &mut Ui, area: Rect, st: &Status, stats: &Stats) {
        let live = st.state == State::Streaming && self.tex.is_some() && stats.frames_out > 0;
        let (w, h) = self.s.out_size();
        let aspect = w as f32 / h.max(1) as f32;
        let size = if area.width() / area.height() > aspect {
            vec2(area.height() * aspect, area.height())
        } else {
            vec2(area.width(), area.width() / aspect)
        };
        let rect = Rect::from_center_size(area.center(), size);
        if !live {
            self.placeholder(ui, area, st);
            return;
        }
        let id = self.tex.as_ref().map(|t| t.0.id()).unwrap();
        // столько пикселей по ширине занимает картинка на экране — больше готовить незачем
        self.preview_px = (rect.width() * ui.ctx().pixels_per_point()).round() as u32;
        egui::Image::from_texture(egui::load::SizedTexture::new(id, rect.size())).corner_radius(R_LG as f32).paint_at(ui, rect);
        let p = ui.painter_at(rect);
        p.rect_stroke(rect, R_LG as f32, Stroke::new(1.0_f32, BORDER), StrokeKind::Inside);

        let resp = ui.interact(rect, ui.id().with("preview"), Sense::click());
        if self.pipette {
            let resp = resp.on_hover_cursor(egui::CursorIcon::Crosshair);
            if resp.clicked() {
                if let Some(pos) = resp.interact_pointer_pos() {
                    let (nx, ny) = ((pos.x - rect.left()) / rect.width(), (pos.y - rect.top()) / rect.height());
                    self.engine.cmd(Cmd::PickWb(nx, ny));
                    self.pipette = false;
                    self.s.wb_lock = true;
                    self.toast(ToastKind::Ok, "Баланс белого выставлен по этой точке и зафиксирован", None);
                }
            }
            overlay_chip(&p, rect.center_bottom() - vec2(0.0, 14.0), Align2::CENTER_BOTTOM, "Щёлкните по белому или серому предмету  ·  Esc — отмена", TEXT);
        }

        // ---- помощники: видны только в окне
        if self.s.show_grid {
            let c = Color32::from_white_alpha(70);
            for i in 1..3 {
                let x = rect.left() + rect.width() * i as f32 / 3.0;
                let y = rect.top() + rect.height() * i as f32 / 3.0;
                p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.0_f32, c));
                p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0_f32, c));
            }
        }
        if self.s.compare_split {
            let x = rect.center().x;
            p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(2.0_f32, Color32::from_white_alpha(220)));
            overlay_chip(&p, pos2(x - 10.0, rect.bottom() - 12.0), Align2::RIGHT_BOTTOM, "До", TEXT);
            overlay_chip(&p, pos2(x + 10.0, rect.bottom() - 12.0), Align2::LEFT_BOTTOM, "После", ACCENT_HOVER);
        }
        if self.s.show_faces {
            for f in &stats.faces {
                let r = Rect::from_min_size(
                    pos2(rect.left() + f[0] * rect.width(), rect.top() + f[1] * rect.height()),
                    vec2(f[2] * rect.width(), f[3] * rect.height()),
                );
                p.rect_stroke(r, 6.0, Stroke::new(2.0_f32, ACCENT), StrokeKind::Inside);
            }
        }
        if self.s.show_histogram {
            self.histogram(&p, rect, stats);
        }

        // ---- сведения о потоке
        let mbit = st.kbps / 1000.0;
        let mut line = format!("{}×{}   {:.0} к/с", st.size.0, st.size.1, stats.fps_out.round());
        if st.proto != "camera" {
            line += &format!("   {mbit:.1} Мбит/с");
        }
        let r = overlay_chip(&p, rect.left_top() + vec2(12.0, 12.0), Align2::LEFT_TOP, &line, TEXT);
        if stats.info.low_light {
            overlay_chip(&p, r.left_bottom() + vec2(0.0, 6.0), Align2::LEFT_TOP, &format!("{}  Мало света — включено шумоподавление", icon::MOON), TEXT_DIM);
        }
        let mut right = rect.right_top() + vec2(-12.0, 12.0);
        if let Some(b) = st.battery {
            let fg = if b <= 15 { DANGER } else { TEXT };
            let label = if b <= 15 { format!("{}  {b}% — зарядите телефон", battery_icon(b)) } else { format!("{}  {b}%", battery_icon(b)) };
            let r = overlay_chip(&p, right, Align2::RIGHT_TOP, &label, fg);
            right.x = r.left() - 8.0;
        }
        if let Some((_, secs)) = &stats.recording {
            let r = overlay_chip(&p, right, Align2::RIGHT_TOP, &format!("     Запись {}", clock(*secs)), TEXT);
            let blink = (ui.input(|i| i.time) * 2.0).sin() > -0.3;
            if blink {
                p.circle_filled(pos2(r.left() + 14.0, r.center().y), 4.5, DANGER);
            }
        }
    }

    fn histogram(&self, p: &Painter, rect: Rect, stats: &Stats) {
        let size = vec2(220.0, 96.0);
        let panel = Rect::from_min_size(rect.right_bottom() - size - vec2(12.0, 12.0), size);
        if panel.left() < rect.left() + 12.0 {
            return;
        }
        p.rect_filled(panel, 8.0, Color32::from_black_alpha(175));
        let colors = [Color32::from_rgb(255, 96, 96), Color32::from_rgb(96, 224, 120), Color32::from_rgb(110, 150, 255)];
        for (c, color) in colors.iter().enumerate() {
            let h = &stats.hist[c];
            // сглаживание по 5 соседям и нормировка по «почти максимуму», чтобы пик не прижимал остальное
            let smooth: Vec<f32> = (0..256).map(|i| (i.max(2) - 2..(i + 3).min(256)).map(|j| h[j]).sum::<f32>() / 5.0).collect();
            let mut sorted = smooth.clone();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let top = sorted[252].max(1e-6);
            let pts: Vec<Pos2> = smooth
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    pos2(
                        panel.left() + 6.0 + (panel.width() - 12.0) * i as f32 / 255.0,
                        panel.bottom() - 6.0 - (panel.height() - 12.0) * (v / top).min(1.0),
                    )
                })
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(1.2_f32, *color)));
        }
    }

    /// Вместо картинки — что происходит и что сделать дальше.
    fn placeholder(&mut self, ui: &mut Ui, area: Rect, st: &Status) {
        ui.painter().rect_filled(area, R_LG as f32, PANEL);
        ui.painter().rect_stroke(area, R_LG as f32, Stroke::new(1.0_f32, BORDER), StrokeKind::Inside);
        let usb = self.s.transport == "usb";
        let local = self.s.transport == "camera";
        let camo = self.s.transport == "camo";
        let mut go_pair = false;
        let host = if usb { "телефону по USB".to_string() } else { self.source_name() };
        let block_h: f32 = 300.0;
        let inner = Rect::from_center_size(area.center(), vec2(area.width().min(460.0), block_h.min(area.height() - 24.0)));
        let mut go_connect = false;
        let mut go_find = false;
        let mut go_cancel = false;
        let mut go_manual = false;
        let mut pick: Option<(String, u16)> = None;
        ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            match st.state {
                State::Connecting => {
                    ui.add_space(40.0);
                    spinner(ui, 30.0);
                    ui.add_space(6.0);
                    ui.label(RichText::new(if camo { "Жду телефон с Camo".to_string() } else { format!("Подключаюсь к {host}") }).font(font_semibold(18.0)));
                    ui.label(RichText::new(if st.message.is_empty() { "Подключение…" } else { &st.message }).size(14.0).color(TEXT_DIM));
                    ui.add_space(8.0);
                    go_cancel = Btn::new("Отмена", Kind::Ghost).min_width(160.0).show(ui).clicked();
                }
                State::Error => {
                    ui.label(RichText::new(icon::WIFI_SLASH).size(40.0).color(DANGER));
                    ui.label(RichText::new("Не получилось подключиться").font(font_semibold(18.0)));
                    ui.add(egui::Label::new(RichText::new(&st.message).size(14.0).color(TEXT_DIM)).wrap());
                    if self.s.auto_reconnect {
                        ui.label(RichText::new("LumaCam продолжает пробовать сама").size(12.0).color(TEXT_FAINT));
                    }
                    ui.add_space(4.0);
                    go_connect = Btn::new("Повторить сейчас", Kind::Primary).height(40.0).min_width(260.0).show(ui).clicked();
                    if local {
                        go_manual = Btn::new("Выбрать камеру", Kind::Ghost).min_width(260.0).show(ui).clicked();
                    } else if camo {
                        go_pair = Btn::new("Подключить по QR-коду заново", Kind::Ghost).min_width(260.0).show(ui).clicked();
                    } else {
                        go_find = Btn::new(&format!("{}  Найти телефон в сети", icon::MAGNIFYING_GLASS), Kind::Ghost).min_width(260.0).show(ui).clicked();
                    }
                    go_cancel = Btn::new("Остановить попытки", Kind::Ghost).min_width(260.0).show(ui).clicked();
                }
                _ => {
                    ui.label(RichText::new(icon::DEVICE_MOBILE).size(44.0).color(TEXT_FAINT));
                    ui.label(RichText::new(if local { "Камера не подключена" } else { "Телефон не подключён" }).font(font_semibold(18.0)));
                    let how = if camo {
                        "Откройте Camo на телефоне. Camo Studio на компьютере не нужна, телефон и компьютер должны быть в одной сети Wi-Fi."
                    } else if local {
                        "Откройте Camo Studio и подключите в ней телефон. Подойдёт и любая другая камера компьютера."
                    } else if usb {
                        "Откройте DroidCam на iPhone и подключите его кабелем. На телефоне нажмите «Доверять этому компьютеру»."
                    } else {
                        "Откройте DroidCam на iPhone. Телефон и компьютер должны быть в одной сети Wi-Fi."
                    };
                    ui.add(egui::Label::new(RichText::new(how).size(14.0).color(TEXT_DIM)).wrap());
                    ui.add_space(4.0);
                    if camo {
                        if self.can_connect() {
                            go_connect = Btn::new("Подключиться", Kind::Primary).height(40.0).min_width(260.0).show(ui).clicked();
                            go_pair = Btn::new("Подключить другой телефон", Kind::Ghost).min_width(260.0).show(ui).clicked();
                        } else {
                            go_pair = Btn::new("Подключить по QR-коду", Kind::Primary).height(40.0).min_width(260.0).show(ui).clicked();
                        }
                    } else if local {
                        go_connect = Btn::new(&format!("Подключиться к {host}"), Kind::Primary).height(40.0).min_width(260.0).show(ui).clicked();
                        go_manual = Btn::new("Выбрать другую камеру", Kind::Ghost).min_width(260.0).show(ui).clicked();
                    } else if self.discover_rx.is_some() {
                        ui.horizontal(|ui| {
                            ui.add_space((ui.available_width() - 190.0).max(0.0) / 2.0);
                            spinner(ui, 16.0);
                            ui.label(RichText::new("Ищу телефон в сети…").size(14.0).color(TEXT_DIM));
                        });
                    } else if usb {
                        go_connect = Btn::new("Подключиться по USB", Kind::Primary).height(40.0).min_width(260.0).show(ui).clicked();
                        go_manual = Btn::new("Подключиться по Wi-Fi", Kind::Ghost).min_width(260.0).show(ui).clicked();
                    } else if host.is_empty() {
                        go_find = Btn::new(&format!("{}  Найти телефон", icon::MAGNIFYING_GLASS), Kind::Primary).height(40.0).min_width(260.0).show(ui).clicked();
                        go_manual = Btn::new("Ввести адрес вручную", Kind::Ghost).min_width(260.0).show(ui).clicked();
                    } else {
                        go_connect = Btn::new(&format!("Подключиться к {host}"), Kind::Primary).height(40.0).min_width(260.0).show(ui).clicked();
                        go_find = Btn::new(&format!("{}  Найти другой телефон", icon::MAGNIFYING_GLASS), Kind::Ghost).min_width(260.0).show(ui).clicked();
                    }
                    if let Some(list) = self.found.as_ref().filter(|_| !local && !camo) {
                        for f in list.iter().take(3) {
                            let label = format!("{}{}", f.host, if f.confirmed { "  ·  DroidCam" } else { "" });
                            if Btn::new(&label, Kind::Secondary).min_width(260.0).tip("Подключиться к этому адресу").show(ui).clicked() {
                                pick = Some((f.host.clone(), f.port));
                            }
                        }
                    }
                }
            }
        });
        if let Some((h, port)) = pick {
            self.host_edit = h;
            self.port_edit = port.to_string();
            go_connect = true;
        }
        if go_connect {
            if !self.can_connect() {
                self.tab = Tab::Camera;
            } else {
                self.connect();
            }
        }
        if go_find {
            self.start_discovery();
        }
        if go_pair {
            self.engine.disconnect();
            self.reconnect_at = None;
            self.open_camo_pairing(ui.ctx());
        }
        if go_manual {
            self.tab = Tab::Camera;
        }
        if go_cancel {
            self.engine.disconnect();
            self.reconnect_at = None;
        }
    }

    /// То, что нужно каждый день, — сразу под картинкой.
    fn quick_bar(&mut self, ui: &mut Ui, st: &Status, stats: &Stats, cam: &CamState) {
        let live = st.state == State::Streaming;
        ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
        if self.has_phone_row(cam) {
            self.phone_row(ui, st, cam);
        }
        ui.horizontal(|ui| {
            ui.set_height(CONTROL_H);
            ui.label(RichText::new("Качество").size(13.0).color(TEXT_FAINT));
            let mut q = self.s.resolution.clone();
            let opts = [
                Seg::new("1280x720".to_string(), "720p"),
                Seg::new("1920x1080".to_string(), "1080p"),
                Seg::new("3840x2160".to_string(), "4K"),
            ];
            if segmented(ui, &mut q, &opts, false) {
                self.s.resolution = q.clone();
                if q == "3840x2160" && self.s.out_fps > 30 {
                    self.s.out_fps = 30;
                }
                if live {
                    self.toast(ToastKind::Info, format!("Переключаю телефон на {}", opts.iter().find(|o| o.value == q).map(|o| o.label).unwrap_or("")), None);
                }
            }
            ui.add_space(10.0);
            ui.label(RichText::new("Кадры").size(13.0).color(TEXT_FAINT));
            let uhd = self.s.resolution == "3840x2160";
            let mut fps = self.s.out_fps;
            let opts = [
                Seg::new(24u32, "24"),
                Seg::new(30u32, "30"),
                Seg { value: 60u32, label: "60", disabled: uhd.then_some("В 4K телефон отдаёт не больше 30 кадров в секунду") },
            ];
            if segmented(ui, &mut fps, &opts, false) {
                self.s.out_fps = fps;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if live {
                    let f = stats.info.focus as f32 / 100.0;
                    let (color, word) = if f >= 0.6 { (OK, "резко") } else if f >= 0.35 { (ACCENT, "мягко") } else { (DANGER, "не в фокусе") };
                    ui.label(RichText::new(word).size(13.0).color(TEXT_DIM));
                    let (r, resp) = ui.allocate_exact_size(vec2(96.0, CONTROL_H), Sense::hover());
                    let track = Rect::from_center_size(r.center(), vec2(96.0, 6.0));
                    ui.painter().rect_filled(track, 3.0, BORDER);
                    let shown = ui.ctx().animate_value_with_time(ui.id().with("focus"), f, 0.25);
                    ui.painter().rect_filled(Rect::from_min_size(track.min, vec2(96.0 * shown.clamp(0.02, 1.0), 6.0)), 3.0, color);
                    resp.on_hover_text("Резкость картинки относительно лучшей за последнее время. Если падает — нажмите «Автофокус»");
                    ui.label(RichText::new("Фокус").size(13.0).color(TEXT_FAINT));
                }
            });
        });
        ui.horizontal(|ui| {
            ui.set_height(CONTROL_H);
            // у камер компьютера фокусом и вспышкой управляет их собственная программа,
            // а Camo наводит фокус сам
            let camo = self.s.transport == "camo";
            ui.add_enabled_ui(live && !camo && self.s.transport != "camera", |ui| {
                if Btn::new(&format!("{}  Автофокус", icon::CROSSHAIR), Kind::Secondary).tip("Навести фокус заново  ·  F").show(ui).on_disabled_hover_text(if camo { "Camo наводит фокус сам" } else { "Доступно после подключения телефона" }).clicked() {
                    self.engine.cmd(Cmd::TriggerAf);
                }
            });
            ui.add_enabled_ui(live && self.s.transport != "camera", |ui| {
                let torch = cam.flag("led_on");
                let kind = if torch { Kind::Active } else { Kind::Secondary };
                if Btn::new(&format!("{}  Фонарик", icon::FLASHLIGHT), kind).tip("Вспышка телефона как подсветка  ·  L").show(ui).clicked() {
                    self.engine.phone("led", None);
                }
            });
            let kind = if self.s.compare_split { Kind::Active } else { Kind::Secondary };
            if Btn::new(&format!("{}  До / после", icon::SQUARE_HALF), kind).tip("Слева картинка с телефона, справа после обработки  ·  C").show(ui).clicked() {
                self.s.compare_split = !self.s.compare_split;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(live, |ui| {
                    match &stats.recording {
                        Some((_, secs)) => {
                            if Btn::new(&format!("{}  Стоп  {}", icon::STOP, clock(*secs)), Kind::Danger).tip("Остановить запись  ·  R").show(ui).clicked() {
                                self.engine.cmd(Cmd::ToggleRecord);
                            }
                        }
                        None => {
                            if Btn::new(&format!("{}  Запись", icon::RECORD), Kind::Secondary).tip("Записать видео в MP4  ·  R").show(ui).clicked() {
                                self.engine.cmd(Cmd::ToggleRecord);
                            }
                        }
                    }
                    if Btn::new(&format!("{}  Снимок", icon::CAMERA), Kind::Secondary).tip("Сохранить кадр в PNG  ·  S").show(ui).clicked() {
                        self.engine.cmd(Cmd::Snapshot);
                    }
                });
            });
        });
    }
}
