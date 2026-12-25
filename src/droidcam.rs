//! Клиент DroidCam: приём видео с телефона и управление его камерой.
//!
//!   obs      GET /v5/video/<avc|jpg>/WxH/...   кадры: [pts BE64][len BE32][данные]
//!   classic  CMD /v3/video/jpg/WxH             кадры: [len LE32][jpeg]
//!   mjpeg    GET /video                        обычный multipart MJPEG
//!
//!   camo     приложение Camo на телефоне напрямую — протокол в camo.rs
//!
//! В режиме «auto» первые три пробуются по очереди, рабочий запоминается.

use parking_lot::{Condvar, Mutex};
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::camo::{self, kind};
use crate::decode::{self, H264Decoder};

const NO_PTS: u64 = u64::MAX;
const MAX_PACKET: usize = 16 * 1024 * 1024;
const CLIENT_TAG: &str = "251";
const OBS_TAG: &str = "31.0.0";
/// Сколько кадров ждут обработки. По Wi-Fi кадры приходят пачками (на настоящем айфоне —
/// до 5–6 разом после заминки сети), и очередь должна вместить пачку целиком.
const QUEUE: usize = 8;

pub enum Payload {
    Nv12 { data: Vec<u8>, full_range: bool, bt709: bool },
    Jpeg(Vec<u8>),
}

pub struct SrcFrame {
    pub seq: u64,
    pub w: u32,
    pub h: u32,
    /// время съёмки по часам телефона, мкс
    pub pts: Option<u64>,
    pub payload: Payload,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Idle,
    Connecting,
    Streaming,
    Error,
}

#[derive(Clone, Debug)]
pub struct Status {
    pub state: State,
    pub message: String,
    pub proto: String,
    pub codec: String,
    pub size: (u32, u32),
    pub fps: f32,
    pub kbps: f32,
    pub battery: Option<u8>,
    pub frames_total: u64,
    pub attempt: u32,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            state: State::Idle,
            message: String::new(),
            proto: String::new(),
            codec: String::new(),
            size: (0, 0),
            fps: 0.0,
            kbps: 0.0,
            battery: None,
            frames_total: 0,
            attempt: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConnCfg {
    /// wifi | usb | camo | camera
    pub transport: String,
    /// имя камеры компьютера (пусто — Camo) и желаемая частота
    pub camera: String,
    pub fps: f32,
    /// объектив телефона с Camo (пусто — тот, что предложит телефон)
    pub lens: String,
    pub host: String,
    pub port: u16,
    pub protocol: String,
    pub codec: String,
    pub size: (u32, u32),
    pub auto_reconnect: bool,
}

#[derive(Clone, Default)]
pub struct CamState {
    pub info: Map<String, Value>,
    pub version: u64,
    pub cameras: Vec<String>,
    /// постоянные имена тех же камер (только у Camo)
    pub camera_ids: Vec<String>,
}

impl CamState {
    pub fn num(&self, key: &str) -> Option<f64> {
        self.info.get(key).and_then(|v| v.as_f64())
    }
    pub fn flag(&self, key: &str) -> bool {
        match self.info.get(key) {
            Some(Value::Bool(b)) => *b,
            Some(v) => v.as_f64().map(|x| x != 0.0).unwrap_or(false),
            None => false,
        }
    }
}

enum SrcErr {
    Stop,
    /// протокол не подошёл или связь оборвалась
    Msg(String),
    /// телефон недоступен — перебирать протоколы бессмысленно
    Unreachable(String),
}

type Logger = Arc<dyn Fn(String) + Send + Sync>;

struct Inner {
    cfg: ConnCfg,
    stop: AtomicBool,
    frames: Mutex<VecDeque<Arc<SrcFrame>>>,
    cond: Condvar,
    seq: Arc<AtomicU64>,
    status: Mutex<Status>,
    rate: Mutex<(Option<Instant>, f64)>,
    cam: Mutex<CamState>,
    pending: Mutex<Vec<(String, String)>>,
    wake: (Mutex<bool>, Condvar),
    sock: Mutex<Option<TcpStream>>,
    good_proto: Mutex<Option<&'static str>>,
    zoom_level: Mutex<f64>,
    rest_ok: Mutex<Option<bool>>,
    /// Camo: камеры телефона и команды, которые ждут отправки
    lenses: Mutex<Vec<camo::Lens>>,
    /// объектив, который выбран сейчас: с ним же и переподключаемся
    lens: Mutex<String>,
    camo_out: Mutex<Vec<(u8, Value)>>,
    log: Logger,
}

/// Приём H.264: правка заголовка, цвет из потока, декодер и его задержка.
struct Avc {
    dec: H264Decoder,
    vui: Option<crate::sps::Vui>,
    frames: Vec<decode::Nv12>,
    lag_ms: Vec<f32>,
    empty_out: u32,
    burst_out: u32,
}

pub struct Source {
    log: Logger,
    seq: Arc<AtomicU64>,
    cur: Mutex<Option<Arc<Inner>>>,
}

impl Source {
    pub fn new(log: impl Fn(String) + Send + Sync + 'static) -> Self {
        Self { log: Arc::new(log), seq: Arc::new(AtomicU64::new(0)), cur: Mutex::new(None) }
    }

    pub fn connect(&self, cfg: ConnCfg) {
        // тот же телефон (сменили качество) — его камеры известны, пульт не должен пропадать
        let mut cam = match &*self.cur.lock() {
            Some(i) if i.cfg.transport == cfg.transport && i.cfg.host == cfg.host => i.cam.lock().clone(),
            _ => CamState::default(),
        };
        if cam.info.contains_key("led_on") {
            cam.info.insert("led_on".into(), false.into()); // камера запускается заново — вспышка гаснет
        }
        self.disconnect();
        let http = matches!(cfg.transport.as_str(), "wifi" | "usb");
        let lens = cfg.lens.clone();
        let inner = Arc::new(Inner {
            cfg,
            stop: AtomicBool::new(false),
            frames: Mutex::new(VecDeque::with_capacity(QUEUE + 1)),
            cond: Condvar::new(),
            seq: self.seq.clone(),
            status: Mutex::new(Status { state: State::Connecting, message: "Подключение…".into(), ..Default::default() }),
            rate: Mutex::new((None, 0.0)),
            cam: Mutex::new(cam),
            pending: Mutex::new(Vec::new()),
            wake: (Mutex::new(false), Condvar::new()),
            sock: Mutex::new(None),
            good_proto: Mutex::new(None),
            zoom_level: Mutex::new(1.0),
            rest_ok: Mutex::new(None),
            lenses: Mutex::new(Vec::new()),
            lens: Mutex::new(lens),
            camo_out: Mutex::new(Vec::new()),
            log: self.log.clone(),
        });
        *self.cur.lock() = Some(inner.clone());
        let a = inner.clone();
        let _ = std::thread::Builder::new().name("droidcam-source".into()).spawn(move || a.run());
        if http {
            let _ = std::thread::Builder::new().name("droidcam-remote".into()).spawn(move || inner.remote_loop());
        }
    }

    pub fn disconnect(&self) {
        if let Some(inner) = self.cur.lock().take() {
            inner.stop.store(true, Ordering::SeqCst);
            inner.close_sock();
            inner.wake_remote();
            inner.cond.notify_all();
        }
    }

    pub fn active(&self) -> bool {
        self.cur.lock().is_some()
    }

    pub fn status(&self) -> Status {
        match &*self.cur.lock() {
            Some(i) => i.status.lock().clone(),
            None => Status::default(),
        }
    }

    pub fn cam(&self) -> CamState {
        match &*self.cur.lock() {
            Some(i) => i.cam.lock().clone(),
            None => CamState::default(),
        }
    }

    pub fn cam_version(&self) -> u64 {
        match &*self.cur.lock() {
            Some(i) => i.cam.lock().version,
            None => 0,
        }
    }

    /// Следующий по порядку кадр новее `last_seq` (а не самый свежий): если обработка на миг
    /// запоздала, кадр не теряется — она догонит, очередь всего на 3 кадра.
    /// `min_gap = 2` — брать каждый второй кадр (60 → 30 к/с).
    pub fn wait_frame(&self, last_seq: u64, timeout: Duration, min_gap: u64) -> Option<Arc<SrcFrame>> {
        let inner = self.cur.lock().clone()?;
        let mut q = inner.frames.lock();
        let pick = |q: &VecDeque<Arc<SrcFrame>>| q.iter().find(|f| f.seq >= last_seq + min_gap).cloned();
        if let Some(f) = pick(&q) {
            return Some(f);
        }
        inner.cond.wait_for(&mut q, timeout);
        pick(&q)
    }

    /// Команды пульта: af, led, zoom_in, zoom_out, el_toggle, wb_lock, wb_auto,
    /// zoom / ev / mf / wb_k (со значением), focus_mode (0|1), camera (номер).
    pub fn control(&self, action: &str, value: Option<f64>) -> bool {
        let Some(inner) = self.cur.lock().clone() else { return false };
        inner.control(action, value)
    }

    pub fn remote_url(&self) -> String {
        match &*self.cur.lock() {
            Some(i) if i.cfg.transport == "wifi" && !i.cfg.host.is_empty() => format!("http://{}:{}", i.cfg.host, i.cfg.port),
            _ => String::new(),
        }
    }
}

impl Avc {
    fn new(w: u32, h: u32) -> Result<Self, String> {
        Ok(Self { dec: H264Decoder::new(w, h)?, vui: None, frames: Vec::new(), lag_ms: Vec::new(), empty_out: 0, burst_out: 0 })
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl Inner {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn log(&self, text: impl Into<String>) {
        (self.log)(text.into());
    }

    fn set_state(&self, state: State, message: impl Into<String>) {
        let mut s = self.status.lock();
        s.state = state;
        s.message = message.into();
    }

    fn close_sock(&self) {
        if let Some(s) = self.sock.lock().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    fn wake_remote(&self) {
        *self.wake.0.lock() = true;
        self.wake.1.notify_all();
    }

    /// Пауза, прерываемая остановкой. true — пора выходить.
    fn pause(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        while !self.stopped() {
            let now = Instant::now();
            if now >= end {
                return false;
            }
            std::thread::sleep((end - now).min(Duration::from_millis(50)));
        }
        true
    }

    // ---- сеть
    fn open(&self, timeout: Duration) -> Result<TcpStream, SrcErr> {
        let cfg = &self.cfg;
        if cfg.transport == "usb" {
            // по кабелю: туннель к порту DroidCam через службу Apple
            return crate::usbmux::connect(cfg.port, timeout).map_err(SrcErr::Unreachable);
        }
        if cfg.host.trim().is_empty() {
            return Err(SrcErr::Unreachable("Не указан IP-адрес телефона".into()));
        }
        let addr = (cfg.host.trim(), cfg.port)
            .to_socket_addrs()
            .ok()
            .and_then(|mut a| a.next())
            .ok_or_else(|| SrcErr::Unreachable(format!("Непонятный адрес «{}»", cfg.host)))?;
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                Ok(s)
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err(SrcErr::Unreachable(format!(
                "Телефон {}:{} не отвечает. Откройте DroidCam на телефоне и проверьте, что он в той же сети Wi-Fi.",
                cfg.host, cfg.port
            ))),
            Err(e) => Err(SrcErr::Unreachable(format!(
                "Не удалось подключиться к {}:{} — {}. Откройте DroidCam на телефоне.",
                cfg.host, cfg.port, e
            ))),
        }
    }

    fn open_stream(&self) -> Result<TcpStream, SrcErr> {
        let s = self.open(Duration::from_secs(4))?;
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        *self.sock.lock() = s.try_clone().ok();
        Ok(s)
    }

    fn read_exact(&self, sock: &mut TcpStream, buf: &mut [u8]) -> Result<(), SrcErr> {
        match sock.read_exact(buf) {
            Ok(()) => Ok(()),
            Err(_) if self.stopped() => Err(SrcErr::Stop),
            Err(e) => Err(SrcErr::Msg(match e.kind() {
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => "Телефон перестал присылать видео".into(),
                std::io::ErrorKind::UnexpectedEof => "Телефон закрыл соединение".into(),
                _ => "Соединение с телефоном разорвано".into(),
            })),
        }
    }

    // ---- главный цикл
    fn run(self: Arc<Self>) {
        decode::com_init();
        let mut attempt = 0u32;
        while !self.stopped() {
            attempt += 1;
            {
                let mut s = self.status.lock();
                s.state = State::Connecting;
                s.attempt = attempt;
                s.message = if attempt == 1 { "Подключение…".into() } else { format!("Переподключение, попытка {attempt}…") };
            }
            match self.session() {
                Err(SrcErr::Stop) => break,
                Err(SrcErr::Msg(m)) | Err(SrcErr::Unreachable(m)) => {
                    if self.stopped() {
                        break;
                    }
                    self.set_state(State::Error, m.clone());
                    self.log(format!("Ошибка: {m}"));
                }
                Ok(()) => {}
            }
            self.close_sock();
            self.frames.lock().clear();
            {
                let mut s = self.status.lock();
                s.fps = 0.0;
                s.kbps = 0.0;
            }
            *self.rate.lock() = (None, 0.0);
            if !self.cfg.auto_reconnect || self.pause(Duration::from_secs(2)) {
                break;
            }
        }
    }

    fn session(&self) -> Result<(), SrcErr> {
        if self.cfg.transport == "camera" {
            return self.stream_camera();
        }
        if self.cfg.transport == "camo" {
            let r = self.stream_camo();
            // список камер и выбранный объектив остаются: телефон вернётся с теми же
            let mut cam = self.cam.lock();
            cam.info.insert("led_on".into(), false.into());
            cam.version += 1;
            return r;
        }
        let good = *self.good_proto.lock();
        let order: Vec<&'static str> = match self.cfg.protocol.as_str() {
            "obs" => vec!["obs"],
            "classic" => vec!["classic"],
            "mjpeg" => vec!["mjpeg"],
            _ => {
                let mut o = vec!["obs", "classic", "mjpeg"];
                if let Some(g) = good {
                    o.retain(|p| *p != g);
                    o.insert(0, g); // при реконнекте — сразу рабочий
                }
                o
            }
        };
        let mut errors = Vec::new();
        for (i, proto) in order.iter().enumerate() {
            if self.stopped() {
                return Err(SrcErr::Stop);
            }
            if i > 0 && self.pause(Duration::from_millis(400)) {
                return Err(SrcErr::Stop); // дать приложению закрыть прошлую попытку
            }
            let r = match *proto {
                "obs" => self.stream_obs(),
                "classic" => self.stream_classic(),
                _ => self.stream_mjpeg(),
            };
            match r {
                Ok(()) => return Ok(()),
                Err(SrcErr::Stop) => return Err(SrcErr::Stop),
                Err(SrcErr::Unreachable(m)) => return Err(SrcErr::Unreachable(m)),
                Err(SrcErr::Msg(m)) => {
                    self.close_sock();
                    if good == Some(*proto) && self.status.lock().frames_total > 0 {
                        return Err(SrcErr::Msg(m)); // протокол рабочий, просто связь оборвалась
                    }
                    self.log(format!("Протокол {proto} не подошёл: {m}"));
                    errors.push(format!("{proto}: {m}"));
                }
            }
        }
        Err(SrcErr::Msg(format!(
            "Телефон не отдал видео. Проверьте, что DroidCam открыт и не занят другой программой (OBS, клиент DroidCam). {}",
            errors.join(" | ")
        )))
    }

    fn streaming(&self, proto: &'static str, codec: &str) {
        *self.good_proto.lock() = Some(proto);
        let size = {
            let mut s = self.status.lock();
            s.state = State::Streaming;
            s.message.clear();
            s.proto = proto.into();
            s.codec = codec.into();
            s.size
        };
        self.log(format!("Поток идёт: протокол {proto}, кодек {codec}, {}×{}", size.0, size.1));
        self.wake_remote();
    }

    fn publish(&self, w: u32, h: u32, pts: Option<u64>, payload: Payload, nbytes: usize) {
        let now = Instant::now();
        {
            let mut r = self.rate.lock();
            let dt = r.0.map(|t| (now - t).as_secs_f64()).unwrap_or(0.0);
            r.0 = Some(now);
            let mut s = self.status.lock();
            if dt > 0.0 && dt < 2.0 {
                // усредняем интервал, а не 1/интервал — иначе при джиттере FPS завышается
                r.1 = if r.1 > 0.0 { r.1 * 0.95 + dt * 0.05 } else { dt };
                s.fps = (1.0 / r.1) as f32;
                let inst = (nbytes as f64 * 8.0 / 1000.0 / dt) as f32;
                s.kbps = if s.kbps > 0.0 { s.kbps * 0.9 + inst * 0.1 } else { inst };
            }
            s.size = (w, h);
            s.frames_total += 1;
        }
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let frame = Arc::new(SrcFrame { seq, w, h, pts, payload });
        let mut q = self.frames.lock();
        if q.len() >= QUEUE {
            q.pop_front();
        }
        q.push_back(frame);
        self.cond.notify_all();
    }

    // ---- камера этого компьютера: Camo Studio, веб-камера
    fn stream_camera(&self) -> Result<(), SrcErr> {
        let cfg = &self.cfg;
        let mut cam = crate::webcam::Capture::open(&cfg.camera, cfg.size, cfg.fps).map_err(SrcErr::Msg)?;
        self.log(format!("Камера «{}»: {}×{}, {:.0} к/с, {}", cam.name, cam.size.0, cam.size.1, cam.fps, cam.format));
        let (name, format) = (cam.name.clone(), cam.format);
        let mut started = false;
        let mut quiet = Instant::now();
        while !self.stopped() {
            // короткое ожидание, чтобы «Отключиться» срабатывало сразу
            let Some(f) = cam.next(Duration::from_millis(200)).map_err(SrcErr::Msg)? else {
                if quiet.elapsed() > Duration::from_secs(6) {
                    return Err(SrcErr::Msg(if crate::webcam::is_camo(&name) {
                        "Камера Camo есть, но видео из неё не идёт. Откройте Camo Studio и подключите в ней телефон.".into()
                    } else {
                        format!("Камера «{name}» молчит: видео не приходит.")
                    }));
                }
                continue;
            };
            quiet = Instant::now();
            let n = f.data.len();
            self.publish(f.w, f.h, Some(f.pts), Payload::Nv12 { data: f.data, full_range: f.full_range, bt709: f.bt709 }, n);
            if !started {
                started = true;
                self.streaming("camera", format);
            }
        }
        Err(SrcErr::Stop)
    }

    /// Пакет H.264 (Annex-B) → кадры в очередь. true — хотя бы один кадр вышел.
    fn decode_avc(&self, a: &mut Avc, annexb: &[u8], pts: u64, len: usize) -> Result<bool, SrcErr> {
        let mut published = false;
        let mut frames = std::mem::take(&mut a.frames);
        frames.clear();
        // пометка «кадры по порядку»: без неё декодер Windows держит у себя пять кадров
        let annexb = match crate::sps::low_delay(annexb) {
            Some(patched) if std::env::var_os("LUMACAM_RAW_SPS").is_none() => std::borrow::Cow::Owned(patched),
            _ => std::borrow::Cow::Borrowed(annexb),
        };
        // диапазон и цветовую матрицу берём из самого потока: декодер Windows их
        // сообщает не всегда, а от них зависят контраст и оттенки
        if let Some(v) = crate::sps::find(&annexb) {
            if a.vui != Some(v) {
                self.log(format!(
                    "Видео с телефона: диапазон {}, матрица {}",
                    if v.full_range { "полный" } else { "ограниченный" },
                    match v.matrix {
                        Some(1) => "BT.709".to_string(),
                        Some(5) | Some(6) => "BT.601".to_string(),
                        Some(m) => format!("№{m}"),
                        None => "не указана".to_string(),
                    }
                ));
            }
            a.vui = Some(v);
        }
        a.dec.decode(&annexb, pts, &mut frames).map_err(SrcErr::Msg)?;
        // на сколько кадр на выходе декодера отстаёт от только что поданного пакета
        match frames.len() {
            0 => a.empty_out += 1,
            1 => {}
            _ => a.burst_out += 1,
        }
        if a.dec.fed <= 300 {
            for f in &frames {
                a.lag_ms.push(pts.saturating_sub(f.pts) as f32 / 1000.0);
            }
        }
        if a.dec.fed == 300 && !a.lag_ms.is_empty() {
            a.lag_ms.sort_by(|a, b| a.total_cmp(b));
            self.log(format!(
                "Декодер H.264: кадр выходит через {:.0} мс после своего пакета (худший {:.0} мс), пакетов без кадра {}, с пачкой {}",
                a.lag_ms[a.lag_ms.len() / 2],
                a.lag_ms[a.lag_ms.len() - 1],
                a.empty_out,
                a.burst_out
            ));
            a.lag_ms = Vec::new();
        }
        for f in frames.drain(..) {
            let p = if f.pts > 0 { f.pts } else { pts };
            let (full_range, bt709) = match a.vui {
                Some(v) => (
                    v.full_range,
                    match v.matrix {
                        Some(1) => true,
                        Some(5) | Some(6) => false,
                        _ => f.bt709,
                    },
                ),
                None => (f.full_range, f.bt709),
            };
            self.publish(f.w, f.h, Some(p), Payload::Nv12 { data: f.data, full_range, bt709 }, len);
            published = true;
        }
        a.frames = frames;
        Ok(published)
    }

    // ---- Camo на телефоне, напрямую
    fn stream_camo(&self) -> Result<(), SrcErr> {
        let book = camo::Book::load();
        if book.phones.is_empty() {
            return Err(SrcErr::Unreachable("Телефон с Camo ещё не подключён. Нажмите «Подключить по QR-коду» на вкладке «Камера».".into()));
        }
        let (phone, addr) = loop {
            if self.stopped() {
                return Err(SrcErr::Stop);
            }
            match camo::find(&book.phones, Duration::from_millis(1000)) {
                Some(f) => break f,
                None => self.set_state(State::Connecting, "Жду телефон. Откройте на нём Camo — LumaCam подключится сама."),
            }
        };
        self.set_state(State::Connecting, format!("Нашёлся {}. Подключаюсь…", phone.name));
        let mut link = camo::Link::open(&phone, addr, &book.my_id).map_err(SrcErr::Msg)?;
        let r = self.camo_session(&mut link, &phone);
        if !matches!(r, Err(SrcErr::Unreachable(_))) {
            link.bye(); // иначе телефон ещё несколько секунд считает камеру занятой
        }
        r
    }

    fn camo_session(&self, link: &mut camo::Link, phone: &camo::Phone) -> Result<(), SrcErr> {
        let (w, h) = self.cfg.size;
        let mut avc = Avc::new(w, h).map_err(|e| SrcErr::Msg(format!("Декодер H.264 недоступен: {e}")))?;
        let (mut informed, mut asked, mut started) = (None::<Instant>, false, false);
        let mut quiet = Instant::now();
        self.camo_out.lock().clear();
        let fps = self.cfg.fps.round().max(1.0) as u32;
        while !self.stopped() {
            for (kind, body) in std::mem::take(&mut *self.camo_out.lock()) {
                link.send(kind, &body).map_err(SrcErr::Msg)?;
            }
            // полное описание приходит следом за выбором версии; старым приложениям хватит и первого
            if !asked && informed.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
                asked = self.camo_start(link, fps)?;
            }
            if quiet.elapsed() > Duration::from_secs(8) {
                return Err(SrcErr::Msg(if started { "Телефон перестал присылать видео" } else { "Телефон подключился, но видео не идёт. Закройте на нём Camo и откройте снова." }.into()));
            }
            let Some(m) = link.next().map_err(|e| {
                SrcErr::Msg(if informed.is_none() {
                    format!("{e}. Если Camo занят другой программой (Camo Studio), закройте её; если нет — подключите телефон по QR-коду заново.")
                } else {
                    e
                })
            })?
            else {
                continue;
            };
            let json = || serde_json::from_slice::<Value>(&m.data).unwrap_or(Value::Null);
            match m.kind {
                kind::VIDEO => {
                    let Some((pts, annexb)) = camo::video(&m.data) else { continue };
                    quiet = Instant::now();
                    if self.decode_avc(&mut avc, &annexb, pts, m.data.len())? && !started {
                        started = true;
                        self.streaming("camo", "avc");
                    }
                }
                kind::HELLO_REPLY if json().get("success").and_then(|v| v.as_bool()) != Some(true) => {
                    return Err(SrcErr::Msg(format!("{} не узнал этот компьютер. Подключите телефон по QR-коду заново.", phone.name)));
                }
                kind::INFO => {
                    informed = Some(Instant::now());
                    self.camo_info(&json());
                    link.send(kind::VERSION, &camo::version_message()).map_err(SrcErr::Msg)?;
                    link.send(kind::READY, &Value::Null).map_err(SrcErr::Msg)?;
                }
                kind::INFO_FULL => {
                    self.camo_info(&json());
                    if !asked {
                        asked = self.camo_start(link, fps)?;
                    }
                }
                kind::INFO_CHANGE => self.camo_info(&json()),
                kind::BYE => return Err(SrcErr::Msg("Camo на телефоне закрыли или свернули".into())),
                _ => {}
            }
        }
        Err(SrcErr::Stop)
    }

    /// Батарея и список камер из описания телефона.
    fn camo_info(&self, info: &Value) {
        if let Some(b) = camo::battery(info) {
            self.status.lock().battery = Some(b);
        }
        let Some((list, best)) = camo::lenses(info) else { return };
        let mut cam = self.cam.lock();
        let ids: Vec<String> = list.iter().map(|l| l.id.clone()).collect();
        if cam.camera_ids != ids || !cam.info.contains_key("active") {
            // выбранный раньше объектив, если он у телефона есть, иначе тот, что предлагает телефон
            let at = |id: &str| ids.iter().position(|x| x == id);
            let active = at(&self.lens.lock()).or_else(|| at(&best)).unwrap_or(0);
            cam.info.insert("active".into(), active.into());
            cam.info.entry("led_on").or_insert(false.into());
            cam.cameras = list.iter().map(|l| l.name.clone()).collect();
            cam.camera_ids = ids;
            cam.version += 1;
        }
        *self.lenses.lock() = list;
    }

    /// Выбранный объектив и режим, который он умеет.
    fn camo_mode(&self, index: usize) -> Option<(String, (u32, u32), u32)> {
        let lenses = self.lenses.lock();
        let l = lenses.get(index)?;
        let (size, fps) = camo::choose(l, self.cfg.size, self.cfg.fps.round().max(1.0) as u32);
        Some((l.id.clone(), size, fps))
    }

    fn camo_start(&self, link: &mut camo::Link, want_fps: u32) -> Result<bool, SrcErr> {
        let active = self.cam.lock().num("active").unwrap_or(0.0) as usize;
        let Some((id, size, fps)) = self.camo_mode(active) else {
            return Err(SrcErr::Msg("Телефон не прислал список камер".into()));
        };
        if size != self.cfg.size || fps != want_fps {
            self.log(format!("Телефон не предлагает {}×{} и {want_fps} к/с для этого объектива — беру {}×{}, {fps} к/с", self.cfg.size.0, self.cfg.size.1, size.0, size.1));
        }
        link.send(kind::START, &camo::start_message(&id, size, fps)).map_err(SrcErr::Msg)?;
        Ok(true)
    }

    fn camo_control(&self, action: &str, value: Option<f64>) -> bool {
        let mut cam = self.cam.lock();
        let msg = match action {
            "camera" => {
                let i = value.unwrap_or(0.0).max(0.0) as usize;
                let Some((id, size, fps)) = self.camo_mode(i) else { return false };
                *self.lens.lock() = id.clone();
                cam.info.insert("active".into(), i.into());
                cam.info.insert("led_on".into(), false.into());
                camo::switch_message(&id, size, fps)
            }
            "led" => {
                let i = cam.num("active").unwrap_or(0.0) as usize;
                if !self.lenses.lock().get(i).is_some_and(|l| l.torch) {
                    return false;
                }
                let on = !cam.flag("led_on");
                cam.info.insert("led_on".into(), on.into());
                camo::torch_message(on)
            }
            _ => return false,
        };
        cam.version += 1;
        self.camo_out.lock().push((kind::SETTINGS_CHANGE, msg));
        true
    }

    // ---- протокол OBS-плагина
    fn stream_obs(&self) -> Result<(), SrcErr> {
        let cfg = &self.cfg;
        let (w, h) = cfg.size;
        let mut codec = if cfg.codec == "jpg" { "jpg" } else { "avc" };
        let mut decoder = None;
        if codec == "avc" {
            match Avc::new(w, h) {
                Ok(d) => decoder = Some(d),
                Err(e) => {
                    self.log(format!("Декодер H.264 недоступен ({e}) — прошу у телефона MJPEG"));
                    codec = "jpg";
                }
            }
        }
        let mut sock = self.open_stream()?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 9000 + 1000)
            .unwrap_or(1234);
        let req = format!(
            "GET /v5/video/{codec}/{w}x{h}/port/{}/os/win10.0.26100/obs/{OBS_TAG}/client/{CLIENT_TAG}/hdr/0/nonce/{nonce}/",
            cfg.port
        );
        sock.write_all(req.as_bytes()).map_err(|_| SrcErr::Msg("Соединение с телефоном разорвано".into()))?;
        let mut config: Vec<u8> = Vec::new();
        let mut started = false;
        let mut jpeg_size = (0u32, 0u32);

        loop {
            let mut header = [0u8; 12];
            self.read_exact(&mut sock, &mut header)?;
            if !started && (header.starts_with(b"HTTP") || header.starts_with(b"<htm") || header.starts_with(b"<!DO")) {
                return Err(SrcErr::Msg("приложение ответило HTTP-страницей".into()));
            }
            let pts = u64::from_be_bytes(header[0..8].try_into().unwrap());
            let len = u32::from_be_bytes(header[8..12].try_into().unwrap()) as usize;
            if len == 0 || len > MAX_PACKET {
                return Err(SrcErr::Msg("приложение отклонило запрос видео".into()));
            }
            let mut payload = vec![0u8; len];
            self.read_exact(&mut sock, &mut payload)?;
            if pts == NO_PTS {
                config = payload; // пакет конфигурации (SPS/PPS)
                continue;
            }
            let mut published = false;
            match decoder.as_mut() {
                None => {
                    if !started {
                        jpeg_size = decode::jpeg_size(&payload).ok_or_else(|| SrcErr::Msg("получены не JPEG-данные".into()))?;
                    }
                    self.publish(jpeg_size.0, jpeg_size.1, Some(pts), Payload::Jpeg(payload), len);
                    published = true;
                }
                Some(d) => {
                    let packet = if config.is_empty() {
                        payload
                    } else {
                        let mut p = std::mem::take(&mut config);
                        p.extend_from_slice(&payload);
                        p
                    };
                    published = self.decode_avc(d, &decode::to_annexb(&packet), pts, len)?;
                }
            }
            if published && !started {
                started = true;
                let _ = sock.set_read_timeout(Some(Duration::from_secs(8)));
                self.streaming("obs", codec);
            }
        }
    }

    // ---- классический протокол
    fn stream_classic(&self) -> Result<(), SrcErr> {
        let (w, h) = self.cfg.size;
        let mut sock = self.open_stream()?;
        sock.write_all(format!("CMD /v3/video/jpg/{w}x{h}").as_bytes())
            .map_err(|_| SrcErr::Msg("Соединение с телефоном разорвано".into()))?;
        let mut header = [0u8; 9];
        self.read_exact(&mut sock, &mut header)?;
        if header.starts_with(b"HTTP") || header.starts_with(b"<htm") || header.starts_with(b"<!DO") {
            return Err(SrcErr::Msg("приложение ответило HTTP-страницей".into()));
        }
        let sw = u16::from_be_bytes([header[0], header[1]]);
        let sh = u16::from_be_bytes([header[2], header[3]]);
        if sw == 0 || sw > 8192 || sh == 0 || sh > 8192 {
            return Err(SrcErr::Msg("некорректный заголовок потока".into()));
        }
        let mut started = false;
        let mut size = (0, 0);
        loop {
            let mut lb = [0u8; 4];
            self.read_exact(&mut sock, &mut lb)?;
            let len = u32::from_le_bytes(lb) as usize;
            if len == 0 || len > MAX_PACKET {
                return Err(SrcErr::Msg("некорректная длина кадра".into()));
            }
            let mut data = vec![0u8; len];
            self.read_exact(&mut sock, &mut data)?;
            if !started {
                size = decode::jpeg_size(&data).ok_or_else(|| SrcErr::Msg("получены не JPEG-данные".into()))?;
            }
            self.publish(size.0, size.1, None, Payload::Jpeg(data), len);
            if !started {
                started = true;
                let _ = sock.set_read_timeout(Some(Duration::from_secs(8)));
                self.streaming("classic", "jpg");
            }
        }
    }

    // ---- MJPEG по HTTP
    fn stream_mjpeg(&self) -> Result<(), SrcErr> {
        let cfg = &self.cfg;
        let mut sock = self.open_stream()?;
        let req = format!(
            "GET /video HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: LumaCam\r\nAccept: */*\r\nConnection: keep-alive\r\n\r\n",
            cfg.host, cfg.port
        );
        sock.write_all(req.as_bytes()).map_err(|_| SrcErr::Msg("Соединение с телефоном разорвано".into()))?;
        let mut buf: Vec<u8> = Vec::with_capacity(1 << 20);
        let mut chunk = vec![0u8; 65536];
        let mut started = false;
        let mut checked = false;
        let mut size = (0, 0);
        let find = |hay: &[u8], a: u8, b: u8, from: usize| -> Option<usize> {
            hay.get(from..)?.windows(2).position(|w| w[0] == a && w[1] == b).map(|p| p + from)
        };
        loop {
            let n = match sock.read(&mut chunk) {
                Ok(0) => return Err(SrcErr::Msg("Телефон закрыл соединение".into())),
                Ok(n) => n,
                Err(_) if self.stopped() => return Err(SrcErr::Stop),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
                    return Err(SrcErr::Msg("телефон не присылает MJPEG".into()))
                }
                Err(_) => return Err(SrcErr::Msg("Соединение с телефоном разорвано".into())),
            };
            buf.extend_from_slice(&chunk[..n]);
            if !checked && buf.len() >= 12 {
                checked = true;
                if buf.starts_with(b"HTTP/") && &buf[9..12] != b"200" {
                    return Err(SrcErr::Msg(format!("HTTP {}", String::from_utf8_lossy(&buf[9..12]))));
                }
            }
            loop {
                let Some(soi) = find(&buf, 0xFF, 0xD8, 0) else {
                    if buf.len() > 2 {
                        let keep = buf.len() - 1;
                        buf.drain(..keep);
                    }
                    break;
                };
                let Some(eoi) = find(&buf, 0xFF, 0xD9, soi + 2) else {
                    if soi > 0 {
                        buf.drain(..soi);
                    }
                    if buf.len() > MAX_PACKET {
                        return Err(SrcErr::Msg("слишком большой кадр".into()));
                    }
                    break;
                };
                let jpg = buf[soi..eoi + 2].to_vec();
                buf.drain(..eoi + 2);
                if !started {
                    match decode::jpeg_size(&jpg) {
                        Some(s) => size = s,
                        None => continue,
                    }
                }
                let len = jpg.len();
                self.publish(size.0, size.1, None, Payload::Jpeg(jpg), len);
                if !started {
                    started = true;
                    let _ = sock.set_read_timeout(Some(Duration::from_secs(8)));
                    self.streaming("mjpeg", "jpg");
                }
            }
        }
    }

    // ---- короткие HTTP-запросы (батарея, пульт)
    fn http(&self, method: &str, path: &str, timeout: Duration) -> Option<(u16, Vec<u8>)> {
        let mut sock = self.open(timeout).ok()?;
        let _ = sock.set_read_timeout(Some(timeout));
        let req = format!("{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n", self.cfg.host);
        sock.write_all(req.as_bytes()).ok()?;
        let mut data: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        while data.len() < 65536 {
            let n = match sock.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            data.extend_from_slice(&chunk[..n]);
            // телефон держит соединение открытым (keep-alive), поэтому конец ответа
            // определяем сами — по Content-Length
            let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
            if method != "GET" {
                break;
            }
            let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
            let cl = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok());
            if let Some(cl) = cl {
                if data.len() - end - 4 >= cl {
                    break;
                }
            }
        }
        let end = data.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = String::from_utf8_lossy(&data[..end]).into_owned();
        let status = head.split_whitespace().nth(1)?.parse::<u16>().ok()?;
        Some((status, data[end + 4..].to_vec()))
    }

    /// Фоновый опрос телефона: состояние камеры (раз в ~2 с) и батарея (раз в 30 с),
    /// плюс отправка накопившихся команд пульта — последнее значение каждого ползунка.
    fn remote_loop(self: Arc<Self>) {
        let mut next_info = Instant::now();
        let mut next_batt = Instant::now();
        while !self.stopped() {
            {
                let mut w = self.wake.0.lock();
                if !*w {
                    self.wake.1.wait_for(&mut w, Duration::from_millis(500));
                }
                *w = false;
            }
            if self.stopped() {
                break;
            }
            if self.status.lock().state != State::Streaming {
                let mut cam = self.cam.lock();
                if !cam.info.is_empty() {
                    cam.info.clear();
                    cam.version += 1;
                }
                continue;
            }
            let mut sent = false;
            loop {
                let next = {
                    let mut p = self.pending.lock();
                    if p.is_empty() { None } else { Some(p.remove(0)) }
                };
                let Some((action, path)) = next else { break };
                let status = self.http("PUT", &path, Duration::from_secs(2)).map(|r| r.0).unwrap_or(0);
                sent = true;
                let ok = (200..300).contains(&status);
                let mut rest = self.rest_ok.lock();
                if !ok && *rest != Some(false) {
                    if status == 0 {
                        self.log(format!("Команда «{action}» не дошла до телефона"));
                    } else {
                        self.log(format!(
                            "Телефон не принял команду «{action}» (HTTP {status}). Часть функций пульта есть не во всех версиях DroidCam."
                        ));
                    }
                }
                *rest = Some(ok);
            }
            let now = Instant::now();
            if sent {
                next_info = now + Duration::from_millis(250); // дать камере применить и перечитать
                continue;
            }
            if now >= next_info {
                next_info = now + Duration::from_secs(2);
                self.poll_info();
            }
            if now >= next_batt {
                next_batt = now + Duration::from_secs(30);
                if let Some((_, body)) = self.http("GET", "/battery", Duration::from_millis(2500)) {
                    let digits: String = String::from_utf8_lossy(&body).trim().chars().take(4).filter(|c| c.is_ascii_digit()).collect();
                    self.status.lock().battery = digits.parse::<u16>().ok().map(|v| v.min(100) as u8);
                }
            }
        }
    }

    fn poll_info(&self) {
        let info = match self.http("GET", "/v1/camera/info", Duration::from_millis(1500)) {
            Some((200, body)) => match serde_json::from_slice::<Value>(&body) {
                Ok(Value::Object(m)) => m,
                _ => Map::new(),
            },
            _ => Map::new(),
        };
        let need_list = !info.is_empty() && self.cam.lock().cameras.is_empty();
        let mut cameras = None;
        if need_list {
            if let Some((200, body)) = self.http("GET", "/v1/camera/camera_list", Duration::from_millis(1500)) {
                cameras = Some(
                    String::from_utf8_lossy(&body)
                        .lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .take(8)
                        .collect::<Vec<_>>(),
                );
            }
        }
        let mut cam = self.cam.lock();
        if let Some(c) = cameras {
            cam.cameras = c;
            cam.version += 1;
        }
        if cam.info != info {
            cam.info = info;
            cam.version += 1;
        }
    }

    fn control(&self, action: &str, value: Option<f64>) -> bool {
        let (state, proto) = {
            let s = self.status.lock();
            (s.state, s.proto.clone())
        };
        if state != State::Streaming || proto == "camera" {
            return false; // у камеры компьютера пульта нет
        }
        if proto == "camo" {
            return self.camo_control(action, value);
        }
        let cam = self.cam.lock().clone();
        if proto == "classic" && cam.info.is_empty() {
            // у старых версий приложения пульт идёт по тому же сокету, что и видео
            let code = match action {
                "el_off" => 1,
                "el_on" | "el_toggle" => 2,
                "zoom_in" => 6,
                "zoom_out" => 7,
                "af" => 8,
                "led" => 9,
                _ => return false,
            };
            if let Some(s) = self.sock.lock().as_mut() {
                return s.write_all(format!("CMD /v1/ctl?{code}").as_bytes()).is_ok();
            }
            return false;
        }
        let clamp = |v: f64, lo_key: &str, hi_key: &str, lo: f64, hi: f64| {
            let lo = cam.num(lo_key).unwrap_or(lo);
            let hi = cam.num(hi_key).unwrap_or(hi);
            v.max(lo).min(hi.max(lo))
        };
        let mut action = action.to_string();
        let mut value = value;
        if action == "zoom_in" || action == "zoom_out" {
            let cur = cam.num("zmValue").unwrap_or(*self.zoom_level.lock());
            value = Some(cur + if action == "zoom_in" { 0.5 } else { -0.5 });
            action = "zoom".into();
        }
        let v = value.unwrap_or(0.0);
        let path = match action.as_str() {
            "zoom" => {
                let z = clamp(v, "zmMin", "zmMax", 1.0, 10.0);
                *self.zoom_level.lock() = z;
                format!("/v3/camera/zoom/{z:.1}")
            }
            "ev" => format!("/v3/camera/ev/{:.1}", clamp(v, "evMin", "evMax", -8.0, 8.0)),
            "mf" => format!("/v3/camera/mf/{:.2}", clamp(v, "mfMin", "mfMax", 0.0, 1.0)),
            "wb_k" => format!("/v3/camera/wb/{:.0}", clamp(v, "wbMin", "wbMax", 2000.0, 8000.0)),
            "focus_mode" => format!("/v1/camera/autofocus_mode/{}", if v != 0.0 { 1 } else { 0 }),
            "camera" => format!("/v1/camera/active/{}", v as i64),
            "af" => "/v1/camera/autofocus".into(),
            "led" => "/v1/camera/torch_toggle".into(),
            "el_toggle" => "/v1/camera/el_toggle".into(),
            "wb_lock" => "/v1/camera/wbl_toggle".into(),
            "wb_auto" => "/v1/camera/wb_mode/0".into(),
            _ => return false,
        };
        {
            let mut p = self.pending.lock();
            p.retain(|(a, _)| *a != action); // для ползунков — только последнее значение
            p.push((action, path));
        }
        self.wake_remote();
        true
    }
}
