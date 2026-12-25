//! Правая панель: вкладки «Картинка / Камера / Кадр / Вывод».

use egui::{Align, Frame, Layout, Margin, RichText, Sense, Ui};

use super::theme::*;
use super::widgets::*;
use super::{icon, open_folder, App, Tab};
use crate::auto::LOOKS;
use crate::droidcam::{CamState, State, Status};
use crate::engine::{Stats, ToastKind};
use crate::settings::Settings;
use crate::webcam::Camo;

pub const SIDE_W: f32 = 424.0;

/// Маленькая ссылка «Сбросить» в заголовке карточки.
fn reset_link(ui: &mut Ui, show: bool) -> bool {
    if !show {
        return false;
    }
    ui.add(egui::Label::new(RichText::new(format!("{}  Сбросить", icon::ARROW_COUNTER_CLOCKWISE)).size(12.0).color(TEXT_FAINT)).sense(Sense::click()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Вернуть значения этой группы по умолчанию")
        .clicked()
}

fn camera_name(raw: &str) -> String {
    match raw.to_lowercase().as_str() {
        "back" => "Основная".into(),
        "front" => "Фронтальная".into(),
        "ultrawide" | "ultra wide" | "wide" => "Широкая".into(),
        "telephoto" | "tele" => "Теле".into(),
        _ => raw.to_string(),
    }
}

impl App {
    pub(super) fn side_panel(&mut self, ctx: &egui::Context, st: &Status, stats: &Stats, cam: &CamState) {
        egui::SidePanel::right("side")
            .exact_width(SIDE_W)
            .resizable(false)
            .frame(Frame::new().fill(PANEL).inner_margin(Margin::ZERO))
            .show(ctx, |ui| {
                Frame::new().inner_margin(Margin { left: 14, right: 14, top: 12, bottom: 10 }).show(ui, |ui| {
                    let tabs = [
                        Seg::new(Tab::Picture, "Картинка"),
                        Seg::new(Tab::Portrait, "Портрет"),
                        Seg::new(Tab::Camera, "Камера"),
                        Seg::new(Tab::Frame, "Кадр"),
                        Seg::new(Tab::Output, "Вывод"),
                    ];
                    segmented(ui, &mut self.tab, &tabs, true);
                });
                let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt(self.tab as u8);
                if let Some(y) = self.scroll_to {
                    area = area.vertical_scroll_offset(y);
                }
                area.show(ui, |ui| {
                    Frame::new().inner_margin(Margin { left: 14, right: 14, top: 2, bottom: 16 }).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 12.0;
                        match self.tab {
                            Tab::Picture => self.tab_picture(ui),
                            Tab::Portrait => self.tab_portrait(ui, st, stats),
                            Tab::Camera => self.tab_camera(ui, st, cam),
                            Tab::Frame => self.tab_frame(ui),
                            Tab::Output => self.tab_output(ui, st, stats),
                        }
                    });
                });
            });
    }

    // ───────────────────────────────────────────────────────────── Картинка
    fn tab_picture(&mut self, ui: &mut Ui) {
        let mut arm_pipette = false;
        let pipette = self.pipette;
        let s = &mut self.s;
        card(ui, icon::MAGIC_WAND, "Автоматика", |ui| {
            let mut light = s.auto_exposure || s.auto_contrast;
            if toggle_row(ui, "Авто-свет", "Сама подбирает яркость и контраст под освещение", &mut light) {
                s.auto_exposure = light;
                s.auto_contrast = light;
            }
            if light {
                slider_i(ui, "Сила", &mut s.ae_strength, 0, 100, 80, "Насколько сильно автоматика исправляет яркость");
                slider_i(ui, "Светлее / темнее", &mut s.ae_compensation, -100, 100, 0, "Сдвинуть яркость, к которой стремится автоматика");
                toggle_row(ui, "Ночной режим", "В темноте усиливает сильнее и давит шум", &mut s.low_light);
            }
            separator(ui);
            toggle_row(ui, "Авто-цвет", "Убирает жёлтый или синий оттенок от ламп", &mut s.auto_wb);
            if s.auto_wb {
                slider_i(ui, "Сила", &mut s.awb_strength, 0, 100, 70, "Насколько сильно автоматика исправляет оттенок");
                ui.horizontal(|ui| {
                    let kind = if pipette { Kind::Active } else { Kind::Secondary };
                    if Btn::new(&format!("{}  Пипетка", icon::EYEDROPPER), kind)
                        .tip("Щёлкните по предмету на картинке, который должен быть белым или серым")
                        .show(ui)
                        .clicked()
                    {
                        arm_pipette = true;
                    }
                    let (text, kind) = if s.wb_lock {
                        (format!("{}  Зафиксирован", icon::LOCK_SIMPLE), Kind::Active)
                    } else {
                        (format!("{}  Зафиксировать", icon::LOCK_SIMPLE_OPEN), Kind::Secondary)
                    };
                    if Btn::new(&text, kind).tip("Запомнить текущий баланс белого и больше его не менять").show(ui).clicked() {
                        s.wb_lock = !s.wb_lock;
                    }
                });
            }
            separator(ui);
            toggle_row(ui, "Умный фокус", "Если картинка расплылась — просит телефон навести фокус заново", &mut s.smart_af);
        });
        if arm_pipette {
            self.pipette = !self.pipette;
        }
        let s = &mut self.s;

        card(ui, icon::PALETTE, "Образ", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for look in LOOKS {
                    if chip(ui, look.label, s.look == look.key).clicked() {
                        s.look = look.key.to_string();
                    }
                }
            });
            if s.look != "none" {
                slider_i(ui, "Сила образа", &mut s.look_amount, 0, 100, 100, "");
            }
        });

        let mut reset = false;
        let dirty = s.exposure != 0 || s.contrast != 0 || s.highlights != 0 || s.shadows != 0;
        card_with(ui, icon::SUN, "Свет", |ui| reset = reset_link(ui, dirty), |ui| {
            slider_i(ui, "Экспозиция", &mut s.exposure, -100, 100, 0, "Общая яркость, поверх автоматики");
            slider_i(ui, "Контраст", &mut s.contrast, -100, 100, 0, "");
            slider_i(ui, "Света", &mut s.highlights, -100, 100, 0, "Яркие участки: влево — вернуть детали в пересвете");
            slider_i(ui, "Тени", &mut s.shadows, -100, 100, 0, "Тёмные участки: вправо — вытянуть детали из тени");
        });
        if reset {
            (s.exposure, s.contrast, s.highlights, s.shadows) = (0, 0, 0, 0);
        }

        let mut reset = false;
        let dirty = s.temperature != 0 || s.tint != 0 || s.saturation != 0 || s.vibrance != 0;
        card_with(ui, icon::DROP, "Цвет", |ui| reset = reset_link(ui, dirty), |ui| {
            slider_i(ui, "Температура", &mut s.temperature, -100, 100, 0, "Влево — холоднее, вправо — теплее");
            slider_i(ui, "Оттенок", &mut s.tint, -100, 100, 0, "Влево — зеленее, вправо — пурпурнее");
            slider_i(ui, "Насыщенность", &mut s.saturation, -100, 100, 0, "");
            slider_i(ui, "Сочность", &mut s.vibrance, -100, 100, 0, "Усиливает бледные цвета и почти не трогает яркие — кожа остаётся естественной");
        });
        if reset {
            (s.temperature, s.tint, s.saturation, s.vibrance) = (0, 0, 0, 0);
        }

        let mut reset = false;
        let dirty = s.sharpen != 20 || s.clarity != 0 || s.denoise != 0 || s.vignette != 0;
        card_with(ui, icon::APERTURE, "Детали", |ui| reset = reset_link(ui, dirty), |ui| {
            slider_i(ui, "Резкость", &mut s.sharpen, 0, 100, 20, "");
            toggle_row(ui, "Авторезкость", "Добавляет резкости, когда фокус телефона «плывёт»", &mut s.auto_sharpen);
            slider_i(ui, "Чёткость", &mut s.clarity, 0, 100, 0, "Локальный контраст: делает картинку объёмнее");
            slider_i(ui, "Шумоподавление", &mut s.denoise, 0, 100, 0, "Убирает зерно в неподвижных частях кадра");
            slider_i(ui, "Виньетка", &mut s.vignette, 0, 100, 0, "Затемнение по краям кадра");
        });
        if reset {
            (s.sharpen, s.clarity, s.denoise, s.vignette) = (20, 0, 0, 0);
        }

        let def = Settings::default();
        let any = s.exposure != 0 || s.contrast != 0 || s.highlights != 0 || s.shadows != 0 || s.temperature != 0 || s.tint != 0
            || s.saturation != 0 || s.vibrance != 0 || s.clarity != 0 || s.denoise != 0 || s.vignette != 0 || s.look != "none" || s.sharpen != def.sharpen;
        if any && Btn::new(&format!("{}  Сбросить всю ручную коррекцию", icon::ARROW_COUNTER_CLOCKWISE), Kind::Ghost)
            .min_width(ui.available_width())
            .show(ui)
            .clicked()
        {
            let old = self.s.clone();
            let s = &mut self.s;
            (s.exposure, s.contrast, s.highlights, s.shadows) = (0, 0, 0, 0);
            (s.temperature, s.tint, s.saturation, s.vibrance) = (0, 0, 0, 0);
            (s.sharpen, s.clarity, s.denoise, s.vignette) = (def.sharpen, 0, 0, 0);
            s.look = "none".into();
            s.look_amount = 100;
            self.toast(ToastKind::Info, "Ручная коррекция сброшена", Some(super::ToastAction::Undo(Box::new(old))));
        }
    }

    // ───────────────────────────────────────────────────────────── Портрет
    fn tab_portrait(&mut self, ui: &mut Ui, st: &Status, stats: &Stats) {
        let live = st.state == State::Streaming;
        if !stats.vision_error.is_empty() {
            notice(ui, DANGER, icon::WARNING_CIRCLE, &stats.vision_error);
        }
        self.face_card(ui, live, stats);
        let s = &mut self.s;
        let seen = stats.faces.len();
        card(ui, icon::FRAME_CORNERS, "Авто-кадр", |ui| {
            toggle_row(ui, "Следить за лицом", "Кадр сам приближается и плавно едет за вами, как оператор", &mut s.auto_frame);
            if s.auto_frame {
                slider_i(ui, "Крупность", &mut s.frame_tightness, 0, 100, 45, "Влево — по пояс, вправо — крупный план");
                slider_i(ui, "Скорость", &mut s.frame_speed, 0, 100, 50, "Как быстро кадр догоняет вас");
                hint(ui, "Чтобы картинка не мылилась при приближении, выберите качество 1080p или 4K.");
                if live {
                    let (c, t) = if seen > 0 { (OK, "Лицо в кадре — слежу".to_string()) } else { (TEXT_FAINT, "Лица не видно — кадр стоит на месте".to_string()) };
                    status(ui, c, &t);
                }
            }
        });

        card(ui, icon::SELECTION_ALL, "Фон", |ui| {
            let opts = [
                Seg::new("off".to_string(), "Как есть"),
                Seg::new("blur".to_string(), "Размыть"),
                Seg::new("color".to_string(), "Залить цветом"),
            ];
            segmented(ui, &mut s.bg_mode, &opts, true);
            match s.bg_mode.as_str() {
                "blur" => {
                    slider_i(ui, "Сила размытия", &mut s.bg_blur, 0, 100, 60, "");
                }
                "color" => {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                        for (name, hex) in [("Тёмный", "#101418"), ("Серый", "#3a3d42"), ("Белый", "#f2f2f2"), ("Зелёный", "#00b140"), ("Синий", "#1d3557")] {
                            if chip(ui, name, s.bg_color.eq_ignore_ascii_case(hex)).clicked() {
                                s.bg_color = hex.to_string();
                            }
                        }
                    });
                    hint(ui, "«Зелёный» — под хромакей: фон потом можно вырезать фильтром в OBS.");
                }
                _ => {}
            }
            if s.bg_mode != "off" {
                hint(ui, "Силуэт определяет нейросеть на процессоре — это добавляет около половины ядра нагрузки.");
            }
        });

        card(ui, icon::SCAN, "Поиск лица", |ui| {
            toggle_row(ui, "Лицо важнее фона", "Авто-свет подбирает яркость по лицу, а не по всей картинке", &mut s.ae_face_priority);
            toggle_row(ui, "Показывать рамку лица", "Только в этом окне — чтобы видеть, что нашла автоматика", &mut s.show_faces);
            if live && (s.auto_frame || s.beauty_on() || s.show_faces || s.ae_face_priority || s.smart_af) {
                hint(ui, &format!("Поиск лица: {:.0} мс на кадр, 11 раз в секунду.{}", stats.face_ms, if s.bg_mode != "off" { format!(" Силуэт: {:.0} мс.", stats.mask_ms) } else { String::new() }));
            }
        });
    }

    /// Эффекты лица: готовые наборы, под ними — отдельные ползунки.
    fn face_card(&mut self, ui: &mut Ui, live: bool, stats: &Stats) {
        let s = &mut self.s;
        card(ui, icon::SPARKLE, "Лицо", |ui| {
            toggle_row(ui, "Эффекты для лица", "Видны везде: в OBS, на созвонах и в записи", &mut s.beauty);
            if !s.beauty {
                return;
            }
            if !stats.mesh.1.is_empty() {
                notice(ui, DANGER, icon::WARNING_CIRCLE, &stats.mesh.1);
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for p in FACE_PRESETS {
                    if chip(ui, p.name, p.matches(s)).on_hover_text(p.about).clicked() {
                        p.apply(s);
                    }
                }
            });
            let group = |ui: &mut Ui, title: &str, open: bool, add: &mut dyn FnMut(&mut Ui)| {
                egui::CollapsingHeader::new(RichText::new(title).size(13.0).color(TEXT_DIM)).id_salt(title).default_open(open).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 10.0;
                    add(ui);
                });
            };
            group(ui, "Кожа", true, &mut |ui| {
                slider_i(ui, "Гладкость", &mut s.skin_smooth, 0, 100, 0, "Убирает мелкие неровности; глаза, брови и губы остаются резкими");
                slider_i(ui, "Ровный тон", &mut s.face_tone, 0, 100, 0, "Убирает покраснения и пятна");
                slider_i(ui, "Круги под глазами", &mut s.face_under_eyes, 0, 100, 0, "Осветляет тени под глазами");
                slider_i(ui, "Сияние", &mut s.face_glow, 0, 100, 0, "Мягко подсвечивает кожу");
            });
            group(ui, "Глаза и улыбка", false, &mut |ui| {
                slider_i(ui, "Выразительный взгляд", &mut s.face_eyes, 0, 100, 0, "Глаза ярче, белки чище");
                slider_i(ui, "Белые зубы", &mut s.face_teeth, 0, 100, 0, "Работает, когда рот приоткрыт");
            });
            group(ui, "Макияж", false, &mut |ui| {
                slider_i(ui, "Помада", &mut s.face_lips, 0, 100, 0, "");
                if s.face_lips > 0 {
                    colors(ui, &mut s.face_lips_color, LIP_COLORS);
                }
                slider_i(ui, "Румяна", &mut s.face_blush, 0, 100, 0, "");
                if s.face_blush > 0 {
                    colors(ui, &mut s.face_blush_color, BLUSH_COLORS);
                }
            });
            group(ui, "Форма лица", false, &mut |ui| {
                slider_i(ui, "Тоньше овал", &mut s.face_slim, 0, 100, 0, "Подтягивает щёки и челюсть. Фон рядом с лицом чуть сдвигается");
                slider_i(ui, "Больше глаза", &mut s.face_eye_size, 0, 100, 0, "");
                slider_i(ui, "Тоньше нос", &mut s.face_nose, 0, 100, 0, "");
                hint(ui, "В профиль форма не меняется, чтобы лицо не искажалось.");
            });
            if live && s.beauty_on() {
                if stats.faces.is_empty() {
                    status(ui, TEXT_FAINT, "Лица не видно — эффекты ждут");
                } else {
                    hint(ui, &format!("Точки лица: {:.0} мс, 30 раз в секунду. Работает для двух лиц сразу; нагрузка — около половины ядра процессора.", stats.mesh.0));
                }
            }
        });
    }

    // ───────────────────────────────────────────────────────────── Камера
    /// Выбор камеры компьютера: Camo первой, с подсказкой, если она не готова.
    fn camera_picker(&mut self, ui: &mut Ui) {
        self.poll_cameras();
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        let Some((list, camo)) = self.cams.clone() else {
            hint(ui, "Смотрю, какие камеры есть на компьютере…");
            return;
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            if camo != Camo::Ready && chip(ui, "Camo", self.s.camera.is_empty()).clicked() {
                self.s.camera.clear();
            }
            for d in &list {
                let is_camo = crate::webcam::is_camo(&d.name);
                let on = self.s.camera == d.name || (is_camo && self.s.camera.is_empty());
                if chip(ui, &d.name, on).clicked() {
                    self.s.camera = if is_camo { String::new() } else { d.name.clone() };
                }
            }
        });
        if !self.s.camera.is_empty() {
            return;
        }
        match camo {
            Camo::Ready => hint(ui, "LumaCam берёт картинку, которую показывает Camo Studio. Чтобы обойтись без неё, выберите выше «Camo»."),
            Camo::Closed => notice(ui, ACCENT, icon::INFO, "Camo Studio закрыта. Откройте её и подключите телефон — камера появится сама."),
            Camo::Missing => {
                hint(ui, "Нужны две программы: Camo Studio на компьютере и Camo на телефоне. Без них здесь можно выбрать любую другую камеру.");
                if Btn::new("Сайт Camo", Kind::Secondary).show(ui).clicked() {
                    crate::webcam::open_camo_site();
                }
            }
        }
    }

    fn tab_camera(&mut self, ui: &mut Ui, st: &Status, cam: &CamState) {
        let mut do_connect = false;
        let mut do_disconnect = false;
        let mut do_find = false;
        let mut do_pair = false;
        let mut pick: Option<(String, u16)> = None;
        let searching = self.discover_rx.is_some();
        card(ui, icon::WIFI_HIGH, "Подключение", |ui| {
            match st.state {
                State::Streaming => status(ui, OK, &format!("В эфире: {}×{}, {}", st.size.0, st.size.1, match st.codec.as_str() { "avc" => "H.264", "jpg" => "MJPEG", c => c })),
                State::Connecting => status(ui, ACCENT, if st.message.is_empty() { "Подключение…" } else { &st.message }),
                State::Error => notice(ui, DANGER, icon::WARNING_CIRCLE, &st.message),
                State::Idle => status(ui, TEXT_FAINT, "Не подключено"),
            }
            let opts = [
                Seg::new("wifi".to_string(), "Wi-Fi"),
                Seg::new("usb".to_string(), "USB"),
                Seg::new("camo".to_string(), "Camo"),
                Seg::new("camera".to_string(), "Камеры ПК"),
            ];
            segmented(ui, &mut self.s.transport, &opts, true);
            let usb = self.s.transport == "usb";
            let local = self.s.transport == "camera";
            let camo = self.s.transport == "camo";
            if camo {
                self.camo_phones(ui);
            } else if local {
                self.camera_picker(ui);
            } else if usb {
                hint(ui, "По кабелю картинка стабильнее и без задержек сети. Нужна служба Apple: iTunes или приложение «Устройства Apple». На телефоне нажмите «Доверять этому компьютеру».");
            } else {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let w = ui.available_width() - 86.0 - 6.0;
                    let r = text_field(ui, &mut self.host_edit, "IP телефона, например 192.168.0.10", w);
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let r2 = text_field(ui, &mut self.port_edit, "Порт", 86.0 - 20.0).on_hover_text("Порт DroidCam, обычно 4747");
                    if enter || (r2.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                        do_connect = true;
                    }
                });
                hint(ui, "Адрес показан на экране DroidCam в телефоне.");
            }
            ui.horizontal(|ui| {
                let active = st.state != State::Idle;
                let w = (ui.available_width() - 8.0) * 0.5;
                if active {
                    if Btn::new("Отключиться", Kind::Danger).min_width(w).show(ui).clicked() {
                        do_disconnect = true;
                    }
                } else if camo && !self.can_connect() {
                    if Btn::new("Подключить по QR-коду", Kind::Primary).min_width(ui.available_width()).show(ui).clicked() {
                        do_pair = true;
                    }
                    return;
                } else if Btn::new("Подключиться", Kind::Primary).min_width(w).show(ui).clicked() {
                    do_connect = true;
                }
                if camo {
                    if Btn::new("Новый телефон", Kind::Secondary).min_width(w).tip("Показать QR-код для ещё одного телефона с Camo").show(ui).clicked() {
                        do_pair = true;
                    }
                    return;
                }
                if local {
                    if Btn::new("Открыть Camo Studio", Kind::Secondary).min_width(w).show(ui).clicked() {
                        crate::webcam::open_camo_studio();
                    }
                    return;
                }
                ui.add_enabled_ui(!searching && !usb, |ui| {
                    let label = if searching { "Ищу…".to_string() } else { format!("{}  Найти телефон", icon::MAGNIFYING_GLASS) };
                    if Btn::new(&label, Kind::Secondary).min_width(w).tip("Поискать DroidCam в вашей сети Wi-Fi").show(ui).clicked() {
                        do_find = true;
                    }
                });
            });
            if let Some(list) = self.found.as_ref().filter(|_| !local && !camo) {
                if list.is_empty() {
                    hint(ui, "В сети телефон не нашёлся. Проверьте, что DroidCam открыт и телефон подключён к тому же Wi-Fi.");
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                        for f in list.iter().take(6) {
                            let label = if f.confirmed { format!("{}  ·  DroidCam", f.host) } else { f.host.clone() };
                            if chip(ui, &label, f.host == self.s.host).on_hover_text("Подключиться к этому адресу").clicked() {
                                pick = Some((f.host.clone(), f.port));
                            }
                        }
                    });
                }
            }
            egui::CollapsingHeader::new(RichText::new("Дополнительно").size(13.0).color(TEXT_DIM)).id_salt("conn-adv").show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                if !local && !camo {
                field_row(ui, "Кодек", |ui| {
                    let opts = [Seg::new("avc".to_string(), "H.264"), Seg::new("jpg".to_string(), "MJPEG")];
                    segmented(ui, &mut self.s.codec, &opts, false);
                });
                hint(ui, "H.264 — меньше трафика по Wi-Fi. MJPEG — если картинка рассыпается на квадраты.");
                field_row(ui, "Протокол", |ui| {
                    let opts = [
                        Seg::new("auto".to_string(), "Авто"),
                        Seg::new("obs".to_string(), "OBS"),
                        Seg::new("classic".to_string(), "Старый"),
                        Seg::new("mjpeg".to_string(), "HTTP"),
                    ];
                    segmented(ui, &mut self.s.protocol, &opts, false);
                });
                }
                toggle_row(ui, "Переподключаться при обрыве", "", &mut self.s.auto_reconnect);
                toggle_row(ui, "Подключаться при запуске", "", &mut self.s.connect_on_start);
            });
        });
        if let Some((h, p)) = pick {
            self.host_edit = h;
            self.port_edit = p.to_string();
            do_connect = true;
        }
        if do_connect {
            if !self.can_connect() {
                self.toast(ToastKind::Info, "Введите IP телефона или нажмите «Найти телефон»", None);
            } else {
                self.connect();
            }
        }
        if do_disconnect {
            self.engine.disconnect();
            self.reconnect_at = None;
        }
        if do_find {
            self.start_discovery();
        }
        if do_pair {
            // пока показан код, прежнее подключение не должно занимать телефон
            self.engine.disconnect();
            self.reconnect_at = None;
            self.open_camo_pairing(ui.ctx());
        }

        // ---- пульт камеры телефона
        let live = st.state == State::Streaming;
        let has_remote = live && !cam.info.is_empty();
        let mut actions: Vec<(&'static str, &'static str, Option<f64>)> = Vec::new();
        let zoom = self.phone_value("zmValue", cam.num("zmValue").unwrap_or(1.0));
        let ev = self.phone_value("evValue", cam.num("evValue").unwrap_or(0.0));
        let mf = self.phone_value("mfValue", cam.num("mfValue").unwrap_or(0.5));
        let wb = self.phone_value("wbValue", cam.num("wbValue").unwrap_or(4500.0));
        card(ui, icon::DEVICE_MOBILE, if self.s.transport == "camera" { "Управление камерой" } else { "Камера телефона" }, |ui| {
            if self.s.transport == "camera" {
                hint(ui, "Объектив, зум и фокус настраиваются в самой Camo Studio или в программе камеры.");
                return;
            }
            if !live {
                hint(ui, "Управление объективом, зумом и фокусом телефона появится после подключения.");
                return;
            }
            if !has_remote {
                hint(ui, "Эта версия DroidCam не отдаёт состояние камеры. Доступны только автофокус и фонарик — кнопки под картинкой.");
                return;
            }
            if self.s.transport == "camo" {
                let active = cam.num("active").unwrap_or(0.0) as usize;
                ui.label(RichText::new("Объектив").size(13.0).color(TEXT_DIM));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    for (i, name) in cam.cameras.iter().enumerate() {
                        if chip(ui, name, i == active).clicked() && i != active {
                            if let Some(id) = cam.camera_ids.get(i) {
                                self.s.camo_lens = id.clone();
                            }
                            actions.push(("", "camera", Some(i as f64)));
                        }
                    }
                });
                hint(ui, "Фокус и экспозицию телефон подстраивает сам. Свет, цвет и образы настраиваются на вкладке «Картинка».");
                return;
            }
            if cam.cameras.len() > 1 {
                let mut active = cam.num("active").unwrap_or(0.0) as usize;
                let names: Vec<String> = cam.cameras.iter().map(|c| camera_name(c)).collect();
                let opts: Vec<Seg<usize>> = names.iter().enumerate().map(|(i, n)| Seg::new(i, n.as_str())).collect();
                ui.label(RichText::new("Объектив").size(13.0).color(TEXT_DIM));
                if segmented(ui, &mut active, &opts, true) {
                    actions.push(("active", "camera", Some(active as f64)));
                }
            }
            if super::cam_has(cam, "zmValue") {
                let (lo, hi) = (cam.num("zmMin").unwrap_or(1.0), cam.num("zmMax").unwrap_or(10.0));
                if hi > lo {
                    let mut v = zoom;
                    if slider(ui, SliderSpec { label: "Зум телефона", min: lo, max: hi.min(10.0), step: 0.1, default: lo, help: "Оптический и цифровой зум самой камеры — качественнее, чем приближение в LumaCam" }, &mut v, |v| format!("{v:.1}×")) {
                        actions.push(("zmValue", "zoom", Some(v)));
                    }
                }
            }
            if super::cam_has(cam, "evValue") {
                let (lo, hi) = (cam.num("evMin").unwrap_or(-8.0).max(-4.0), cam.num("evMax").unwrap_or(8.0).min(4.0));
                let mut v = ev.clamp(lo, hi);
                if slider(ui, SliderSpec { label: "Экспозиция телефона", min: lo, max: hi, step: 0.1, default: 0.0, help: "Яркость на стороне камеры: лучше исправлять здесь, чем вытягивать потом" }, &mut v, |v| format!("{v:+.1} EV")) {
                    actions.push(("evValue", "ev", Some(v)));
                }
                let mut lock = cam.flag("aeLock");
                if toggle_row(ui, "Замок экспозиции", "Телефон перестаёт сам менять яркость", &mut lock) {
                    actions.push(("", "el_toggle", None));
                }
            }
            separator(ui);
            let mode = cam.num("focusMode").unwrap_or(0.0) as i32;
            let mut m = mode;
            ui.label(RichText::new("Фокус").size(13.0).color(TEXT_DIM));
            let opts = [Seg::new(0, "По нажатию"), Seg::new(1, "Следящий"), Seg::new(2, "Ручной")];
            if segmented(ui, &mut m, &opts, true) {
                if m == 2 {
                    actions.push(("mfValue", "mf", Some(mf)));
                } else {
                    actions.push(("", "focus_mode", Some(m as f64)));
                }
            }
            if mode == 2 {
                let mut v = mf;
                if slider(ui, SliderSpec { label: "Дистанция фокуса", min: 0.0, max: 1.0, step: 0.01, default: 0.5, help: "0 — близко, 1 — далеко" }, &mut v, |v| format!("{:.0}%", v * 100.0)) {
                    actions.push(("mfValue", "mf", Some(v)));
                }
            }
            if super::cam_has(cam, "wbValue") {
                separator(ui);
                let mut auto = cam.num("wbMode").unwrap_or(0.0) == 0.0;
                if toggle_row(ui, "Авто-баланс белого телефона", "Выключите, чтобы задать температуру вручную", &mut auto) {
                    if auto {
                        actions.push(("", "wb_auto", None));
                    } else {
                        actions.push(("wbValue", "wb_k", Some(wb)));
                    }
                }
                if !auto {
                    let (lo, hi) = (cam.num("wbMin").unwrap_or(2000.0), cam.num("wbMax").unwrap_or(8000.0));
                    let mut v = wb.clamp(lo, hi);
                    if slider(ui, SliderSpec { label: "Температура", min: lo, max: hi, step: 50.0, default: 4500.0f64.clamp(lo, hi), help: "" }, &mut v, |v| format!("{v:.0} K")) {
                        actions.push(("wbValue", "wb_k", Some(v)));
                    }
                }
                let mut lock = cam.flag("wbLock");
                if toggle_row(ui, "Замок баланса белого", "", &mut lock) {
                    actions.push(("", "wb_lock", None));
                }
            }
        });
        for (key, action, value) in actions {
            match value {
                Some(v) if !key.is_empty() => self.phone_set(key, action, v),
                v => {
                    self.engine.phone(action, v);
                }
            }
        }
    }

    // ───────────────────────────────────────────────────────────── Кадр
    fn tab_frame(&mut self, ui: &mut Ui) {
        let s = &mut self.s;
        let mut reset = false;
        let dirty = s.zoom != 100 || s.pan_x != 0 || s.pan_y != 0;
        card_with(ui, icon::CROP, "Кадрирование", |ui| reset = reset_link(ui, dirty), |ui| {
            let mut z = s.zoom as f64 / 100.0;
            if slider(ui, SliderSpec { label: "Приближение", min: 1.0, max: 4.0, step: 0.05, default: 1.0, help: "Цифровое приближение. Чтобы не терять качество, выберите 1080p или 4K" }, &mut z, |v| format!("{v:.2}×")) {
                s.zoom = (z * 100.0).round() as i32;
            }
            ui.add_enabled_ui(s.zoom > 100, |ui| {
                slider_i(ui, "Сдвиг по горизонтали", &mut s.pan_x, -100, 100, 0, "");
                slider_i(ui, "Сдвиг по вертикали", &mut s.pan_y, -100, 100, 0, "");
            });
            ui.label(RichText::new("Если формат телефона и выхода не совпадает").size(13.0).color(TEXT_DIM));
            let opts = [Seg::new("fill".to_string(), "Заполнить кадр"), Seg::new("fit".to_string(), "Вписать с полями")];
            segmented(ui, &mut s.fit_mode, &opts, true);
        });
        if reset {
            (s.zoom, s.pan_x, s.pan_y) = (100, 0, 0);
        }

        card(ui, icon::ARROW_CLOCKWISE, "Ориентация", |ui| {
            ui.label(RichText::new("Поворот").size(13.0).color(TEXT_DIM));
            let opts = [Seg::new(0, "0°"), Seg::new(90, "90°"), Seg::new(180, "180°"), Seg::new(270, "270°")];
            segmented(ui, &mut s.rotate, &opts, true);
            toggle_row(ui, "Зеркало", "Отразить по горизонтали  ·  M", &mut s.mirror);
            toggle_row(ui, "Перевернуть", "Отразить по вертикали", &mut s.flip_v);
        });

        card(ui, icon::EYE, "Помощники", |ui| {
            hint(ui, "Видны только в этом окне — в OBS и другие программы не попадают.");
            toggle_row(ui, "До / после", "Половина кадра без обработки  ·  C", &mut s.compare_split);
            toggle_row(ui, "Сетка третей", "Чтобы ровно сесть в кадр  ·  G", &mut s.show_grid);
            toggle_row(ui, "Гистограмма", "Распределение яркости по каналам  ·  H", &mut s.show_histogram);
            toggle_row(ui, "Подсветка резкости", "Зелёным — то, что в фокусе  ·  P", &mut s.show_peaking);
            toggle_row(ui, "Зебра", "Красные полосы там, где картинка пересвечена  ·  Z", &mut s.show_zebra);
        });
    }

    // ───────────────────────────────────────────────────────────── Вывод
    fn tab_output(&mut self, ui: &mut Ui, st: &Status, stats: &Stats) {
        let live = st.state == State::Streaming;
        let mut obs_action: Option<&'static str> = None;
        let busy = self.obs.busy;
        let backup = self.obs.backup;
        let info = self.obs.info.clone();
        let relay_on = self.s.relay_enabled;
        card(ui, icon::BROADCAST, "OBS Studio", |ui| {
            if !crate::obs_link::installed() {
                status(ui, TEXT_FAINT, "OBS Studio не найден на этом компьютере");
                hint(ui, "Установите OBS Studio — вместе с ним ставится и виртуальная камера для других программ.");
                return;
            }
            match &info {
                None => {
                    ui.horizontal(|ui| {
                        spinner(ui, 14.0);
                        ui.label(RichText::new("Проверяю OBS…").size(13.0).color(TEXT_DIM));
                    });
                }
                Some(Err(e)) => {
                    status(ui, TEXT_FAINT, e);
                    if e.contains("не запущен") {
                        hint(ui, "Запустите OBS — LumaCam увидит его сама, перезапускать ничего не нужно.");
                    }
                    if backup {
                        hint(ui, "Источник DroidCam в OBS сейчас настроен на LumaCam. Вернуть прямое подключение к телефону можно, когда OBS запущен.");
                    }
                }
                Some(Ok(o)) => {
                    let attached = !o.droidcam_attached.is_empty();
                    let wrong_port = attached && o.attached_port.is_some() && o.attached_port != Some(self.s.relay_port);
                    if wrong_port {
                        status(ui, ACCENT, "OBS настроен на LumaCam, но на другой порт");
                        hint(ui, &format!("Источник в OBS ждёт LumaCam на порту {}, а «режим телефона» сейчас на {}.", o.attached_port.unwrap_or(0), self.s.relay_port));
                        ui.add_enabled_ui(!busy && relay_on, |ui| {
                            if Btn::new("Исправить порт в OBS", Kind::Primary).min_width(ui.available_width()).height(38.0).show(ui).clicked() {
                                obs_action = Some("attach");
                            }
                            if Btn::new("Вернуть как было", Kind::Ghost).tip("Источник в OBS снова будет подключаться к телефону напрямую").show(ui).clicked() {
                                obs_action = Some("restore");
                            }
                        });
                    } else if attached {
                        status(ui, OK, "OBS берёт картинку у LumaCam");
                        hint(ui, &format!("Источник: {}. Пока LumaCam закрыта, он в OBS пустой.", o.droidcam_attached.join(", ")));
                        if (o.fps - self.s.out_fps as f32).abs() > 1.0 {
                            notice(ui, INFO, icon::INFO, &format!("Холст OBS — {:.0} к/с, а LumaCam отдаёт {}. Для полной плавности поставьте одинаково (кнопки «Кадры» под картинкой).", o.fps, self.s.out_fps));
                        }
                        ui.add_enabled_ui(!busy, |ui| {
                            if Btn::new("Вернуть как было", Kind::Ghost).tip("Источник в OBS снова будет подключаться к телефону напрямую").show(ui).clicked() {
                                obs_action = Some("restore");
                            }
                        });
                    } else if !o.droidcam_inputs.is_empty() {
                        status(ui, ACCENT, "OBS подключён к телефону напрямую");
                        hint(ui, "Телефон отдаёт видео только одной программе: пока его держит OBS, LumaCam картинку не получит. Переведите источник на LumaCam — положение и размер в сценах не изменятся.");
                        ui.add_enabled_ui(!busy && relay_on, |ui| {
                            if Btn::new(&format!("{}  Подключить OBS к LumaCam", icon::PLUGS_CONNECTED), Kind::Primary)
                                .min_width(ui.available_width())
                                .height(38.0)
                                .show(ui)
                                .clicked()
                            {
                                obs_action = Some("attach");
                            }
                        });
                        if !relay_on {
                            hint(ui, "Сначала включите «Режим телефона» ниже.");
                        }
                    } else {
                        status(ui, TEXT_FAINT, &format!("OBS {} запущен, камеры LumaCam в сценах нет", o.version));
                        if o.vcam_input {
                            hint(ui, "Источник «LumaCam» уже создан — добавьте его в нужную сцену в OBS.");
                        } else {
                            ui.add_enabled_ui(!busy, |ui| {
                                if Btn::new(&format!("{}  Добавить камеру в текущую сцену", icon::PLUS), Kind::Primary)
                                    .min_width(ui.available_width())
                                    .height(38.0)
                                    .show(ui)
                                    .clicked()
                                {
                                    obs_action = Some("vcam");
                                }
                            });
                        }
                    }
                    if busy {
                        ui.horizontal(|ui| {
                            spinner(ui, 14.0);
                            ui.label(RichText::new("Настраиваю OBS…").size(13.0).color(TEXT_DIM));
                        });
                    }
                }
            }
        });
        if let Some(a) = obs_action {
            self.obs_run(a);
        }

        let s = &mut self.s;
        card(ui, icon::WEBCAM, "Камера для программ", |ui| {
            toggle_row(ui, "Виртуальная камера", "Zoom, Discord, Telegram, браузеры видят LumaCam как обычную веб-камеру", &mut s.vcam_enabled);
            if s.vcam_enabled {
                if !stats.vcam_error.is_empty() {
                    notice(ui, DANGER, icon::WARNING_CIRCLE, &stats.vcam_error);
                } else if stats.vcam_active {
                    status(ui, OK, &format!("Работает. В программе выберите камеру «{}»", crate::vcam::DEVICE_NAME));
                } else {
                    status(ui, TEXT_FAINT, if live { "Запускается…" } else { "Включится, когда пойдёт видео с телефона" });
                }
            }
        });

        let mut port_text = std::mem::take(&mut self.relay_port_edit);
        let s = &mut self.s;
        card(ui, icon::PLUGS, "Режим телефона", |ui| {
            toggle_row(ui, "Отвечать как приложение DroidCam", "Плагин DroidCam в OBS и другие клиенты подключаются к LumaCam вместо телефона", &mut s.relay_enabled);
            if s.relay_enabled {
                field_row(ui, "Порт на этом компьютере", |ui| {
                    let r = text_field(ui, &mut port_text, "4747", 70.0);
                    if r.lost_focus() {
                        match port_text.trim().parse::<u16>() {
                            Ok(p) if p >= 1024 => s.relay_port = p,
                            _ => port_text = s.relay_port.to_string(),
                        }
                    }
                });
                if !stats.relay_error.is_empty() {
                    notice(ui, DANGER, icon::WARNING_CIRCLE, &stats.relay_error);
                } else if stats.relay_clients.is_empty() {
                    status(ui, TEXT_FAINT, &format!("Ждёт подключения на 127.0.0.1:{}", s.relay_port));
                } else {
                    for c in &stats.relay_clients {
                        status(ui, OK, c);
                    }
                }
                hint(ui, "Доступно только с этого компьютера, в сеть не открывается.");
            }
        });
        self.relay_port_edit = port_text;

        let s = &mut self.s;
        card(ui, icon::GAUGE, "Плавность и размер", |ui| {
            toggle_row(ui, "Выравнивать кадры по времени съёмки", "По Wi-Fi кадры приходят неровно. LumaCam выпускает их через равные промежутки — без микрорывков в OBS", &mut s.smooth_pacing);
            if live && s.smooth_pacing {
                hint(ui, &format!("Сейчас: разброс ±{:.1} мс, добавленная задержка {:.0} мс.", stats.jitter_ms, stats.pacer_ms));
            }
            separator(ui);
            toggle_row(ui, "Приоритет на видеокарте", "Без него игра на весь экран забирает видеокарту целиком, и камера падает до 30 кадров в секунду", &mut s.gpu_priority);
            let want = s.gpu_priority;
            match (want, stats.gpu_priority) {
                (true, 5) => status(ui, OK, "Получен: кадры не ждут игру"),
                (true, 3 | 4) => status(ui, ACCENT, "Получен частично — под тяжёлой игрой возможны пропуски"),
                (true, 0) => notice(ui, DANGER, icon::WARNING_CIRCLE, "Windows отказал. Запустите LumaCam от имени администратора — иначе под игрой камера будет терять кадры."),
                (true, _) => hint(ui, "Включится после перезапуска LumaCam."),
                (false, p) if p > 0 => hint(ui, "Выключится после перезапуска LumaCam."),
                _ => {}
            }
            separator(ui);
            ui.label(RichText::new("Размер кадра на выходе").size(13.0).color(TEXT_DIM));
            let opts = [
                Seg::new("auto".to_string(), "Как у телефона"),
                Seg::new("1280x720".to_string(), "720p"),
                Seg::new("1920x1080".to_string(), "1080p"),
            ];
            let mut cur = if crate::settings::parse_size(&s.out_resolution).is_some() { s.out_resolution.clone() } else { "auto".to_string() };
            if !opts.iter().any(|o| o.value == cur) {
                cur = "auto".into();
            }
            if segmented(ui, &mut cur, &opts, true) {
                s.out_resolution = cur;
            }
            hint(ui, "4K с телефона на выходе уменьшается до 1080p: так удобно приближать без потери качества.");
        });

        let dir = s.record_dir.clone();
        card(ui, icon::FOLDER_OPEN, "Записи и снимки", |ui| {
            ui.add(egui::Label::new(RichText::new(&dir).size(13.0).color(TEXT_DIM)).wrap());
            if Btn::new(&format!("{}  Открыть папку", icon::FOLDER_OPEN), Kind::Secondary).show(ui).clicked() {
                open_folder(&dir);
            }
        });

        let st = self.upd.state();
        let mut check = false;
        let mut open_dialog = false;
        let auto = &mut self.s.check_updates;
        card(ui, icon::INFO, "О программе", |ui| {
            use crate::update::{open_page, State as U, REPO_URL, VERSION};
            field_row(ui, &format!("LumaCam {VERSION}"), |ui| match &st {
                U::Checking => spinner(ui, 14.0),
                U::Available(_) | U::Downloading(..) | U::Installed(_) => open_dialog = Btn::new("Подробнее", Kind::Primary).show(ui).clicked(),
                _ => check = Btn::new("Проверить обновления", Kind::Secondary).show(ui).clicked(),
            });
            match &st {
                U::UpToDate => status(ui, OK, "У вас последняя версия"),
                U::Available(r) => status(ui, ACCENT, &format!("Вышла версия {}", r.version)),
                U::Downloading(_, p) => status(ui, ACCENT, &format!("Скачиваю обновление: {:.0} %", p * 100.0)),
                U::Installed(r) => status(ui, OK, &format!("Версия {} установлена, нужен перезапуск", r.version)),
                U::Failed(e, _) => notice(ui, DANGER, icon::WARNING_CIRCLE, e),
                U::Idle | U::Checking => {}
            }
            toggle_row(ui, "Проверять обновления", "Дважды в сутки спрашивает у GitHub номер последней версии. Без вашего нажатия ничего не скачивается", auto);
            separator(ui);
            ui.horizontal(|ui| {
                if Btn::new("Открыть на GitHub", Kind::Ghost).tip(REPO_URL).show(ui).clicked() {
                    open_page(REPO_URL);
                }
                if Btn::new("Сообщить о проблеме", Kind::Ghost).tip("Откроется GitHub. Журнал ниже поможет описать, что случилось").show(ui).clicked() {
                    open_page(&format!("{REPO_URL}/issues/new"));
                }
            });
        });
        if check {
            self.upd.check(false);
        }
        if open_dialog {
            self.dialog = Some(super::Dialog::Update);
        }

        let logs = self.engine.logs();
        card(ui, icon::STACK, "Журнал", |ui| {
            if logs.is_empty() {
                hint(ui, "Пока пусто.");
            }
            ui.spacing_mut().item_spacing.y = 4.0;
            for (t, m) in logs.iter().rev().take(40) {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(RichText::new(t).size(12.0).color(TEXT_FAINT));
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.add(egui::Label::new(RichText::new(m).size(12.0).color(TEXT_DIM)).wrap());
                    });
                });
            }
        });
    }
}

// ───────────────────────────────────────────────────────────── наборы для лица
struct FacePreset {
    name: &'static str,
    about: &'static str,
    /// гладкость, тон, сияние, круги, глаза, зубы, овал, размер глаз, нос, помада, румяна
    v: [i32; 11],
    lips: &'static str,
}

const FACE_PRESETS: &[FacePreset] = &[
    FacePreset { name: "Без эффектов", about: "Лицо как есть", v: [0; 11], lips: "" },
    FacePreset { name: "Естественно", about: "Чуть ровнее кожа и свежее взгляд", v: [35, 25, 10, 35, 15, 15, 0, 0, 0, 0, 0], lips: "" },
    FacePreset { name: "Гладкая кожа", about: "Заметно ровная кожа без макияжа", v: [70, 50, 20, 55, 20, 20, 0, 0, 0, 0, 0], lips: "" },
    FacePreset { name: "Лёгкий макияж", about: "Нежная помада и румяна", v: [50, 40, 15, 50, 25, 25, 10, 10, 0, 40, 35], lips: "#c86b72" },
    FacePreset { name: "Вечерний", about: "Яркие губы и выразительные глаза", v: [60, 45, 20, 55, 40, 30, 18, 18, 12, 70, 45], lips: "#a81e30" },
];

const LIP_COLORS: &[(&str, &str)] =
    &[("Коралл", "#d9655b"), ("Роза", "#c86b72"), ("Ягода", "#c2474f"), ("Красный", "#a81e30"), ("Вино", "#7a2438"), ("Нюд", "#b57a6a")];
const BLUSH_COLORS: &[(&str, &str)] = &[("Персик", "#e58f6c"), ("Коралл", "#e0746c"), ("Розовый", "#dd7f93"), ("Терракота", "#c26a4e")];

impl FacePreset {
    fn fields(s: &mut Settings) -> [&mut i32; 11] {
        [
            &mut s.skin_smooth, &mut s.face_tone, &mut s.face_glow, &mut s.face_under_eyes, &mut s.face_eyes, &mut s.face_teeth,
            &mut s.face_slim, &mut s.face_eye_size, &mut s.face_nose, &mut s.face_lips, &mut s.face_blush,
        ]
    }
    fn matches(&self, s: &mut Settings) -> bool {
        let same = Self::fields(s).iter().zip(self.v).all(|(a, b)| **a == b);
        same && (self.lips.is_empty() || s.face_lips_color.eq_ignore_ascii_case(self.lips))
    }
    fn apply(&self, s: &mut Settings) {
        for (a, b) in Self::fields(s).into_iter().zip(self.v) {
            *a = b;
        }
        if !self.lips.is_empty() {
            s.face_lips_color = self.lips.into();
        }
    }
}

fn colors(ui: &mut Ui, value: &mut String, list: &[(&str, &str)]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (name, hex) in list {
            if swatch(ui, hex, value.eq_ignore_ascii_case(hex), name).clicked() {
                *value = hex.to_string();
            }
        }
    });
}
