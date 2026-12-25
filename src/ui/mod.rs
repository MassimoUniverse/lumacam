//! Интерфейс LumaCam (egui). Раскладка:
//!
//!   верх   — логотип, состояние связи, профиль картинки
//!   центр  — предпросмотр; под ним то, что нужно каждый день: качество, кадры в секунду,
//!            фокус, фонарик, сравнение, снимок, запись
//!   справа — вкладки «Картинка / Камера / Кадр / Вывод»
//!   низ    — куда идёт видео и как себя чувствует обработка

pub mod theme;
pub mod widgets;

mod camo;
mod panels;
mod phone;
mod preview;

use crossbeam_channel::{unbounded, Receiver, Sender};
use egui::{Align, Color32, CornerRadius, Frame, Key, Layout, Margin, RichText, Stroke};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::discovery::{self, Found};
use crate::droidcam::{CamState, State, Status};
use crate::engine::{self, Cmd, Engine, Stats, ToastKind};
use crate::obs_link::{self, ObsInfo, ObsLink};
use crate::settings::{Settings, Store};
use crate::update::{self, Updater};
use crate::webcam;
use theme::*;
use widgets::*;

use egui_phosphor::regular as icon;

#[derive(Clone, Copy, PartialEq)]
pub enum Tab {
    Picture,
    Portrait,
    Camera,
    Frame,
    Output,
}

enum ObsMsg {
    Info(Result<ObsInfo, String>),
    Done(Result<String, String>),
}

#[derive(Default)]
struct ObsUi {
    info: Option<Result<ObsInfo, String>>,
    busy: bool,
    backup: bool,
    next_poll: Option<Instant>,
}

enum ToastAction {
    Reveal(String),
    Undo(Box<Settings>),
}

struct UiToast {
    text: String,
    kind: ToastKind,
    action: Option<ToastAction>,
    born: Instant,
}

enum Dialog {
    SaveProfile { name: String, focus: bool },
    DeleteProfile(String),
    Update,
    /// QR-код для Camo на телефоне
    Camo(crate::camo::Pairing),
}

/// Параметры запуска для проверки интерфейса без показа окна.
#[derive(Clone, Default)]
pub struct Shot {
    pub path: String,
    pub after: f64,
    pub tab: usize,
    pub scroll: f32,
    pub requested: bool,
    /// показать окно: обновления — available | downloading | installed | failed, QR-код — camo
    pub update: String,
}

pub struct App {
    engine: Engine,
    store: Arc<Store>,
    s: Settings,
    tab: Tab,
    /// предпросмотр: текстура, её размер и номер показанного кадра
    tex: Option<(egui::TextureHandle, (u32, u32), u64)>,
    preview_px: u32,
    toasts: Vec<UiToast>,
    host_edit: String,
    /// телефоны с Camo, подключённые по QR-коду
    pub(crate) camo_book: crate::camo::Book,
    /// камеры этого компьютера и состояние Camo Studio
    pub(crate) cams: Option<(Vec<webcam::Device>, webcam::Camo)>,
    cams_rx: Option<Receiver<(Vec<webcam::Device>, webcam::Camo)>>,
    cams_at: Option<Instant>,
    port_edit: String,
    relay_port_edit: String,
    discover_rx: Option<Receiver<Vec<Found>>>,
    found: Option<Vec<Found>>,
    obs_tx: Sender<ObsMsg>,
    obs_rx: Receiver<ObsMsg>,
    obs: ObsUi,
    pipette: bool,
    conn_key: String,
    reconnect_at: Option<Instant>,
    phone_edits: HashMap<&'static str, (f64, Instant)>,
    dialog: Option<Dialog>,
    last_save: Instant,
    shot: Option<Shot>,
    focused: Arc<AtomicBool>,
    started: Instant,
    scroll_to: Option<f32>,
    upd: Updater,
    /// проверять обновления в фоне (не в режиме снимков)
    upd_auto: bool,
    exe: std::path::PathBuf,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, store: Arc<Store>, shot: Option<Shot>, regular: bool, updated: bool) -> Result<Self, String> {
        theme::install(&cc.egui_ctx);
        let engine = Engine::start(store.clone())?;
        let focused = Arc::new(AtomicBool::new(true));
        let (ctx, f2) = (cc.egui_ctx.clone(), focused.clone());
        engine.set_repaint(move || {
            // окно не в фокусе (например, поверх игры) — предпросмотр обновляем реже
            if f2.load(Ordering::Relaxed) {
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        });
        let s = store.get();
        let (obs_tx, obs_rx) = unbounded();
        let tab = match shot.as_ref().map(|s| s.tab) {
            Some(1) => Tab::Camera,
            Some(2) => Tab::Frame,
            Some(3) => Tab::Output,
            Some(4) => Tab::Portrait,
            _ => Tab::Picture,
        };
        let mut upd = Updater::new();
        let mut dialog = None;
        if let Some(st) = shot.as_ref().and_then(|s| demo_update(&s.update)) {
            upd.force(st);
            dialog = Some(Dialog::Update);
        }
        let mut app = Self {
            upd,
            upd_auto: regular,
            // путь запоминаем до обновления: потом работающий файл называется уже иначе
            exe: std::env::current_exe().unwrap_or_default(),
            host_edit: s.host.clone(),
            camo_book: crate::camo::Book::load(),
            cams: None,
            cams_rx: None,
            cams_at: None,
            port_edit: s.port.to_string(),
            relay_port_edit: s.relay_port.to_string(),
            conn_key: engine::conn_key(&s),
            scroll_to: shot.as_ref().map(|s| s.scroll).filter(|v| *v > 0.0),
            engine,
            store,
            s,
            tab,
            tex: None,
            preview_px: 960,
            toasts: Vec::new(),
            discover_rx: None,
            found: None,
            obs_tx,
            obs_rx,
            obs: ObsUi { backup: obs_link::has_backup(), ..Default::default() },
            pipette: false,
            reconnect_at: None,
            phone_edits: HashMap::new(),
            dialog,
            last_save: Instant::now(),
            shot,
            focused,
            started: Instant::now(),
        };
        if app.s.connect_on_start && app.can_connect() {
            app.engine.connect();
        }
        if app.shot.as_ref().is_some_and(|s| s.update == "camo") {
            app.open_camo_pairing(&cc.egui_ctx);
        }
        if updated {
            app.toast(ToastKind::Ok, format!("LumaCam обновлена до версии {}", update::VERSION), None);
        }
        Ok(app)
    }

    fn toast(&mut self, kind: ToastKind, text: impl Into<String>, action: Option<ToastAction>) {
        self.toasts.push(UiToast { text: text.into(), kind, action, born: Instant::now() });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    /// Есть ли к чему подключаться: по кабелю адрес не нужен.
    pub(crate) fn can_connect(&self) -> bool {
        match self.s.transport.as_str() {
            "wifi" => !self.host_edit.trim().is_empty(),
            "camo" => !self.camo_book.phones.is_empty(),
            _ => true,
        }
    }

    fn connect(&mut self) {
        self.commit_address();
        self.store.set(self.s.clone());
        self.conn_key = engine::conn_key(&self.s);
        self.reconnect_at = None;
        self.engine.connect();
    }

    fn commit_address(&mut self) {
        self.s.host = self.host_edit.trim().to_string();
        if let Ok(p) = self.port_edit.trim().parse::<u16>() {
            if p > 0 {
                self.s.port = p;
            }
        }
        self.port_edit = self.s.port.to_string();
    }

    /// К чему подключаемся — для подписей.
    pub(crate) fn source_name(&self) -> String {
        match self.s.transport.as_str() {
            "usb" => "iPhone по USB".into(),
            "camera" => webcam::title(&self.s.camera).into(),
            "camo" => self.camo_book.phones.first().map_or("Camo".into(), |p| format!("Camo · {}", p.name)),
            _ => self.s.host.trim().to_string(),
        }
    }

    /// Список камер обновляется в фоне раз в две секунды, пока он нужен на экране.
    pub(crate) fn poll_cameras(&mut self) {
        if let Some(rx) = &self.cams_rx {
            if let Ok(v) = rx.try_recv() {
                self.cams = Some(v);
                self.cams_rx = None;
            }
        } else if self.cams_at.map(|t| t.elapsed().as_secs_f32() > 2.0).unwrap_or(true) {
            self.cams_at = Some(Instant::now());
            let (tx, rx) = unbounded();
            std::thread::spawn(move || {
                let list = webcam::list();
                let camo = webcam::camo(&list);
                let _ = tx.send((list, camo));
            });
            self.cams_rx = Some(rx);
        }
    }

    fn start_discovery(&mut self) {
        if self.discover_rx.is_some() {
            return;
        }
        let (tx, rx) = unbounded();
        let port = self.s.port;
        std::thread::spawn(move || {
            let _ = tx.send(discovery::discover(port));
        });
        self.discover_rx = Some(rx);
        self.found = None;
    }

    fn obs_run(&mut self, action: &'static str) {
        if self.obs.busy {
            return;
        }
        self.obs.busy = true;
        let tx = self.obs_tx.clone();
        let port = self.s.relay_port;
        std::thread::spawn(move || {
            let res = (|| -> Result<String, String> {
                let mut link = ObsLink::open()?;
                let msg = match action {
                    "attach" => {
                        let names = link.attach_droidcam(port)?;
                        if names.is_empty() {
                            return Err("В сценах OBS нет источника «DroidCam OBS»".into());
                        }
                        format!("OBS теперь берёт картинку у LumaCam: {}", names.join(", "))
                    }
                    "restore" => {
                        let names = link.restore_droidcam()?;
                        if names.is_empty() {
                            "Возвращать нечего — источники уже в исходном состоянии".to_string()
                        } else {
                            format!("Источник снова подключён к телефону: {}", names.join(", "))
                        }
                    }
                    "vcam" => format!("Камера LumaCam добавлена в сцену «{}»", link.add_vcam_input()?),
                    _ => String::new(),
                };
                let _ = tx.send(ObsMsg::Info(link.info()));
                Ok(msg)
            })();
            let _ = tx.send(ObsMsg::Done(res));
        });
    }

    fn obs_poll(&mut self) {
        if self.obs.busy || !obs_link::installed() {
            return;
        }
        let now = Instant::now();
        if self.obs.next_poll.map(|t| now < t).unwrap_or(false) {
            return;
        }
        self.obs.next_poll = Some(now + Duration::from_secs(5));
        let tx = self.obs_tx.clone();
        std::thread::spawn(move || {
            let r = ObsLink::open().and_then(|mut l| l.info());
            let _ = tx.send(ObsMsg::Info(r));
        });
    }

    fn pull_async(&mut self) {
        if self.upd_auto && self.s.check_updates {
            self.upd.tick(self.started.elapsed());
        }
        if let Some(rx) = &self.discover_rx {
            if let Ok(list) = rx.try_recv() {
                self.discover_rx = None;
                if list.is_empty() {
                    self.toast(ToastKind::Info, "Телефон не найден. Откройте DroidCam и проверьте, что телефон в той же сети Wi-Fi", None);
                } else if list.len() == 1 && self.s.host.trim().is_empty() {
                    self.host_edit = list[0].host.clone();
                    self.port_edit = list[0].port.to_string();
                    self.toast(ToastKind::Ok, format!("Найден телефон {}", list[0].host), None);
                    self.connect();
                }
                self.found = Some(list);
            }
        }
        while let Ok(m) = self.obs_rx.try_recv() {
            match m {
                ObsMsg::Info(i) => self.obs.info = Some(i),
                ObsMsg::Done(r) => {
                    self.obs.busy = false;
                    self.obs.backup = obs_link::has_backup();
                    match r {
                        Ok(m) if !m.is_empty() => {
                            self.engine.log(m.clone());
                            self.toast(ToastKind::Ok, m, None);
                        }
                        Ok(_) => {}
                        Err(e) => {
                            self.engine.log(format!("OBS: {e}"));
                            self.toast(ToastKind::Error, e, None);
                        }
                    }
                }
            }
        }
        for t in self.engine.take_toasts() {
            let action = t.path.map(ToastAction::Reveal);
            self.toast(t.kind, t.text, action);
        }
    }

    /// Забрать у обработки свежий кадр предпросмотра и положить его в текстуру окна.
    fn sync_preview(&mut self, ctx: &egui::Context, live: bool) {
        self.engine.ui_heartbeat(self.focused.load(Ordering::Relaxed), self.preview_px);
        if !live {
            self.tex = None;
            return;
        }
        let seq = self.tex.as_ref().map(|t| t.2).unwrap_or(u64::MAX);
        let Some(f) = self.engine.preview_newer(seq) else { return };
        let image = egui::ColorImage::from_rgba_premultiplied([f.w as usize, f.h as usize], &f.rgba);
        match self.tex.as_mut() {
            Some((handle, size, shown)) => {
                handle.set(image, egui::TextureOptions::LINEAR);
                *size = (f.w, f.h);
                *shown = f.seq;
            }
            None => self.tex = Some((ctx.load_texture("preview", image, egui::TextureOptions::LINEAR), (f.w, f.h), f.seq)),
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context, st: &Status) {
        if ctx.wants_keyboard_input() || self.dialog.is_some() {
            return;
        }
        let (mods, pressed) = ctx.input(|i| {
            let keys = [Key::F, Key::S, Key::R, Key::C, Key::G, Key::H, Key::P, Key::Z, Key::M, Key::L, Key::Escape];
            (i.modifiers, keys.into_iter().filter(|k| i.key_pressed(*k)).collect::<Vec<_>>())
        });
        if mods.ctrl || mods.alt || mods.command {
            return;
        }
        let live = st.state == State::Streaming;
        for k in pressed {
            match k {
                Key::F if live && !matches!(self.s.transport.as_str(), "camera" | "camo") => {
                    self.engine.cmd(Cmd::TriggerAf);
                    self.toast(ToastKind::Info, "Навожу фокус", None);
                }
                Key::S if live => self.engine.cmd(Cmd::Snapshot),
                Key::R if live => self.engine.cmd(Cmd::ToggleRecord),
                Key::C => self.s.compare_split = !self.s.compare_split,
                Key::G => self.s.show_grid = !self.s.show_grid,
                Key::H => self.s.show_histogram = !self.s.show_histogram,
                Key::P => self.s.show_peaking = !self.s.show_peaking,
                Key::Z => self.s.show_zebra = !self.s.show_zebra,
                Key::M => self.s.mirror = !self.s.mirror,
                Key::L if live => {
                    self.engine.phone("led", None);
                }
                Key::Escape => self.pipette = false,
                _ => {}
            }
        }
    }

    /// Значение ползунка пульта: пока телефон не подтвердил — показываем то, что выставил человек.
    fn phone_value(&mut self, key: &'static str, from_phone: f64) -> f64 {
        match self.phone_edits.get(key) {
            Some((v, until)) if Instant::now() < *until => *v,
            Some(_) => {
                self.phone_edits.remove(key);
                from_phone
            }
            None => from_phone,
        }
    }

    fn phone_set(&mut self, key: &'static str, action: &str, value: f64) {
        self.phone_edits.insert(key, (value, Instant::now() + Duration::from_millis(1500)));
        self.engine.phone(action, Some(value));
    }

    // ───────────────────────────────────────────────────────────── верхняя полоса
    fn top_bar(&mut self, ctx: &egui::Context, st: &Status) {
        egui::TopBottomPanel::top("top")
            .exact_height(56.0)
            .frame(Frame::new().fill(PANEL).inner_margin(Margin::symmetric(16, 0)))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let (r, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
                    ui.painter().circle_stroke(r.center(), 8.5, Stroke::new(3.5_f32, ACCENT));
                    ui.painter().circle_filled(r.center(), 2.6, ACCENT);
                    ui.add_space(8.0);
                    ui.label(RichText::new("Luma").font(font_semibold(17.0)).color(ACCENT));
                    ui.label(RichText::new("Cam").font(font_semibold(17.0)).color(TEXT));
                    ui.add_space(18.0);
                    self.connection_pill(ui, st);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        self.profile_menu(ui);
                        self.update_pill(ui);
                    });
                });
            });
    }

    /// Есть новая версия — неяркая кнопка в верхней полосе. Ничего не всплывает и не мешает.
    fn update_pill(&mut self, ui: &mut egui::Ui) {
        let text = match self.upd.state() {
            update::State::Available(r) => format!("{}  Версия {}", icon::ARROW_CIRCLE_UP, r.version),
            update::State::Downloading(_, p) => format!("{}  Обновление {:.0} %", icon::DOWNLOAD_SIMPLE, p * 100.0),
            update::State::Installed(_) => format!("{}  Перезапустить", icon::ARROW_CLOCKWISE),
            _ => return,
        };
        ui.add_space(8.0);
        if Btn::new(&text, Kind::Active).tip("Обновление LumaCam").pill().height(30.0).show(ui).clicked() {
            self.dialog = Some(Dialog::Update);
        }
    }

    /// Содержимое окна обновления. Возвращает true, если окно пора закрыть.
    fn update_dialog(&mut self, ui: &mut egui::Ui) -> bool {
        let mut close = false;
        let recording = self.engine.stats().recording.is_some();
        let st = self.upd.state();
        let (title, rel) = match &st {
            update::State::Available(r) => (format!("Вышла версия {}", r.version), Some(r)),
            update::State::Downloading(r, _) => (format!("Скачиваю версию {}", r.version), Some(r)),
            update::State::Installed(r) => (format!("Версия {} установлена", r.version), Some(r)),
            update::State::Failed(_, r) => ("Обновить не получилось".to_string(), r.as_ref()),
            _ => return true,
        };
        ui.label(RichText::new(title).font(font_semibold(17.0)));
        match &st {
            update::State::Failed(e, _) => notice(ui, DANGER, icon::WARNING_CIRCLE, e),
            update::State::Installed(_) if recording => notice(ui, ACCENT, icon::WARNING_CIRCLE, "Идёт запись. Остановите её, потом перезапускайте."),
            update::State::Installed(_) => hint(ui, "Заработает после перезапуска. Камера пропадёт на несколько секунд — если вы в эфире, перезапустите позже: новая версия включится сама при следующем запуске."),
            _ => hint(ui, &format!("Сейчас установлена {}. Настройки и профили сохранятся.", update::VERSION)),
        }
        if let update::State::Downloading(_, p) = &st {
            ui.add(egui::ProgressBar::new(*p).desired_height(8.0).fill(ACCENT));
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if let Some(r) = rel.filter(|r| !r.notes.is_empty() && !matches!(st, update::State::Failed(..))) {
            Frame::new().fill(FIELD).corner_radius(CornerRadius::same(R_MD)).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(&r.notes).size(13.0).color(TEXT_DIM)).wrap());
                });
            });
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            match &st {
                update::State::Available(r) | update::State::Failed(_, Some(r)) => {
                    let label = if matches!(st, update::State::Available(_)) { format!("Обновить ({} МБ)", r.size / 1_000_000) } else { "Повторить".into() };
                    if Btn::new(&label, Kind::Primary).show(ui).clicked() {
                        self.upd.install(r.clone());
                    }
                }
                update::State::Installed(_) => {
                    let go = ui.add_enabled_ui(!recording, |ui| Btn::new("Перезапустить", Kind::Primary).show(ui)).inner;
                    if go.clicked() && !recording {
                        self.store.set(self.s.clone());
                        self.store.save_if_dirty();
                        match update::restart(&self.exe) {
                            Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                            Err(e) => self.toast(ToastKind::Error, e, None),
                        }
                        close = true;
                    }
                }
                _ => {}
            }
            let later = if matches!(st, update::State::Downloading(..)) { "Скрыть" } else { "Позже" };
            if Btn::new(later, Kind::Ghost).show(ui).clicked() {
                close = true;
            }
            if let Some(r) = rel {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if Btn::new("На GitHub", Kind::Ghost).tip("Открыть страницу этой версии в браузере").show(ui).clicked() {
                        update::open_page(&r.page);
                    }
                });
            }
        });
        close
    }

    fn connection_pill(&mut self, ui: &mut egui::Ui, st: &Status) {
        let (color, text, detail) = match st.state {
            State::Streaming => (OK, "В эфире", self.source_name()),
            State::Connecting => (ACCENT, "Подключение", if st.attempt > 1 { format!("попытка {}", st.attempt) } else { self.source_name() }),
            State::Error => (DANGER, "Нет связи", "см. «Камера»".to_string()),
            State::Idle => (TEXT_FAINT, "Не подключено", String::new()),
        };
        let resp = Frame::new()
            .fill(FIELD)
            .corner_radius(CornerRadius::same(15))
            .inner_margin(Margin::symmetric(12, 0))
            .show(ui, |ui| {
                ui.set_height(30.0);
                ui.spacing_mut().item_spacing.x = 7.0;
                if st.state == State::Connecting {
                    spinner(ui, 12.0);
                } else {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 30.0), egui::Sense::hover());
                    ui.painter().circle_filled(r.center(), 4.0, color);
                }
                ui.label(RichText::new(text).font(font_medium(13.0)).color(TEXT));
                if !detail.is_empty() {
                    ui.label(RichText::new(detail).size(13.0).color(TEXT_FAINT));
                }
            })
            .response
            .interact(egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Открыть настройки подключения");
        if resp.clicked() {
            self.tab = Tab::Camera;
        }
    }

    fn profile_menu(&mut self, ui: &mut egui::Ui) {
        let modified = self.store.profile_modified();
        let profiles = self.store.profile_names();
        let is_user = profiles.iter().any(|(n, _, builtin)| *n == self.s.profile && !*builtin);
        if is_user {
            if icon_btn(ui, icon::TRASH, "Удалить этот профиль", false).clicked() {
                self.dialog = Some(Dialog::DeleteProfile(self.s.profile.clone()));
            }
        }
        if icon_btn(ui, icon::FLOPPY_DISK, "Сохранить текущую картинку как профиль", false).clicked() {
            let name = if is_user { self.s.profile.clone() } else { String::new() };
            self.dialog = Some(Dialog::SaveProfile { name, focus: true });
        }
        let title = format!("{}{}", self.s.profile, if modified { "  •" } else { "" });
        let mut pick: Option<String> = None;
        egui::ComboBox::from_id_salt("profile")
            .selected_text(RichText::new(title).font(font_medium(14.0)))
            .width(200.0)
            .show_ui(ui, |ui| {
                ui.set_min_width(260.0);
                for (name, desc, _) in &profiles {
                    let selected = *name == self.s.profile;
                    let r = ui.selectable_label(selected, RichText::new(name).font(font_medium(14.0)));
                    if r.on_hover_text(desc).clicked() {
                        pick = Some(name.clone());
                    }
                }
            })
            .response
            .on_hover_text(if modified { "Профиль картинки (изменён — можно сохранить)" } else { "Профиль картинки: готовый набор настроек" });
        ui.label(RichText::new("Профиль").size(13.0).color(TEXT_FAINT));
        if let Some(name) = pick {
            let before = self.s.clone();
            // сначала сохраняем то, что успели поменять в этом кадре
            self.store.set(self.s.clone());
            if self.store.apply_profile(&name) {
                self.s = self.store.get();
                self.toast(ToastKind::Ok, format!("Профиль «{name}» применён"), Some(ToastAction::Undo(Box::new(before))));
            }
        }
    }

    // ───────────────────────────────────────────────────────────── нижняя полоса
    fn status_bar(&mut self, ctx: &egui::Context, st: &Status, stats: &Stats) {
        egui::TopBottomPanel::bottom("status")
            .exact_height(32.0)
            .frame(Frame::new().fill(PANEL).inner_margin(Margin::symmetric(16, 0)))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 18.0;
                    let live = st.state == State::Streaming;
                    let (c, t) = if !self.s.vcam_enabled {
                        (TEXT_FAINT, "Камера для программ: выключена".to_string())
                    } else if !stats.vcam_error.is_empty() {
                        (DANGER, "Камера для программ: ошибка".to_string())
                    } else if stats.vcam_active && live {
                        (OK, "Камера для программ: работает".to_string())
                    } else {
                        (TEXT_FAINT, "Камера для программ: ждёт видео".to_string())
                    };
                    if self.bar_item(ui, c, &t).clicked() {
                        self.tab = Tab::Output;
                    }
                    let n = stats.relay_clients.len();
                    let (c, t) = if !self.s.relay_enabled {
                        (TEXT_FAINT, "OBS: режим телефона выключен".to_string())
                    } else if !stats.relay_error.is_empty() {
                        (DANGER, "OBS: порт занят".to_string())
                    } else if n > 0 {
                        (OK, format!("OBS: подключено клиентов — {n}"))
                    } else {
                        (TEXT_FAINT, "OBS: никто не подключён".to_string())
                    };
                    if self.bar_item(ui, c, &t).clicked() {
                        self.tab = Tab::Output;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        ui.label(RichText::new(short_gpu(&stats.gpu_name)).size(12.0).color(TEXT_FAINT));
                        if live {
                            ui.label(RichText::new(format!("ровность ±{:.1} мс", stats.jitter_ms)).size(12.0).color(TEXT_FAINT))
                                .on_hover_text("Разброс интервалов между кадрами на выходе. Меньше — плавнее");
                            ui.label(RichText::new(format!("обработка {:.1} мс", stats.frame_ms)).size(12.0).color(TEXT_FAINT))
                                .on_hover_text("Сколько времени занимает один кадр на видеокарте");
                        }
                    });
                });
            });
    }

    fn bar_item(&self, ui: &mut egui::Ui, color: Color32, text: &str) -> egui::Response {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 32.0), egui::Sense::hover());
            ui.painter().circle_filled(r.center(), 3.5, color);
            ui.label(RichText::new(text).size(12.0).color(TEXT_DIM));
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Открыть настройки вывода")
    }

    // ───────────────────────────────────────────────────────────── диалоги и плашки
    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.dialog.take() else { return };
        let mut keep = Some(dialog);
        let mut close = false;
        let frame = Frame::popup(&ctx.style()).inner_margin(Margin::same(20));
        let resp = egui::Modal::new(egui::Id::new("dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(match keep {
                Some(Dialog::Update) => 460.0,
                Some(Dialog::Camo(_)) => 560.0,
                _ => 360.0,
            });
            ui.spacing_mut().item_spacing.y = 12.0;
            match keep.as_mut().unwrap() {
                Dialog::SaveProfile { name, focus } => {
                    ui.label(RichText::new("Сохранить профиль").font(font_semibold(17.0)));
                    hint(ui, "В профиль попадут автоматика, свет, цвет, детали и образ. Подключение и вывод не сохраняются.");
                    let r = text_field(ui, name, "Название профиля", 336.0);
                    if *focus {
                        r.request_focus();
                        *focus = false;
                    }
                    let trimmed = name.trim().to_string();
                    let builtin = crate::settings::builtin_profiles().iter().any(|(n, _, _)| *n == trimmed);
                    if builtin {
                        ui.label(RichText::new("Это имя встроенного профиля — выберите другое").size(12.0).color(DANGER));
                    }
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let ok = !trimmed.is_empty() && !builtin;
                            let save = ui.add_enabled_ui(ok, |ui| Btn::new("Сохранить", Kind::Primary).show(ui)).inner;
                            if (save.clicked() || enter) && ok {
                                self.store.set(self.s.clone());
                                self.store.save_profile(&trimmed);
                                self.s = self.store.get();
                                self.toast(ToastKind::Ok, format!("Профиль «{trimmed}» сохранён"), None);
                                close = true;
                            }
                            if Btn::new("Отмена", Kind::Ghost).show(ui).clicked() {
                                close = true;
                            }
                        });
                    });
                }
                Dialog::Update => close = self.update_dialog(ui),
                Dialog::Camo(p) => close = self.camo_dialog(ui, p),
                Dialog::DeleteProfile(name) => {
                    ui.label(RichText::new(format!("Удалить профиль «{name}»?")).font(font_semibold(17.0)));
                    hint(ui, "Текущая картинка не изменится, пропадёт только сохранённый набор настроек.");
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if Btn::new("Удалить", Kind::Danger).show(ui).clicked() {
                                self.store.delete_profile(name);
                                self.s.profile = "Авто".into();
                                self.toast(ToastKind::Info, format!("Профиль «{name}» удалён"), None);
                                close = true;
                            }
                            if Btn::new("Отмена", Kind::Ghost).show(ui).clicked() {
                                close = true;
                            }
                        });
                    });
                }
            }
        });
        if close || resp.should_close() {
            keep = None;
        }
        self.dialog = keep;
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.toasts.retain(|t| {
            let life = match t.kind {
                ToastKind::Error => 8.0,
                _ if t.action.is_some() => 6.0,
                _ => 3.5,
            };
            (now - t.born).as_secs_f32() < life
        });
        if self.toasts.is_empty() {
            return;
        }
        let mut act: Option<usize> = None;
        let mut dismiss: Option<usize> = None;
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(egui::Align2::CENTER_BOTTOM, [-196.0, -52.0])
            .order(egui::Order::Foreground)
            .interactable(true)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                for (i, t) in self.toasts.iter().enumerate() {
                    let (color, ic) = match t.kind {
                        ToastKind::Ok => (OK, icon::CHECK_CIRCLE),
                        ToastKind::Info => (INFO, icon::INFO),
                        ToastKind::Error => (DANGER, icon::WARNING_CIRCLE),
                    };
                    Frame::new()
                        .fill(Color32::from_rgb(0x24, 0x28, 0x2E))
                        .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                        .corner_radius(CornerRadius::same(R_MD + 2))
                        .shadow(egui::Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(110) })
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(RichText::new(ic).size(17.0).color(color));
                                ui.add(egui::Label::new(RichText::new(&t.text).size(13.0).color(TEXT)).wrap_mode(egui::TextWrapMode::Extend));
                                match &t.action {
                                    Some(ToastAction::Reveal(_)) => {
                                        if Btn::new("Показать в папке", Kind::Secondary).height(26.0).show(ui).clicked() {
                                            act = Some(i);
                                        }
                                    }
                                    Some(ToastAction::Undo(_)) => {
                                        if Btn::new("Вернуть", Kind::Secondary).height(26.0).show(ui).clicked() {
                                            act = Some(i);
                                        }
                                    }
                                    None => {}
                                }
                                let x = ui
                                    .add(egui::Label::new(RichText::new(icon::X).size(13.0).color(TEXT_FAINT)).sense(egui::Sense::click()))
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_text("Закрыть");
                                if x.clicked() {
                                    dismiss = Some(i);
                                }
                            });
                        });
                }
            });
        if let Some(i) = act {
            let t = self.toasts.remove(i);
            match t.action {
                Some(ToastAction::Reveal(path)) => reveal(&path),
                Some(ToastAction::Undo(old)) => {
                    self.s = *old;
                    self.toast(ToastKind::Info, "Вернул как было", None);
                }
                None => {}
            }
        } else if let Some(i) = dismiss {
            self.toasts.remove(i);
        }
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

/// Состояния окна обновления для снимков интерфейса.
fn demo_update(kind: &str) -> Option<update::State> {
    let r = update::Release {
        version: "9.9.0".into(),
        notes: "Что нового\n•  Пример описания выпуска\n•  Вторая строка подлиннее, чтобы увидеть перенос на следующую строку".into(),
        page: update::REPO_URL.into(),
        url: String::new(),
        size: 41_500_000,
        sha256: String::new(),
    };
    Some(match kind {
        "available" => update::State::Available(r),
        "downloading" => update::State::Downloading(r, 0.42),
        "installed" => update::State::Installed(r),
        "failed" => update::State::Failed("Контрольная сумма файла не совпала — обновление не установлено".into(), Some(r)),
        _ => return None,
    })
}

fn short_gpu(name: &str) -> String {
    name.replace("NVIDIA GeForce ", "").replace("AMD Radeon ", "Radeon ").replace("Intel(R) ", "Intel ")
}

/// Показать файл в Проводнике.
pub fn reveal(path: &str) {
    let _ = std::process::Command::new("explorer").arg(format!("/select,{path}")).spawn();
}

pub fn open_folder(path: &str) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [BG.r() as f32 / 255.0, BG.g() as f32 / 255.0, BG.b() as f32 / 255.0, 1.0]
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // Всё, что интерфейс поставил в очередь видеокарты (текстуры, геометрию), отправляем сами.
        // Обычно это делает показ кадра, но у свёрнутого окна показа нет, и очередь росла без
        // конца: замер 9.12.2026 — свёрнутое окно прибавляло 156 МБ/с, за 7 минут набежало 11 ГБ.
        if let Some(rs) = frame.wgpu_render_state() {
            rs.queue.submit(std::iter::empty::<eframe::wgpu::CommandBuffer>());
            let _ = rs.device.poll(eframe::wgpu::Maintain::Poll);
        }
        // Свёрнутое окно ничего не рисует и предпросмотр не просит: обработка видео узнаёт об этом
        // по отсутствию «сердцебиения» и перестаёт готовить для окна картинку.
        if ctx.input(|i| i.viewport().minimized) == Some(true) {
            self.tex = None;
            self.pull_async();
            if self.last_save.elapsed() > Duration::from_secs(1) {
                self.last_save = Instant::now();
                self.store.save_if_dirty();
            }
            ctx.request_repaint_after(Duration::from_millis(500));
            return;
        }
        self.focused.store(ctx.input(|i| i.focused), Ordering::Relaxed);
        self.s = self.store.get();
        let before = self.s.clone();
        let st = self.engine.source.status();
        let stats = self.engine.stats();
        let cam = self.engine.source.cam();
        self.sync_preview(ctx, st.state == State::Streaming);
        self.pull_async();
        self.obs_poll();
        self.shortcuts(ctx, &st);

        self.top_bar(ctx, &st);
        self.status_bar(ctx, &st, &stats);
        self.side_panel(ctx, &st, &stats);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::same(16)))
            .show(ctx, |ui| self.center(ui, &st, &stats, &cam));
        self.dialogs(ctx);
        self.toasts_ui(ctx);

        if self.s != before {
            self.store.set(self.s.clone());
        }
        // смена качества, кодека или адреса на ходу — переподключаемся сами
        let key = engine::conn_key(&self.s);
        if key != self.conn_key {
            self.conn_key = key;
            if self.engine.source.active() {
                self.reconnect_at = Some(Instant::now() + Duration::from_millis(450));
            }
        }
        if let Some(t) = self.reconnect_at {
            if Instant::now() >= t {
                self.reconnect_at = None;
                self.engine.connect();
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        if self.last_save.elapsed() > Duration::from_secs(1) {
            self.last_save = Instant::now();
            self.store.save_if_dirty();
        }
        if st.state != State::Streaming {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        self.screenshot_mode(ctx);
    }

    fn on_exit(&mut self) {
        self.store.set(self.s.clone());
        self.store.save_if_dirty();
        self.engine.shutdown();
    }
}

impl App {
    /// Режим проверки: через N секунд снять окно в PNG и выйти.
    fn screenshot_mode(&mut self, ctx: &egui::Context) {
        let Some(shot) = self.shot.as_mut() else { return };
        ctx.request_repaint_after(Duration::from_millis(50));
        if !shot.requested && self.started.elapsed().as_secs_f64() >= shot.after {
            shot.requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = image {
            let (w, h) = (img.width() as u32, img.height() as u32);
            let rgba: Vec<u8> = img.pixels.iter().flat_map(|p| p.to_array()).collect();
            if let Ok(file) = std::fs::File::create(&shot.path) {
                let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                if let Ok(mut wr) = enc.write_header() {
                    let _ = wr.write_image_data(&rgba);
                }
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

// доступ к состоянию телефона для панелей
pub(crate) fn cam_has(cam: &CamState, key: &str) -> bool {
    cam.info.contains_key(key)
}
