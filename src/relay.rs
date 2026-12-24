//! «Режим телефона»: LumaCam сама отвечает как приложение DroidCam.
//!
//! Любой клиент DroidCam — плагин DroidCam OBS, официальный клиент, браузер, VLC —
//! подключается к 127.0.0.1:<порт> и получает уже обработанную картинку. Так OBS берёт
//! видео у LumaCam, а не напрямую у телефона (телефон отдаёт поток только одному клиенту).
//!
//!   GET /v5/video/jpg/WxH/...   протокол OBS-плагина, кадры с метками времени
//!   CMD /v3/video/jpg/WxH       классический клиент
//!   GET /video                  обычный MJPEG (браузер, VLC, «Источник медиа» в OBS)
//!   GET /battery, GET /         заряд телефона и страница предпросмотра

use parking_lot::{Condvar, Mutex};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub struct RelayFrame {
    pub w: u32,
    pub h: u32,
    /// NV12, полный диапазон (как в JPEG)
    pub nv12: Vec<u8>,
    pub pts: u64,
    jpeg: OnceLock<Arc<Vec<u8>>>,
}

impl RelayFrame {
    pub fn new(w: u32, h: u32, nv12: Vec<u8>, pts: u64) -> Self {
        Self { w, h, nv12, pts, jpeg: OnceLock::new() }
    }

    /// JPEG кодируется один раз на кадр, сколько бы клиентов его ни забирало.
    fn jpeg(&self, quality: u8) -> Arc<Vec<u8>> {
        self.jpeg.get_or_init(|| Arc::new(encode_jpeg(self.w, self.h, &self.nv12, quality))).clone()
    }
}

thread_local! {
    static COMPRESSOR: std::cell::RefCell<Option<turbojpeg::Compressor>> = const { std::cell::RefCell::new(None) };
}

/// NV12 (полный диапазон) → JPEG 4:2:0. libjpeg-turbo принимает готовые плоскости YUV,
/// поэтому ни пересчёта цвета, ни уменьшения цветности здесь нет — только сжатие.
pub fn encode_jpeg(w: u32, h: u32, nv12: &[u8], quality: u8) -> Vec<u8> {
    let (wu, hu) = (w as usize, h as usize);
    let ysize = wu * hu;
    if nv12.len() < ysize + ysize / 2 || w % 2 != 0 || h % 2 != 0 {
        return Vec::new();
    }
    // I420: Y, затем U и V отдельными плоскостями
    let mut planar = Vec::with_capacity(ysize + ysize / 2);
    planar.extend_from_slice(&nv12[..ysize]);
    planar.resize(ysize + ysize / 2, 0);
    {
        let (u, v) = planar[ysize..].split_at_mut(ysize / 4);
        for ((pair, u), v) in nv12[ysize..ysize + ysize / 2].chunks_exact(2).zip(u.iter_mut()).zip(v.iter_mut()) {
            *u = pair[0];
            *v = pair[1];
        }
    }
    COMPRESSOR.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            *c = turbojpeg::Compressor::new().ok();
        }
        let Some(comp) = c.as_mut() else { return Vec::new() };
        let _ = comp.set_quality(quality as i32);
        let _ = comp.set_subsamp(turbojpeg::Subsamp::Sub2x2);
        let img = turbojpeg::YuvImage { pixels: planar.as_slice(), width: wu, align: 1, height: hu, subsamp: turbojpeg::Subsamp::Sub2x2 };
        comp.compress_yuv_to_vec(img).unwrap_or_default()
    })
}

struct Shared {
    stop: AtomicBool,
    frame: Mutex<(u64, Option<Arc<RelayFrame>>)>,
    cond: Condvar,
    /// клиент → (описание, размер кадра, который он просил)
    clients: Mutex<BTreeMap<u64, (String, Option<(u32, u32)>)>>,
    next_id: AtomicU64,
    battery: AtomicU8,
    quality: AtomicU8,
    status: Mutex<String>,
    log: Box<dyn Fn(String) + Send + Sync>,
}

pub struct Relay {
    shared: Arc<Shared>,
    listener: Mutex<Option<(u16, TcpListener)>>,
    pub error: Mutex<String>,
}

impl Relay {
    pub fn new(log: impl Fn(String) + Send + Sync + 'static) -> Self {
        Self {
            shared: Arc::new(Shared {
                stop: AtomicBool::new(false),
                frame: Mutex::new((0, None)),
                cond: Condvar::new(),
                clients: Mutex::new(BTreeMap::new()),
                next_id: AtomicU64::new(1),
                battery: AtomicU8::new(255),
                quality: AtomicU8::new(88),
                status: Mutex::new("{}".into()),
                log: Box::new(log),
            }),
            listener: Mutex::new(None),
            error: Mutex::new(String::new()),
        }
    }

    pub fn port(&self) -> Option<u16> {
        self.listener.lock().as_ref().map(|l| l.0)
    }

    pub fn start(&self, port: u16) -> bool {
        if self.port() == Some(port) {
            return true;
        }
        self.stop();
        // только этот компьютер, в сеть не торчит
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(l) => {
                self.shared.stop.store(false, Ordering::SeqCst);
                let accept = match l.try_clone() {
                    Ok(a) => a,
                    Err(e) => {
                        *self.error.lock() = format!("Режим телефона не запустился: {e}");
                        return false;
                    }
                };
                let shared = self.shared.clone();
                let _ = std::thread::Builder::new().name("relay-accept".into()).spawn(move || {
                    for conn in accept.incoming() {
                        if shared.stop.load(Ordering::SeqCst) {
                            break;
                        }
                        if let Ok(conn) = conn {
                            let s = shared.clone();
                            let _ = std::thread::Builder::new().name("relay-client".into()).spawn(move || s.client(conn));
                        }
                    }
                });
                *self.listener.lock() = Some((port, l));
                self.error.lock().clear();
                true
            }
            Err(_) => {
                *self.error.lock() = format!("Порт {port} занят другой программой — поменяйте порт «режима телефона»");
                false
            }
        }
    }

    pub fn stop(&self) {
        if let Some((port, _l)) = self.listener.lock().take() {
            self.shared.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(200)); // разбудить accept
            self.shared.cond.notify_all();
            self.shared.clients.lock().clear();
        }
    }

    pub fn has_clients(&self) -> bool {
        !self.shared.clients.lock().is_empty()
    }

    pub fn clients(&self) -> Vec<String> {
        self.shared.clients.lock().values().map(|c| c.0.clone()).collect()
    }

    /// Размер, который просил последний подключившийся клиент: источник в сцене OBS
    /// тогда не меняет масштаб.
    pub fn wanted_size(&self) -> Option<(u32, u32)> {
        self.shared.clients.lock().values().rev().find_map(|c| c.1)
    }

    pub fn set_battery(&self, level: Option<u8>) {
        self.shared.battery.store(level.unwrap_or(255), Ordering::Relaxed);
    }

    /// Что сейчас делает обработка (JSON) — отдаётся по GET /v1/lumacam/status.
    pub fn set_status(&self, json: String) {
        *self.shared.status.lock() = json;
    }

    pub fn push(&self, frame: RelayFrame) {
        let mut f = self.shared.frame.lock();
        f.0 += 1;
        f.1 = Some(Arc::new(frame));
        self.shared.cond.notify_all();
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop();
    }
}

fn parse_size(text: &str) -> Option<(u32, u32)> {
    crate::settings::parse_size(text)
}

fn http(conn: &mut TcpStream, status: u16, body: &[u8], ctype: &str) {
    let reason = if status == 404 { "Not Found" } else { "OK" };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = conn.write_all(head.as_bytes());
    let _ = conn.write_all(body);
}

impl Shared {
    fn next(&self, last: u64, timeout: Duration) -> Option<(u64, Arc<RelayFrame>)> {
        let mut f = self.frame.lock();
        if f.0 == last {
            self.cond.wait_for(&mut f, timeout);
        }
        if f.0 != last {
            f.1.clone().map(|fr| (f.0, fr))
        } else {
            None
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn register(&self, id: u64, text: String, size: Option<(u32, u32)>) {
        (self.log)(format!("Режим телефона: подключился клиент ({text})"));
        self.clients.lock().insert(id, (text, size));
    }

    fn battery(&self) -> u8 {
        match self.battery.load(Ordering::Relaxed) {
            255 => 100,
            v => v,
        }
    }

    fn client(self: Arc<Self>, mut conn: TcpStream) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = conn.set_nodelay(true);
        let _ = conn.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = conn.set_write_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 2048];
        let n = conn.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let line = req.split("\r\n").next().unwrap_or("").to_string();
        let is_obs = ["GET /v5/video", "GET /v4/video", "GET /v3/video", "GET /v2/video", "GET /v1/video"]
            .iter()
            .any(|p| line.starts_with(p));
        if is_obs {
            let path = line.split_whitespace().nth(1).unwrap_or("");
            let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
            let codec = parts.get(2).copied().unwrap_or("jpg");
            let size = parts.get(3).and_then(|s| parse_size(s));
            if codec == "jpg" {
                self.serve_obs(&mut conn, id, size);
            } else {
                (self.log)(format!(
                    "Режим телефона: клиент просит {codec}, а LumaCam отдаёт MJPEG. В свойствах источника DroidCam в OBS выберите формат MJPEG — кнопка «Подключить OBS» делает это сама."
                ));
            }
        } else if line.starts_with("CMD /v") && line.contains("/video") {
            let size = line.rsplit('/').next().and_then(parse_size);
            self.serve_classic(&mut conn, id, size);
        } else if line.starts_with("GET /video") || line.starts_with("GET /mjpegfeed") {
            self.serve_mjpeg(&mut conn, id);
        } else if line.starts_with("GET /battery") {
            http(&mut conn, 200, self.battery().to_string().as_bytes(), "text/plain");
        } else if line.starts_with("GET /v1/phone/battery_info") {
            http(&mut conn, 200, format!("{{\"level\":{},\"state\":1}}", self.battery()).as_bytes(), "application/json");
        } else if line.starts_with("GET /v1/lumacam/status") {
            let body = self.status.lock().clone();
            http(&mut conn, 200, body.as_bytes(), "application/json; charset=utf-8");
        } else if line.starts_with("GET /v1/phone/name") {
            http(&mut conn, 200, b"LumaCam", "text/plain");
        } else if line.starts_with("GET /ping") || line.starts_with("CMD /ping") {
            let _ = conn.write_all(b"pong");
        } else if line.starts_with("GET / ") || line.starts_with("GET /remote") {
            let page = "<!doctype html><meta charset=utf-8><title>LumaCam</title>\
                <body style='margin:0;background:#0e0f11'>\
                <img src='/video' style='width:100vw;height:100vh;object-fit:contain'>";
            http(&mut conn, 200, page.as_bytes(), "text/html; charset=utf-8");
        } else if line.starts_with("PUT ") || line.starts_with("POST ") {
            http(&mut conn, 200, b"", "text/plain"); // tally и т.п. — принимаем молча
        } else if n > 0 {
            http(&mut conn, 404, b"", "text/plain");
        }
        if self.clients.lock().remove(&id).is_some() {
            (self.log)("Режим телефона: клиент отключился".into());
        }
        let _ = conn.shutdown(Shutdown::Both);
    }

    fn serve_obs(&self, conn: &mut TcpStream, id: u64, size: Option<(u32, u32)>) {
        self.register(
            id,
            match size {
                Some((w, h)) => format!("плагин OBS, MJPEG, {w}×{h}"),
                None => "плагин OBS, MJPEG".into(),
            },
            size,
        );
        let q = self.quality.load(Ordering::Relaxed);
        let mut seq = 0;
        let mut packet = Vec::new();
        while !self.stopped() {
            let Some((s, frame)) = self.next(seq, Duration::from_secs(1)) else { continue };
            seq = s;
            let data = frame.jpeg(q);
            if data.is_empty() {
                continue;
            }
            packet.clear();
            packet.extend_from_slice(&frame.pts.to_be_bytes());
            packet.extend_from_slice(&(data.len() as u32).to_be_bytes());
            packet.extend_from_slice(&data);
            if conn.write_all(&packet).is_err() {
                break;
            }
        }
    }

    fn serve_classic(&self, conn: &mut TcpStream, id: u64, size: Option<(u32, u32)>) {
        self.clients.lock().insert(id, ("классический клиент".into(), size));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seq = 0;
        let mut first = None;
        while first.is_none() && Instant::now() < deadline && !self.stopped() {
            first = self.next(seq, Duration::from_millis(500));
        }
        let Some((s, mut frame)) = first else { return };
        seq = s;
        // первый кадр мог быть сделан ещё в прежнем размере — дождёмся своего
        if let Some(want) = size {
            let until = Instant::now() + Duration::from_secs(2);
            while (frame.w, frame.h) != want && Instant::now() < until && !self.stopped() {
                if let Some((s, f)) = self.next(seq, Duration::from_millis(500)) {
                    seq = s;
                    frame = f;
                }
            }
        }
        let (w, h) = (frame.w, frame.h);
        self.register(id, format!("классический клиент, {w}×{h}"), size);
        let mut head = Vec::with_capacity(9);
        head.extend_from_slice(&(w as u16).to_be_bytes());
        head.extend_from_slice(&(h as u16).to_be_bytes());
        head.extend_from_slice(&[0u8; 5]);
        if conn.write_all(&head).is_err() {
            return;
        }
        let q = self.quality.load(Ordering::Relaxed);
        while !self.stopped() {
            let data = frame.jpeg(q);
            if conn.write_all(&(data.len() as u32).to_le_bytes()).is_err() || conn.write_all(&data).is_err() {
                break;
            }
            loop {
                if self.stopped() {
                    return;
                }
                if let Some((s, f)) = self.next(seq, Duration::from_secs(1)) {
                    seq = s;
                    frame = f;
                    break;
                }
            }
        }
    }

    fn serve_mjpeg(&self, conn: &mut TcpStream, id: u64) {
        let head = b"HTTP/1.1 200 OK\r\nCache-Control: no-cache, no-store\r\nPragma: no-cache\r\nConnection: close\r\n\
            Content-Type: multipart/x-mixed-replace; boundary=lumacam\r\n\r\n";
        if conn.write_all(head).is_err() {
            return;
        }
        self.register(id, "MJPEG / браузер".into(), None);
        let q = self.quality.load(Ordering::Relaxed);
        let mut seq = 0;
        while !self.stopped() {
            let Some((s, frame)) = self.next(seq, Duration::from_secs(1)) else { continue };
            seq = s;
            let data = frame.jpeg(q);
            let part = format!("--lumacam\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", data.len());
            if conn.write_all(part.as_bytes()).is_err() || conn.write_all(&data).is_err() || conn.write_all(b"\r\n").is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, pts: u64) -> RelayFrame {
        let n = (w * h) as usize;
        let mut nv = vec![120u8; n + n / 2];
        nv[n..].fill(128);
        RelayFrame::new(w, h, nv, pts)
    }

    fn read_exact(s: &mut TcpStream, n: usize) -> Vec<u8> {
        let mut b = vec![0u8; n];
        s.read_exact(&mut b).unwrap();
        b
    }

    #[test]
    fn jpeg_from_nv12() {
        let f = frame(320, 180, 0);
        let jpg = encode_jpeg(320, 180, &f.nv12, 88);
        assert!(jpg.len() > 300 && jpg.starts_with(&[0xFF, 0xD8]) && jpg.ends_with(&[0xFF, 0xD9]));
        let (w, h, px) = crate::decode::decode_jpeg(&jpg).unwrap();
        assert_eq!((w, h), (320, 180));
        assert!((px[0] as i32 - 120).abs() <= 3 && (px[1] as i32 - 120).abs() <= 3 && (px[2] as i32 - 120).abs() <= 3);
        assert!(encode_jpeg(320, 180, &[0u8; 10], 88).is_empty());
    }

    /// LumaCam отвечает как приложение DroidCam: протокол плагина OBS и страница батареи.
    #[test]
    fn serves_obs_protocol() {
        let relay = Relay::new(|_| {});
        let port = 47600 + (std::process::id() % 300) as u16;
        assert!(relay.start(port), "{}", relay.error.lock());
        let other = Relay::new(|_| {});
        assert!(!other.start(port), "занятый порт должен давать понятную ошибку");
        assert!(other.error.lock().contains("занят"));

        relay.set_battery(Some(73));
        let mut b = TcpStream::connect(("127.0.0.1", port)).unwrap();
        b.write_all(b"GET /battery HTTP/1.1\r\n\r\n").unwrap();
        let mut text = String::new();
        b.read_to_string(&mut text).unwrap();
        assert!(text.ends_with("73"), "{text}");

        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(b"GET /v5/video/jpg/640x360/port/4747/os/x/obs/31/client/251/hdr/0/nonce/1/").unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        while relay.wanted_size().is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(relay.wanted_size(), Some((640, 360)));
        assert!(relay.has_clients());
        let mut last = 0u64;
        for i in 1..=3u64 {
            relay.push(frame(640, 360, i * 16_667));
            let head = read_exact(&mut c, 12);
            let pts = u64::from_be_bytes(head[..8].try_into().unwrap());
            let len = u32::from_be_bytes(head[8..].try_into().unwrap()) as usize;
            let data = read_exact(&mut c, len);
            assert!(pts > last && data.starts_with(&[0xFF, 0xD8]));
            last = pts;
        }
        drop(c);
        relay.stop();
        assert!(relay.port().is_none());
    }
}
