//! Рабочий поток: телефон → видеокарта → выравнивание по времени → выходы.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::auto::{self, Auto};
use crate::decode;
use crate::droidcam::{ConnCfg, Payload, Source, State};
use crate::gpu::{self, FrameParams, Gpu, SrcImage, FOCUS_H, FOCUS_W};
use crate::mesh::{Roi, Shown, Tracker};
use crate::pacer::Pacer;
use crate::recorder::Recorder;
use crate::relay::{Relay, RelayFrame};
use crate::settings::{Settings, Store};
use crate::vcam::VCam;
use crate::vision::Vision;

pub enum Cmd {
    PickWb(f32, f32),
    TriggerAf,
    Snapshot,
    ResetAuto,
    ToggleRecord,
}

#[derive(Clone)]
pub struct Stats {
    pub fps_out: f32,
    pub gpu_ms: f32,
    /// время кадра на видеокарте за последние секунды: медиана, 95-й процентиль, максимум
    pub gpu_p50: f32,
    pub gpu_p95: f32,
    pub gpu_max: f32,
    /// сколько кадров телефона пришлось пропустить, потому что обработка не успела
    pub skipped: u64,
    /// лица в долях выходного кадра и время работы нейросетей, мс
    pub faces: Vec<[f32; 4]>,
    pub face_ms: f32,
    pub mask_ms: f32,
    /// точки лица: время счёта, мс, и ошибка
    pub mesh: (f32, String),
    pub vision_error: String,
    /// опоздания кадров (сеть + обработка), мс: медиана, 98-й процентиль, максимум
    pub late: [f32; 3],
    pub frame_ms: f32,
    pub jitter_ms: f32,
    pub pacer_ms: f32,
    pub info: auto::Info,
    pub hist: [[f32; 256]; 3],
    pub vcam_active: bool,
    pub vcam_error: String,
    pub relay_port: Option<u16>,
    pub relay_error: String,
    pub relay_clients: Vec<String>,
    pub out_size: (u32, u32),
    pub gpu_name: String,
    /// приоритет на видеокарте: 5 — реального времени, 4/3 — повышенный, 0 — отказано, −1 — не просили
    pub gpu_priority: i32,
    pub af_count: u32,
    pub recording: Option<(String, f32)>,
    pub frames_out: u64,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            fps_out: 0.0,
            gpu_ms: 0.0,
            gpu_p50: 0.0,
            gpu_p95: 0.0,
            gpu_max: 0.0,
            skipped: 0,
            faces: Vec::new(),
            face_ms: 0.0,
            mask_ms: 0.0,
            mesh: (0.0, String::new()),
            vision_error: String::new(),
            late: [0.0; 3],
            frame_ms: 0.0,
            jitter_ms: 0.0,
            pacer_ms: 0.0,
            info: auto::Info::default(),
            hist: [[0.0; 256]; 3],
            vcam_active: false,
            vcam_error: String::new(),
            relay_port: None,
            relay_error: String::new(),
            relay_clients: Vec::new(),
            out_size: (0, 0),
            gpu_name: String::new(),
            gpu_priority: -1,
            af_count: 0,
            recording: None,
            frames_out: 0,
        }
    }
}

/// Сообщение, которое интерфейс показывает всплывающей плашкой.
#[derive(Clone)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub path: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum ToastKind {
    Ok,
    Info,
    Error,
}

/// Уменьшенный кадр для окна программы.
pub struct PreviewFrame {
    pub seq: u64,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

struct OutFrame {
    vcam: Option<Vec<u8>>,
    relay: Option<(u32, u32, Vec<u8>)>,
    size: (u32, u32),
    fps: u32,
}

#[derive(Default)]
struct OutStatus {
    vcam_active: bool,
    vcam_error: String,
    fps_out: f32,
    jitter_ms: f32,
    frames: u64,
    recording: Option<(String, f32)>,
}

struct Shared {
    stop: AtomicBool,
    cmds: Mutex<Vec<Cmd>>,
    stats: Mutex<Stats>,
    out: Mutex<OutStatus>,
    log: Mutex<VecDeque<(String, String)>>,
    log_version: AtomicU64,
    toasts: Mutex<Vec<Toast>>,
    repaint: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    record_req: Mutex<Option<bool>>,
    /// что нужно потоку выдачи из настроек: (виртуальная камера включена, папка записей)
    sink_cfg: Mutex<(bool, String)>,
    preview: Mutex<Option<Arc<PreviewFrame>>>,
    /// когда окно последний раз рисовалось (мс от старта), в фокусе ли оно и какой ширины картинка
    ui_seen: AtomicU64,
    ui_focused: AtomicBool,
    ui_width: AtomicU32,
    epoch: Instant,
}

impl Shared {
    fn log(&self, text: String) {
        let mut l = self.log.lock();
        if l.len() >= 200 {
            l.pop_front();
        }
        l.push_back((clock(), text));
        self.log_version.fetch_add(1, Ordering::Relaxed);
    }
    fn toast(&self, kind: ToastKind, text: impl Into<String>, path: Option<String>) {
        self.toasts.lock().push(Toast { text: text.into(), kind, path });
        self.ping();
    }
    fn ping(&self) {
        if let Some(f) = self.repaint.lock().as_ref() {
            f();
        }
    }
}

fn clock() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

pub fn stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02}_{:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

pub struct Engine {
    pub store: Arc<Store>,
    pub source: Arc<Source>,
    pub relay: Arc<Relay>,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Engine {
    /// Обработка видео получает собственное устройство видеокарты: окно программы рисуется
    /// на другом, и его кадровая синхронизация никогда не задерживает кадры, идущие в OBS.
    pub fn start(store: Arc<Store>) -> Result<Self, String> {
        // Игра на переднем плане забирает видеокарту целиком; обычной и даже «высокой»
        // фоновой программе достаётся окно раз в ~33 мс. Замер под CS2 (96 % загрузки):
        // обычный и высокий приоритет — кадр 33 мс, 30 к/с; реального времени — 0.7 мс, 60 к/с.
        // Наша работа занимает около миллисекунды на кадр, игре это почти незаметно.
        let want = std::env::var("LUMACAM_PRIO").ok().and_then(|v| v.parse::<i32>().ok()).unwrap_or(if store.get().gpu_priority { 5 } else { 2 });
        let prio = if want <= 2 { -1 } else { gpu::raise_gpu_priority(want) };
        let dev = gpu::create_device()?;
        let gpu_name = dev.name.clone();
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            cmds: Mutex::new(Vec::new()),
            stats: Mutex::new(Stats { gpu_name, ..Default::default() }),
            out: Mutex::new(OutStatus::default()),
            log: Mutex::new(VecDeque::new()),
            log_version: AtomicU64::new(0),
            toasts: Mutex::new(Vec::new()),
            repaint: Mutex::new(None),
            record_req: Mutex::new(None),
            sink_cfg: Mutex::new((true, String::new())),
            preview: Mutex::new(None),
            ui_seen: AtomicU64::new(0),
            ui_focused: AtomicBool::new(false),
            ui_width: AtomicU32::new(0),
            epoch: Instant::now(),
        });
        shared.log(match prio {
            5 => "Приоритет на видеокарте: реального времени".to_string(),
            4 => "Приоритет на видеокарте: высокий".to_string(),
            3 => "Приоритет на видеокарте: выше обычного".to_string(),
            -1 => "Приоритет на видеокарте: обычный (выключен в настройках)".to_string(),
            _ => "Приоритет на видеокарте поднять не удалось — под игрой возможны пропуски кадров. Попробуйте запустить LumaCam от имени администратора".to_string(),
        });
        shared.stats.lock().gpu_priority = prio;
        let s1 = shared.clone();
        let source = Arc::new(Source::new(move |m| s1.log(m)));
        let s2 = shared.clone();
        let relay = Arc::new(Relay::new(move |m| s2.log(m)));
        let gpu = Gpu::new(dev.device, dev.queue);
        let (st, src, rl, sh) = (store.clone(), source.clone(), relay.clone(), shared.clone());
        let thread = std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || run(st, src, rl, sh, gpu))
            .ok();
        Ok(Self { store, source, relay, shared, thread })
    }

    /// Окно сообщает, что оно на экране: в фокусе ли и какой ширины (в пикселях) показывает картинку.
    /// Пока окно свёрнуто, предпросмотр не готовится вовсе.
    pub fn ui_heartbeat(&self, focused: bool, width_px: u32) {
        self.shared.ui_seen.store(self.shared.epoch.elapsed().as_millis() as u64 + 1, Ordering::Relaxed);
        self.shared.ui_focused.store(focused, Ordering::Relaxed);
        self.shared.ui_width.store(width_px, Ordering::Relaxed);
    }

    /// Кадр предпросмотра новее `seq`, если такой есть.
    pub fn preview_newer(&self, seq: u64) -> Option<Arc<PreviewFrame>> {
        self.shared.preview.lock().as_ref().filter(|p| p.seq != seq).cloned()
    }

    pub fn set_repaint(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.shared.repaint.lock() = Some(Arc::new(f));
    }

    pub fn connect(&self) {
        let s = self.store.get();
        self.source.connect(ConnCfg {
            transport: s.transport.clone(),
            camera: s.camera.clone(),
            lens: s.camo_lens.clone(),
            fps: s.out_fps.max(1) as f32,
            host: s.host.trim().to_string(),
            port: s.port,
            protocol: s.protocol.clone(),
            codec: s.codec.clone(),
            size: s.src_size(),
            auto_reconnect: s.auto_reconnect,
        });
        self.cmd(Cmd::ResetAuto);
    }

    pub fn disconnect(&self) {
        self.source.disconnect();
    }

    pub fn cmd(&self, c: Cmd) {
        self.shared.cmds.lock().push(c);
    }

    pub fn phone(&self, action: &str, value: Option<f64>) -> bool {
        self.source.control(action, value)
    }

    pub fn stats(&self) -> Stats {
        self.shared.stats.lock().clone()
    }

    pub fn log_version(&self) -> u64 {
        self.shared.log_version.load(Ordering::Relaxed)
    }

    pub fn logs(&self) -> Vec<(String, String)> {
        self.shared.log.lock().iter().cloned().collect()
    }

    pub fn log(&self, text: impl Into<String>) {
        self.shared.log(text.into());
    }

    pub fn take_toasts(&self) -> Vec<Toast> {
        std::mem::take(&mut *self.shared.toasts.lock())
    }

    pub fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.source.disconnect();
        self.relay.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn black_nv12(w: u32, h: u32, y: u8) -> Vec<u8> {
    let n = (w * h) as usize;
    let mut v = vec![y; n + n / 2];
    v[n..].fill(128);
    v
}

fn run(store: Arc<Store>, source: Arc<Source>, relay: Arc<Relay>, shared: Arc<Shared>, mut gpu: Gpu) {
    decode::com_init();
    let epoch = Instant::now();
    let mut auto = Auto::new();
    let mut settings = store.get();
    let mut settings_version = store.version();
    let mut lut_dirty = true;
    let mut last_seq = 0u64;
    let mut frame_no = 0u64;
    let mut last_stats_t = 0f64;
    let mut gpu_ms = 0f32;
    let mut frame_ms = 0f32;
    let mut was_streaming = false;
    let mut last_idle_emit = Instant::now();
    let mut ev = 0f32;
    let vision = Vision::start();
    let mut tracker = Tracker::start();
    let mut framer = auto::Framer::default();
    let mut faces_out: Vec<[f32; 4]> = Vec::new();
    let mut mask_seq = 0u64;
    let (mut last_det_t, mut last_seg_t, mut last_frame_t) = (-1.0f64, -1.0f64, 0.0f64);
    let mut vis_info = (0f32, 0f32, String::new());
    let mut samples: VecDeque<f32> = VecDeque::with_capacity(256);
    let mut skipped = 0u64;
    let mut cur_lut = [0u8; 1024];
    let mut hist_out = [[0f32; 256]; 3];

    // ---- выдача: отдельный поток, который выпускает кадры ровно по времени съёмки
    let (rl, sh) = (relay.clone(), shared.clone());
    let mut vcam: Option<VCam> = None;
    let mut vcam_retry = Instant::now();
    let mut last_emit: Option<Instant> = None;
    let mut dt_avg = 0f64;
    let mut dev_avg = 0f64;
    let mut recorder: Option<Recorder> = None;
    let pacer: Pacer<OutFrame> = Pacer::new(move |f: OutFrame, pts: Option<u64>| {
        let now = Instant::now();
        let ts_us = epoch.elapsed().as_micros() as u64;
        let req = {
            // запрос «начать запись» ждёт кадра с данными NV12
            let mut r = sh.record_req.lock();
            match *r {
                Some(true) if f.vcam.is_none() => None,
                _ => r.take(),
            }
        };
        if let Some(want) = req {
            if !want {
                if let Some(r) = recorder.take() {
                    sh.out.lock().recording = None;
                    let sh2 = sh.clone();
                    // файл дописывается в фоне, выдача кадров не ждёт
                    std::thread::spawn(move || {
                        let path = r.path.clone();
                        match r.finish() {
                            Ok(()) => {
                                sh2.log(format!("Запись сохранена: {path}"));
                                sh2.toast(ToastKind::Ok, "Запись сохранена", Some(path));
                            }
                            Err(e) => sh2.toast(ToastKind::Error, format!("Запись не сохранилась: {e}"), None),
                        }
                    });
                }
            } else if recorder.is_none() {
                if f.vcam.is_some() {
                    let dir = sh.sink_cfg.lock().1.clone();
                    match Recorder::start(&dir, f.size.0, f.size.1, f.fps) {
                        Ok(r) => {
                            sh.log(format!("Запись началась: {}", r.path));
                            recorder = Some(r);
                        }
                        Err(e) => sh.toast(ToastKind::Error, format!("Запись не началась: {e}"), None),
                    }
                }
            }
        }
        match &f.vcam {
            Some(nv) if f.fps > 0 => {
                if vcam.as_ref().map(|v| (v.w, v.h, v.fps) != (f.size.0, f.size.1, f.fps)).unwrap_or(false) {
                    vcam = None;
                }
                let want_vcam = sh.sink_cfg.lock().0;
                if !want_vcam {
                    if vcam.take().is_some() {
                        let mut o = sh.out.lock();
                        o.vcam_active = false;
                        o.vcam_error.clear();
                    }
                } else if vcam.is_none() && now >= vcam_retry {
                    match VCam::open(f.size.0, f.size.1, f.fps) {
                        Ok(v) => {
                            sh.log(format!("Виртуальная камера включена: {}×{}, {} к/с", v.w, v.h, v.fps));
                            vcam = Some(v);
                            let mut o = sh.out.lock();
                            o.vcam_active = true;
                            o.vcam_error.clear();
                        }
                        Err(e) => {
                            vcam_retry = now + Duration::from_secs(2);
                            let mut o = sh.out.lock();
                            if o.vcam_error != e {
                                sh.log(e.clone());
                            }
                            o.vcam_active = false;
                            o.vcam_error = e;
                        }
                    }
                }
                if let Some(v) = vcam.as_mut() {
                    v.write(nv, ts_us * 1000);
                }
                if let Some(r) = recorder.as_mut() {
                    if (r.w, r.h) == f.size {
                        if let Err(e) = r.write(nv, ts_us) {
                            sh.toast(ToastKind::Error, format!("Запись прервалась: {e}"), None);
                            recorder = None;
                            sh.out.lock().recording = None;
                        } else {
                            sh.out.lock().recording = Some((r.path.clone(), r.seconds()));
                        }
                    }
                }
            }
            _ => {
                if vcam.take().is_some() {
                    let mut o = sh.out.lock();
                    o.vcam_active = false;
                }
            }
        }
        if let Some((w, h, nv)) = f.relay {
            rl.push(RelayFrame::new(w, h, nv, pts.unwrap_or(ts_us)));
        }
        if pts.is_some() {
            if let Some(prev) = last_emit {
                let dt = (now - prev).as_secs_f64();
                if dt < 0.5 {
                    dt_avg = if dt_avg > 0.0 { dt_avg * 0.97 + dt * 0.03 } else { dt };
                    dev_avg = dev_avg * 0.97 + (dt - dt_avg).abs() * 0.03;
                }
            }
            last_emit = Some(now);
            let mut o = sh.out.lock();
            o.frames += 1;
            o.fps_out = if dt_avg > 0.0 { (1.0 / dt_avg) as f32 } else { 0.0 };
            o.jitter_ms = (dev_avg * 1000.0) as f32;
        } else {
            last_emit = None;
        }
    });

    let mut stats_tick = Instant::now();
    while !shared.stop.load(Ordering::SeqCst) {
        let loop_t = Instant::now();
        if store.version() != settings_version {
            settings_version = store.version();
            settings = store.get();
            lut_dirty = true;
        }
        let s = &settings;
        pacer.enabled.store(s.smooth_pacing, Ordering::Relaxed);
        {
            let mut c = shared.sink_cfg.lock();
            if c.0 != s.vcam_enabled || c.1 != s.record_dir {
                *c = (s.vcam_enabled, s.record_dir.clone());
            }
        }

        // «режим телефона»
        if s.relay_enabled {
            if relay.port() != Some(s.relay_port) && relay.error.lock().is_empty() {
                if relay.start(s.relay_port) {
                    shared.log(format!("Режим телефона слушает 127.0.0.1:{}", s.relay_port));
                } else {
                    shared.log(relay.error.lock().clone());
                }
            }
        } else if relay.port().is_some() {
            relay.stop();
            relay.error.lock().clear();
        }

        // команды интерфейса
        let cmds = std::mem::take(&mut *shared.cmds.lock());
        let mut snapshot = false;
        let now_s = epoch.elapsed().as_secs_f64();
        for c in cmds {
            match c {
                Cmd::PickWb(x, y) => {
                    auto.pick_wb(x, y);
                    lut_dirty = true;
                }
                Cmd::TriggerAf => {
                    auto.request_af(now_s);
                }
                Cmd::Snapshot => snapshot = true,
                Cmd::ResetAuto => {
                    auto.reset();
                    pacer.reset();
                    lut_dirty = true;
                }
                Cmd::ToggleRecord => {
                    let on = shared.out.lock().recording.is_some();
                    *shared.record_req.lock() = Some(!on);
                }
            }
        }

        let st = source.status();
        relay.set_battery(st.battery);
        let streaming = st.state == State::Streaming;
        if streaming != was_streaming {
            was_streaming = streaming;
            auto.reset();
            pacer.reset();
            lut_dirty = true;
            vision.reset();
            tracker.reset();
            framer.reset();
            faces_out.clear();
            gpu.set_mask(None);
            mask_seq = 0;
            if !streaming {
                last_seq = 0;
                *shared.preview.lock() = None;
            }
            shared.ping();
        }
        let (ow, oh) = s.out_size();

        if stats_tick.elapsed() > Duration::from_millis(100) || streaming {
            stats_tick = Instant::now();
            let o = shared.out.lock();
            let mut g = shared.stats.lock();
            g.fps_out = if streaming { o.fps_out } else { 0.0 };
            g.jitter_ms = o.jitter_ms;
            g.frames_out = o.frames;
            g.vcam_active = o.vcam_active;
            g.vcam_error = o.vcam_error.clone();
            g.recording = o.recording.clone();
            g.gpu_ms = gpu_ms;
            if samples.len() >= 8 {
                let mut v: Vec<f32> = samples.iter().copied().collect();
                v.sort_by(|a, b| a.total_cmp(b));
                g.gpu_p50 = v[v.len() / 2];
                g.gpu_p95 = v[(v.len() * 95 / 100).min(v.len() - 1)];
                g.gpu_max = v[v.len() - 1];
            }
            g.skipped = skipped;
            g.faces = if streaming { faces_out.clone() } else { Vec::new() };
            g.face_ms = vis_info.0;
            g.mask_ms = vis_info.1;
            g.vision_error = vis_info.2.clone();
            g.frame_ms = frame_ms;
            g.pacer_ms = pacer.delay_ms();
            g.late = pacer.lateness();
            g.relay_port = relay.port();
            g.relay_error = relay.error.lock().clone();
            g.relay_clients = relay.clients();
            g.out_size = (ow, oh);
            g.af_count = auto.af_count;
            g.info.ev = ev;
            g.info.wb_r = auto.wb[0];
            g.info.wb_b = auto.wb[2];
            g.info.focus = auto.focus_score();
            g.info.low_light = auto.low_light(s);
            g.info.gain = auto.ae_gain;
            g.info.bp = auto.bp;
            g.info.wp = auto.wp;
            let late = pacer.lateness();
            relay.set_status(format!(
                "{{\"streaming\":{},\"size\":\"{}x{}\",\"fps_in\":{:.1},\"fps_out\":{:.1},\"gpu_ms\":{:.2},\"skipped\":{},\"gain\":{:.3},\"black\":{:.3},\"white\":{:.3},\"ev\":{:.2},\"wb\":[{:.3},{:.3},{:.3}],\"faces\":{},\"low_light\":{},\"gpu_priority\":{},\"pacer_ms\":{:.1},\"late_ms\":[{:.1},{:.1},{:.1}],\"jitter_ms\":{:.1}}}",
                streaming, st.size.0, st.size.1, st.fps, g.fps_out, g.gpu_p50, g.skipped, auto.ae_gain, auto.bp, auto.wp, ev,
                auto.wb[0], auto.wb[1], auto.wb[2], g.faces.len(), g.info.low_light, g.gpu_priority,
                pacer.delay_ms(), late[0], late[1], late[2], g.jitter_ms
            ));
            g.hist = hist_out;
        }

        if !streaming {
            // нет сигнала — держим выходы живыми тёмным кадром, чтобы картинка не «замерзала»
            if last_idle_emit.elapsed() > Duration::from_millis(200) {
                last_idle_emit = Instant::now();
                let fps = s.out_fps.max(1);
                let need_nv = s.vcam_enabled || shared.out.lock().recording.is_some();
                pacer.submit(
                    OutFrame {
                        vcam: need_nv.then(|| black_nv12(ow, oh, 16)),
                        relay: relay.has_clients().then(|| {
                            let (w, h) = relay.wanted_size().unwrap_or((ow, oh));
                            (w, h, black_nv12(w, h, 0))
                        }),
                        size: (ow, oh),
                        fps,
                    },
                    None,
                );
            }
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }

        let out_fps = s.out_fps.max(1) as f32;
        let src_fps = if st.fps > 1.0 { st.fps } else { 60.0 };
        let step = (src_fps / out_fps).round().max(1.0) as u64;
        let Some(frame) = source.wait_frame(last_seq, Duration::from_millis(200), step) else { continue };
        if last_seq > 0 && frame.seq > last_seq + step {
            skipped += (frame.seq - last_seq - step) / step; // очередь телефона переполнилась — мы отстали
        }
        last_seq = frame.seq;
        frame_no += 1;
        let t_frame = Instant::now();

        let decoded;
        let img = match &frame.payload {
            Payload::Nv12 { data, full_range, bt709 } => {
                SrcImage::Nv12 { w: frame.w, h: frame.h, data, full_range: *full_range, bt709: *bt709 }
            }
            Payload::Jpeg(bytes) => match decode::decode_jpeg(bytes) {
                Some((w, h, px)) => {
                    decoded = px;
                    SrcImage::Rgba { w, h, data: &decoded }
                }
                None => continue,
            },
        };

        let now_s = epoch.elapsed().as_secs_f64();
        let stats_every = (out_fps / 20.0).round().max(1.0) as u64;
        let want_stats = frame_no % stats_every == 0 || frame_no <= 2;
        if lut_dirty {
            let lut = auto::build_lut(&auto.lut_params(s));
            ev = auto.ev_shift(&lut);
            gpu.set_lut(&lut);
            cur_lut = lut;
            lut_dirty = false;
        }
        // ---- лица и силуэт: нейросети считают в своём потоке, здесь берём последний результат
        let beauty = s.beauty_on();
        let need_faces = s.auto_frame || beauty || s.show_faces || (s.auto_exposure && s.ae_face_priority) || s.smart_af;
        let vs = vision.state();
        vis_info = (vs.face_ms, vs.mask_ms, vs.error.clone());
        let faces_live = need_faces && vs.error.is_empty();
        let bg_mode = match s.bg_mode.as_str() {
            "blur" => 1,
            "color" => 2,
            _ => 0,
        };
        if bg_mode == 0 {
            if mask_seq != 0 {
                gpu.set_mask(None);
                mask_seq = 0;
            }
        } else if vs.mask_seq != mask_seq {
            gpu.set_mask(vs.mask.as_ref().map(|m| m.as_slice()));
            mask_seq = vs.mask_seq;
        }
        let dt_frame = ((now_s - last_frame_t) as f32).clamp(0.001, 0.5);
        last_frame_t = now_s;
        let faces_src: &[[f32; 4]] = if faces_live { &vs.faces } else { &[] };
        let (geo, fo) = framer.update(img.size(), (ow, oh), s, faces_src, now_s, dt_frame, faces_live);
        faces_out = fo;
        let (iw, ih) = img.size();
        // ---- точки лица для эффектов: размер повёрнутого кадра, как у детектора
        let (rw, rh) = if s.rotate.rem_euclid(180) == 90 { (ih as f32, iw as f32) } else { (iw as f32, ih as f32) };
        let (shown, mesh_job) = if beauty && faces_live { tracker.update(faces_src, rw, rh, now_s, dt_frame) } else { (Vec::new(), None) };
        let (mesh_ms, mesh_error) = tracker.info();
        shared.stats.lock().mesh = (if beauty { mesh_ms } else { 0.0 }, mesh_error.clone());
        let portrait = (s.rotate.rem_euclid(180) == 90) != (ih > iw);
        let det = (need_faces && now_s - last_det_t >= 0.09).then(|| if portrait { (192, 320) } else { (320, 192) });
        if det.is_some() {
            last_det_t = now_s;
        }
        let seg = bg_mode != 0 && now_s - last_seg_t >= 0.06;
        if seg {
            last_seg_t = now_s;
        }
        let sp = auto::shader_params(&auto, s);
        let fstep = ((ow as f32 * 0.4 / FOCUS_W as f32).round()).max(1.0);
        let need_nv = s.vcam_enabled || shared.out.lock().recording.is_some() || shared.record_req.lock().is_some();
        let relay_size = relay.has_clients().then(|| relay.wanted_size().unwrap_or((ow, oh)));
        // предпросмотр: до 30 к/с, пока окно в фокусе, 8 к/с — когда оно на заднем плане,
        // и ничего — когда окно свёрнуто
        let ui_seen = shared.ui_seen.load(Ordering::Relaxed);
        let ui_age = (shared.epoch.elapsed().as_millis() as u64 + 1).saturating_sub(ui_seen);
        let preview = if ui_seen > 0 && ui_age < 600 {
            let rate = if shared.ui_focused.load(Ordering::Relaxed) { 30.0 } else { 8.0 };
            let every = (out_fps / rate).round().max(1.0) as u64;
            (frame_no % every == 0 || frame_no <= 2).then(|| {
                let want = shared.ui_width.load(Ordering::Relaxed).clamp(320, 1280); // больше окну не нужно, а кадр 1920 — это 8 МБ
                let w = ((want + 63) / 64 * 64).min((ow + 63) / 64 * 64);
                let h = ((w as f32 * oh as f32 / ow as f32 / 2.0).round() as u32 * 2).max(2);
                (w, h)
            })
        } else {
            None
        };
        let params = FrameParams {
            out: (ow, oh),
            crop: geo.crop,
            rot: geo.rot,
            dst: geo.dst,
            minify: geo.minify,
            denoise: sp.denoise,
            saturation: sp.saturation,
            vibrance: sp.vibrance,
            sharpen: sp.sharpen,
            vignette: sp.vignette,
            clarity: sp.clarity,
            want_stats,
            focus_origin: {
                // резкость меряем на лице, если оно есть, иначе в центре кадра
                let (cx, cy) = match faces_out.first() {
                    Some(f) => ((f[0] + f[2] * 0.5) * ow as f32, (f[1] + f[3] * 0.5) * oh as f32),
                    None => (ow as f32 * 0.5, oh as f32 * 0.5),
                };
                let (fw, fh) = (FOCUS_W as f32 * fstep, FOCUS_H as f32 * fstep);
                (
                    (cx - fw * 0.5).clamp(0.0, (ow as f32 - fw).max(0.0)),
                    (cy - fh * 0.5).clamp(0.0, (oh as f32 - fh).max(0.0)),
                )
            },
            focus_step: fstep,
            vcam: need_nv,
            relay: relay_size,
            preview,
            det,
            seg,
            bg_mode,
            bg_blur: s.bg_blur.clamp(0, 100) as f32 / 100.0,
            bg_color: parse_color(&s.bg_color),
            // запасной путь: точки лица не работают — сглаживаем по овалу из детектора
            skin: if faces_out.is_empty() || !s.beauty || mesh_error.is_empty() { 0.0 } else { s.skin_smooth.clamp(0, 100) as f32 / 100.0 },
            faces: [faces_out.first().copied().unwrap_or([0.0; 4]), faces_out.get(1).copied().unwrap_or([0.0; 4])],
            beauty: (!shown.is_empty()).then(|| beauty_params(s, &shown, &geo, (rw, rh), ow)),
            mesh: mesh_job.map(|(_, r)| {
                let (x, y) = (r.side / rw, r.side / rh);
                gpu::MeshCrop { c: [r.c[0] / rw, r.c[1] / rh], ax: [r.cos * x, r.sin * y], ay: [-r.sin * x, r.cos * y] }
            }),
            compare: s.compare_split,
            peaking: s.show_peaking,
            zebra: s.show_zebra,
            time: now_s as f32,
        };
        let mut out = gpu.process(&img, &params);
        if let Some((w, h, rgba)) = out.det.take() {
            vision.find_faces(w as usize, h as usize, rgba, now_s);
        }
        if let (Some(rgba), Some((id, roi))) = (out.mesh.take(), mesh_job) {
            tracker.submit(id, roi, rgba, now_s);
        }
        if let Some(rgba) = out.seg.take() {
            vision.find_mask(rgba);
        }
        if let Some((w, h, rgba)) = out.preview.take() {
            *shared.preview.lock() = Some(Arc::new(PreviewFrame { seq: frame_no, w, h, rgba }));
            shared.ping();
        }
        gpu_ms = if gpu_ms > 0.0 { gpu_ms * 0.92 + out.gpu_ms * 0.08 } else { out.gpu_ms };
        if samples.len() >= 240 {
            samples.pop_front();
        }
        samples.push_back(out.gpu_ms);

        if let Some(stats) = &out.stats {
            let dt = ((now_s - last_stats_t) as f32).clamp(0.001, 0.5);
            last_stats_t = now_s;
            auto.update(&stats.rgba, &stats.focus, s, now_s, dt, &faces_out, faces_live);
            lut_dirty = true;
            // гистограмма того, что уходит на выход: входная, пропущенная через таблицу цвета
            hist_out = [[0f32; 256]; 3];
            for c in 0..3 {
                for i in 0..256 {
                    hist_out[c][cur_lut[i * 4 + c] as usize] += auto.hist_rgb[c][i];
                }
            }
            if auto.af_request {
                auto.af_request = false;
                // в ручном фокусе телефон не трогаем
                if source.cam().num("focusMode") != Some(2.0) && source.control("af", None) {
                    shared.log("Автофокус: телефон перефокусируется".into());
                }
            }
        }
        if snapshot {
            save_snapshot(&gpu, &s.record_dir, &shared);
        }
        pacer.submit(OutFrame { vcam: out.vcam, relay: out.relay, size: (ow, oh), fps: s.out_fps.max(1) }, frame.pts);
        let ms = t_frame.elapsed().as_secs_f32() * 1000.0;
        frame_ms = if frame_ms > 0.0 { frame_ms * 0.92 + ms * 0.08 } else { ms };
        let _ = loop_t;
    }
}

fn save_snapshot(gpu: &Gpu, dir: &str, shared: &Arc<Shared>) {
    let Some((w, h, rgba)) = gpu.read_out() else {
        shared.toast(ToastKind::Error, "Снимок не получился: нет кадра", None);
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let path = dir.join(format!("LumaCam_{}.png", stamp()));
    // для проверки автоматики: рядом кладём тот же кадр до коррекции
    let before = std::env::var_os("LUMACAM_DUMP_BASE").and_then(|_| gpu.read_base());
    if let Some((bw, bh, px)) = before {
        let p2 = dir.join(format!("LumaCam_{}_before.png", stamp()));
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(file) = std::fs::File::create(&p2) {
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), bw, bh);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            if let Ok(mut wr) = enc.write_header() {
                let _ = wr.write_image_data(&px);
            }
        }
    }
    let shared = shared.clone();
    let _ = std::thread::Builder::new().name("snapshot".into()).spawn(move || {
        let res = (|| -> Result<(), String> {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            let mut wr = enc.write_header().map_err(|e| e.to_string())?;
            wr.write_image_data(&rgba).map_err(|e| e.to_string())?;
            Ok(())
        })();
        let p = path.to_string_lossy().into_owned();
        match res {
            Ok(()) => {
                shared.log(format!("Снимок сохранён: {p}"));
                shared.toast(ToastKind::Ok, "Снимок сохранён", Some(p));
            }
            Err(e) => shared.toast(ToastKind::Error, format!("Снимок не сохранился: {e}"), None),
        }
    });
}

/// Настройки и найденные лица → то, что понимает шейдер.
fn beauty_params(s: &Settings, shown: &[Shown], geo: &auto::Geometry, src: (f32, f32), out_w: u32) -> gpu::Beauty {
    let k = |v: i32| v.clamp(0, 100) as f32 / 100.0;
    let rgb = |c: &str| {
        let [r, g, b] = parse_color(c);
        [r, g, b, 0.0]
    };
    let n = shown.len().min(2);
    let mut u = gpu::BeautyUniform {
        a: [k(s.skin_smooth), k(s.face_tone), k(s.face_glow), k(s.face_under_eyes)],
        b: [k(s.face_eyes), k(s.face_teeth), k(s.face_lips), k(s.face_blush)],
        c: [k(s.face_slim), k(s.face_eye_size), k(s.face_nose), n as f32],
        lips: rgb(&s.face_lips_color),
        blush: rgb(&s.face_blush_color),
        ..Default::default()
    };
    let mut masks = [None, None];
    for (i, f) in shown.iter().take(2).enumerate() {
        let l = &f.look;
        let r: &Roi = &l.roi;
        let (m, o) = r.from_out(&geo.crop, &geo.dst, src.0, src.1);
        let det = m[0] * m[3] - m[1] * m[2];
        if det.abs() < 1e-9 {
            continue;
        }
        let three = |v: [f32; 3]| [v[0], v[1], v[2], 0.0];
        u.face[i] = gpu::FaceUniform {
            m,
            o: [o[0], o[1], f.alpha, l.front],
            inv: [m[3] / det, -m[1] / det, -m[2] / det, m[0] / det],
            // сторона квадрата в пикселях выхода
            skin: [l.skin[0], l.skin[1], l.skin[2], r.side / (geo.crop[2] * src.0) * geo.dst[2] * out_w as f32],
            eyes: [three(l.eyes[0]), three(l.eyes[1])],
            under: l.under,
            blush: l.blush,
            nose: three(l.nose),
            jaw: std::array::from_fn(|j| [l.jaw[j * 2][0], l.jaw[j * 2][1], l.jaw[j * 2 + 1][0], l.jaw[j * 2 + 1][1]]),
        };
        masks[i] = Some((l.seq, l.mask.clone()));
    }
    gpu::Beauty { u, masks }
}

/// «#rrggbb» → доли 0..1.
fn parse_color(text: &str) -> [f32; 3] {
    let t = text.trim().trim_start_matches('#');
    let p = |i: usize| u8::from_str_radix(t.get(i..i + 2).unwrap_or("10"), 16).unwrap_or(16) as f32 / 255.0;
    [p(0), p(2), p(4)]
}

/// Настройки, от которых зависит подключение: при их смене нужно переподключиться.
pub fn conn_key(s: &Settings) -> String {
    if s.transport == "camera" {
        return format!("camera|{}|{}|{}", s.camera, s.resolution, s.out_fps);
    }
    if s.transport == "camo" {
        return format!("camo|{}|{}", s.resolution, s.out_fps); // объектив меняется на ходу
    }
    format!("{}|{}|{}|{}|{}|{}", s.transport, s.host.trim(), s.port, s.protocol, s.codec, s.resolution)
}
