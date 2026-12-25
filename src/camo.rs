//! Приложение Camo на телефоне — напрямую по домашней сети, без Camo Studio на компьютере.
//!
//!   сопряжение  QR-код {compatibilityVersion, pairingID, key} → телефон объявляет службу
//!               `<pairingID>._camopairing._tcp`, компьютер подключается к ней по TLS с ключом
//!               из QR-кода, и они обмениваются именами; телефон выдаёт пароль и открытый ключ
//!   видео       служба `<id телефона>._camo._tcp`, TLS 1.3; кадры сообщений в обе стороны:
//!               [номер u16 LE][длина u32 LE][тип u8][данные]
//!
//! Описано по обмену между собственными устройствами. Ограничения приложения не обходятся:
//! режимы берутся только из списка, который прислал сам телефон.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use parking_lot::Mutex;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::discovery;
use crate::psk::PskStream;

const PAIR_SERVICE: &str = "_camopairing._tcp.local";
const VIDEO_SERVICE: &str = "_camo._tcp.local";
const MAX_MESSAGE: usize = 32 * 1024 * 1024;
/// Сколько ждать телефон, пока окно с QR-кодом открыто.
const PAIR_TIMEOUT: Duration = Duration::from_secs(300);

/// Типы сообщений видеоканала.
pub mod kind {
    pub const INFO: u8 = 0x00;
    pub const INFO_CHANGE: u8 = 0x03;
    pub const SETTINGS_CHANGE: u8 = 0x04;
    pub const START: u8 = 0x05;
    pub const READY: u8 = 0x06;
    pub const PING: u8 = 0x07;
    pub const BYE: u8 = 0x08;
    pub const HELLO: u8 = 0x11;
    pub const HELLO_REPLY: u8 = 0x12;
    pub const VIDEO: u8 = 0x15;
    pub const VERSION: u8 = 0x16;
    pub const INFO_FULL: u8 = 0x17;
}

// ───────────────────────────────────────────────────────── сопряжённые телефоны

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Phone {
    pub id: String,
    pub name: String,
    pub password: String,
    /// открытый ключ RSA: им телефон доказывает на видеоканале, что это именно он
    pub modulus: String,
    pub exponent: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    /// постоянное имя этого компьютера для телефонов
    pub my_id: String,
    pub phones: Vec<Phone>,
}

pub fn book_path() -> PathBuf {
    std::env::var_os("LUMACAM_CAMO").map(PathBuf::from).unwrap_or_else(|| crate::settings::app_dir().join("camo.json"))
}

impl Book {
    pub fn load() -> Self {
        let mut b: Book = std::fs::read(book_path()).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        if b.my_id.is_empty() {
            b.my_id = uuid();
        }
        b
    }

    pub fn save(&self) -> Result<(), String> {
        let path = book_path();
        let tmp = path.with_extension("tmp");
        let text = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| format!("Не удалось сохранить сопряжение: {e}"))
    }

    /// Новый или повторно сопряжённый телефон — в начало списка.
    pub fn remember(&mut self, phone: Phone) {
        self.phones.retain(|p| !p.id.eq_ignore_ascii_case(&phone.id));
        self.phones.insert(0, phone);
    }

    pub fn forget(&mut self, id: &str) {
        self.phones.retain(|p| p.id != id);
    }
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    SystemRandom::new().fill(&mut b).expect("случайные числа Windows");
    b
}

fn uuid() -> String {
    let mut b: [u8; 16] = random();
    b[6] = b[6] & 0x0F | 0x40;
    b[8] = b[8] & 0x3F | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

// ───────────────────────────────────────────────────────── сопряжение

#[derive(Clone, Debug, PartialEq)]
pub enum PairState {
    Waiting,
    Talking,
    Done(Phone),
    Failed(String),
}

/// Одно приглашение: QR-код и фоновый поток, который ждёт телефон. Закрыли окно — поток выходит.
pub struct Pairing {
    /// клетки QR-кода по строкам и их число на сторону
    pub qr: (usize, Vec<bool>),
    state: Arc<Mutex<PairState>>,
    stop: Arc<AtomicBool>,
}

/// Содержимое QR-кода — то же, что показывает настольная программа Camo.
fn invitation(id: &str, key: &[u8; 16]) -> String {
    format!("{{\"compatibilityVersion\":1,\"pairingID\":\"{id}\",\"key\":\"{}\"}}", B64.encode(key))
}

fn qr(text: &str) -> (usize, Vec<bool>) {
    let q = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).expect("короткий текст помещается всегда");
    let n = q.size();
    (n as usize, (0..n).flat_map(|y| (0..n).map(move |x| (x, y))).map(|(x, y)| q.get_module(x, y)).collect())
}

impl Pairing {
    pub fn start(my_id: String, wake: impl Fn() + Send + 'static) -> Self {
        let (id, key) = (uuid(), random::<16>());
        let text = invitation(&id, &key);
        if std::env::var_os("LUMACAM_CAMO_SHOW_INVITE").is_some() {
            println!("invite {text}"); // только для проверки на эмуляторе телефона
        }
        let me = Self { qr: qr(&text), state: Arc::new(Mutex::new(PairState::Waiting)), stop: Arc::new(AtomicBool::new(false)) };
        let (state, stop) = (me.state.clone(), me.stop.clone());
        let _ = std::thread::Builder::new().name("camo-pairing".into()).spawn(move || {
            let r = wait_phone(&id, &key, &my_id, &state, &stop);
            if !stop.load(Ordering::SeqCst) {
                *state.lock() = match r {
                    Ok(p) => PairState::Done(p),
                    Err(e) => PairState::Failed(e),
                };
                wake();
            }
        });
        me
    }

    pub fn state(&self) -> PairState {
        self.state.lock().clone()
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn wait_phone(id: &str, key: &[u8; 16], my_id: &str, state: &Mutex<PairState>, stop: &AtomicBool) -> Result<Phone, String> {
    let t0 = Instant::now();
    let mut last = None;
    while !stop.load(Ordering::SeqCst) && t0.elapsed() < PAIR_TIMEOUT {
        let found = discovery::browse(PAIR_SERVICE, Duration::from_millis(700), |s| s.instance.eq_ignore_ascii_case(id));
        for s in found {
            *state.lock() = PairState::Talking;
            match introduce(s.addr, key, my_id) {
                Ok(p) => return Ok(p),
                Err(e) => last = Some(e),
            }
            *state.lock() = PairState::Waiting;
        }
    }
    Err(match last {
        Some(e) => format!("Телефон откликнулся, но сопряжение не вышло: {e}"),
        None => "Телефон не откликнулся. Проверьте, что он в той же сети Wi-Fi, и покажите ему код ещё раз.".into(),
    })
}

/// Знакомство: называем себя, получаем пароль и ключ телефона, подтверждаем получение.
fn introduce(addr: SocketAddr, key: &[u8; 16], my_id: &str) -> Result<Phone, String> {
    let net = |e: std::io::Error| match e.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => "телефон замолчал".to_string(),
        ErrorKind::UnexpectedEof => "телефон закрыл соединение".to_string(),
        _ => e.to_string(),
    };
    let sock = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(net)?;
    let _ = sock.set_nodelay(true);
    let _ = sock.set_read_timeout(Some(Duration::from_secs(6)));
    let mut t = PskStream::connect(sock, b"PairingKey", key).map_err(net)?;
    let say = |v: &Value| {
        let b = v.to_string().into_bytes();
        [&(b.len() as u32).to_le_bytes()[..], &b].concat()
    };
    t.write(&say(&json!({"id": my_id, "name": "LumaCam", "malheurID": uuid()}))).map_err(net)?;
    let mut buf = Vec::new();
    let answer = loop {
        buf.extend(t.recv().map_err(net)?);
        if buf.len() >= 4 {
            let n = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
            if n > 65536 {
                return Err("непонятный ответ телефона".into());
            }
            if buf.len() >= 4 + n {
                break serde_json::from_slice::<Value>(&buf[4..4 + n]).map_err(|_| "непонятный ответ телефона".to_string())?;
            }
        }
    };
    let phone = parse_phone(&answer).ok_or("телефон не прислал ключ")?;
    t.write(&say(&json!({"success": true}))).map_err(net)?;
    // телефон закрывает разговор сам; если оборвать раньше, он покажет ошибку
    let _ = t.recv();
    t.close();
    Ok(phone)
}

fn parse_phone(v: &Value) -> Option<Phone> {
    let s = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty()).map(str::to_string);
    let key = v.get("publicKey")?;
    Some(Phone {
        id: s(v, "id")?,
        name: s(v, "name").unwrap_or_else(|| "Телефон".into()),
        password: s(v, "password")?,
        modulus: s(key, "modulus")?,
        exponent: s(key, "exponent")?,
    })
}

// ───────────────────────────────────────────────────────── видеоканал

/// Где сейчас открыт Camo: первый из известных телефонов, который объявил себя в сети.
pub fn find(phones: &[Phone], timeout: Duration) -> Option<(Phone, SocketAddr)> {
    let known = |id: &str| phones.iter().find(|p| p.id.eq_ignore_ascii_case(id));
    let s = discovery::browse(VIDEO_SERVICE, timeout, |s| known(&s.instance).is_some()).into_iter().next()?;
    Some((known(&s.instance)?.clone(), s.addr))
}

/// Проверка телефона: его подпись должна подойти к ключу, полученному при сопряжении.
#[derive(Debug)]
struct Pinned {
    n: Vec<u8>,
    e: Vec<u8>,
}

impl rustls::client::danger::ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _chain: &[rustls::pki_types::CertificateDer<'_>],
        _name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        // сертификат самоподписанный и ничего не доказывает; доказывает подпись ниже
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _m: &[u8],
        _c: &rustls::pki_types::CertificateDer<'_>,
        _d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("нужен TLS 1.3".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        use ring::signature as sig;
        let alg = match dss.scheme {
            rustls::SignatureScheme::RSA_PSS_SHA256 => &sig::RSA_PSS_2048_8192_SHA256,
            rustls::SignatureScheme::RSA_PSS_SHA384 => &sig::RSA_PSS_2048_8192_SHA384,
            rustls::SignatureScheme::RSA_PSS_SHA512 => &sig::RSA_PSS_2048_8192_SHA512,
            _ => return Err(rustls::Error::General("неизвестная подпись".into())),
        };
        sig::RsaPublicKeyComponents { n: &self.n, e: &self.e }
            .verify(alg, message, dss.signature())
            .map(|_| rustls::client::danger::HandshakeSignatureValid::assertion())
            .map_err(|_| rustls::Error::InvalidCertificate(rustls::CertificateError::BadSignature))
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![rustls::SignatureScheme::RSA_PSS_SHA256, rustls::SignatureScheme::RSA_PSS_SHA384, rustls::SignatureScheme::RSA_PSS_SHA512]
    }
}

fn unpad(b64: &str) -> Result<Vec<u8>, String> {
    let b = B64.decode(b64).map_err(|_| "ключ телефона испорчен, сопрягите его заново".to_string())?;
    let zeros = b.iter().take_while(|x| **x == 0).count();
    Ok(b[zeros..].to_vec())
}

pub struct Msg {
    pub kind: u8,
    pub data: Vec<u8>,
}

/// Собирает сообщения из потока байтов.
#[derive(Default)]
struct Framer {
    buf: Vec<u8>,
    pos: usize,
}

impl Framer {
    fn push(&mut self, data: &[u8]) {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos > 1 << 20 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
    }

    fn next(&mut self) -> Result<Option<Msg>, String> {
        let b = &self.buf[self.pos..];
        if b.len() < 7 {
            return Ok(None);
        }
        let len = u32::from_le_bytes(b[2..6].try_into().unwrap()) as usize;
        if len > MAX_MESSAGE {
            return Err("Телефон прислал непонятные данные".into());
        }
        if b.len() < 7 + len {
            return Ok(None);
        }
        let m = Msg { kind: b[6], data: b[7..7 + len].to_vec() };
        self.pos += 7 + len;
        Ok(Some(m))
    }
}

pub struct Link {
    tls: rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
    seq: u16,
    frames: Framer,
    chunk: Vec<u8>,
    last_ping: Instant,
}

impl Link {
    /// Соединение и приветствие; дальше — `next()`.
    #[allow(deprecated)] // «ring» помечен как устаревающий только из-за постквантовых шифров, телефону они не нужны
    pub fn open(phone: &Phone, addr: SocketAddr, my_id: &str) -> Result<Self, String> {
        let sock = TcpStream::connect_timeout(&addr, Duration::from_secs(4)).map_err(|e| format!("Телефон не отвечает: {e}"))?;
        let _ = sock.set_nodelay(true);
        // короткое чтение, чтобы между кадрами успевать отправлять команды и замечать остановку
        let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
        let _ = sock.set_write_timeout(Some(Duration::from_secs(4)));
        let pin = Pinned { n: unpad(&phone.modulus)?, e: unpad(&phone.exponent)? };
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(pin))
            .with_no_client_auth();
        let conn = rustls::ClientConnection::new(Arc::new(cfg), rustls::pki_types::ServerName::from(addr.ip())).map_err(|e| e.to_string())?;
        let mut me = Self { tls: rustls::StreamOwned::new(conn, sock), seq: 0, frames: Framer::default(), chunk: vec![0; 65536], last_ping: Instant::now() };
        let t0 = Instant::now();
        while me.tls.conn.is_handshaking() {
            match me.tls.conn.complete_io(&mut me.tls.sock) {
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) && t0.elapsed() < Duration::from_secs(5) => {}
                Err(e) if e.to_string().contains("BadSignature") => {
                    return Err("Ключ телефона изменился. Подключите его по QR-коду заново.".into());
                }
                Err(_) => return Err("Телефон не открыл защищённый канал. Закройте Camo на нём и откройте снова.".into()),
            }
        }
        me.send(kind::HELLO, &json!({"wifiVersion": 1, "id": my_id, "name": "LumaCam", "password": phone.password}))?;
        Ok(me)
    }

    pub fn send(&mut self, kind: u8, body: &Value) -> Result<(), String> {
        let data = if body.is_null() { Vec::new() } else { body.to_string().into_bytes() };
        self.seq = self.seq.wrapping_add(1);
        let mut m = Vec::with_capacity(7 + data.len());
        m.extend_from_slice(&self.seq.to_le_bytes());
        m.extend_from_slice(&(data.len() as u32).to_le_bytes());
        m.push(kind);
        m.extend_from_slice(&data);
        self.tls.write_all(&m).and_then(|_| self.tls.flush()).map_err(|_| "Соединение с телефоном разорвано".to_string())
    }

    /// Следующее сообщение; None — за 100 мс ничего не пришло.
    pub fn next(&mut self) -> Result<Option<Msg>, String> {
        if self.last_ping.elapsed() > Duration::from_secs(5) {
            self.last_ping = Instant::now();
            self.send(kind::PING, &Value::Null)?;
        }
        loop {
            if let Some(m) = self.frames.next()? {
                return Ok(Some(m));
            }
            match self.tls.read(&mut self.chunk) {
                Ok(0) => return Err("Телефон закрыл соединение".into()),
                Ok(n) => self.frames.push(&self.chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Err("Телефон закрыл соединение".into()),
                Err(_) => return Err("Соединение с телефоном разорвано".into()),
            }
        }
    }

    pub fn bye(mut self) {
        let _ = self.send(kind::BYE, &Value::Null);
        self.tls.conn.send_close_notify();
        let _ = self.tls.flush();
    }
}

pub fn version_message() -> Value {
    json!({"selectedVersion": 12, "clientID": "windows", "clientVersion": "2.10.2.30078"})
}

/// Запуск видео. Все украшения Camo выключены: картинкой занимается сама LumaCam. Микрофон не включаем.
pub fn start_message(camera: &str, size: (u32, u32), fps: u32) -> Value {
    let off = |v: f64| json!({"v": v, "e": false});
    json!({
        "clientInfo": {"name": "LumaCam", "licenseInfo": null},
        "settings": {
            "backgroundMode": "off",
            "overrideDepthMaskRequirement": false,
            "audioSettings": {"enabled": false, "microphoneUniqueID": 0, "audioDelay": 0, "preferredAudioCodec": "opus", "framesPerPacket": 1920},
            "hardwareSettings": {
                "lensPosition": off(0.0),
                "torchEnabled": false,
                "torchLevel": 0.0,
                "exposure": {"v": {"iso": 32.0, "shutterSpeed": 0.5}, "e": false},
                "whiteBalance": {"v": {"temperature": 3955.0, "tint": 0.0}, "e": false}
            },
            "postProcessingSettings": {
                "gamma": off(2.25), "brightness": off(0.0), "saturation": off(1.0), "vibrance": off(0.0), "contrast": off(1.0),
                "sharpness": off(0.0), "hue": off(0.0), "spotlight": off(0.6), "retouch": off(0.6), "compensation": off(0.0),
                "transform": {"scale": 1.0, "rotation": 0.0, "panOrigin": [0.0, 0.0]}
            },
            "videoSettings": video_settings(camera, size, fps),
            "appSettings": {"screenCurtain": 0, "enableSmartZoom": false, "additionalSnapLensGroups": [], "allowUnsupportedHardware": false}
        },
        "packetTypesSupported": [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 27]
    })
}

fn video_settings(camera: &str, size: (u32, u32), fps: u32) -> Value {
    json!({
        "resolution": [size.0, size.1],
        "mirrorVideo": false,
        "trackingMode": "manual",
        "stabilisationEnabled": false,
        "cameraUniqueID": camera,
        "desiredFPS": {"d": fps, "n": 1}
    })
}

pub fn switch_message(camera: &str, size: (u32, u32), fps: u32) -> Value {
    json!({"videoSettings": {"resolution": [size.0, size.1], "cameraUniqueID": camera, "desiredFPS": {"d": fps, "n": 1}}})
}

pub fn torch_message(on: bool) -> Value {
    json!({"hardwareSettings": {"torchEnabled": on, "torchLevel": if on { 1.0 } else { 0.0 }}})
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lens {
    pub id: String,
    pub name: String,
    pub torch: bool,
    /// ширина, высота, наибольшая частота
    pub modes: Vec<(u32, u32, u32)>,
}

/// Камеры из описания телефона (или из изменения этого описания) и та, что он предлагает сам.
pub fn lenses(info: &Value) -> Option<(Vec<Lens>, String)> {
    let c = info.get("deviceInfo").unwrap_or(info).get("cameraInfo")?;
    let list = c
        .get("cameras")?
        .as_array()?
        .iter()
        .filter_map(|v| {
            let rate = |f: &Value| Some((f.get("d")?.as_f64()? / f.get("n")?.as_f64()?.max(1.0)).round() as u32);
            let modes = v
                .get("supportedResolutions")?
                .as_array()?
                .iter()
                .filter_map(|r| {
                    let s = r.get("s")?.as_array()?;
                    Some((s.first()?.as_u64()? as u32, s.get(1)?.as_u64()? as u32, r.get("uf").and_then(rate).unwrap_or(30)))
                })
                .collect();
            Some(Lens {
                id: v.get("uniqueID")?.as_str()?.to_string(),
                name: lens_name(v.get("displayName").and_then(|n| n.as_str()).unwrap_or("Камера")),
                torch: v.get("hasTorch").and_then(|t| t.as_bool()).unwrap_or(false),
                modes,
            })
        })
        .collect::<Vec<_>>();
    let best = c.get("preferredDefaultCameraID").and_then(|v| v.as_str()).unwrap_or("").to_string();
    (!list.is_empty()).then_some((list, best))
}

fn lens_name(raw: &str) -> String {
    let (word, zoom) = raw.rsplit_once(' ').filter(|(_, z)| z.ends_with(['x', '×'])).unwrap_or((raw, ""));
    let word = match word.to_lowercase().as_str() {
        "wide" => "Основная",
        "ultra wide" => "Широкая",
        "telephoto" => "Теле",
        "selfie" | "front" => "Фронтальная",
        _ => word,
    };
    format!("{word} {}", zoom.replace('x', "×")).trim().to_string()
}

pub fn battery(info: &Value) -> Option<u8> {
    let v = info.get("deviceInfo").unwrap_or(info).get("batteryLevel")?.as_f64()?;
    (0.0..=1.0).contains(&v).then(|| (v * 100.0).round() as u8)
}

/// Режим из списка телефона: нужный размер, иначе ближайший меньший той же формы.
pub fn choose(lens: &Lens, want: (u32, u32), fps: u32) -> ((u32, u32), u32) {
    let same_shape = |w: u32, h: u32| w as u64 * want.1 as u64 == h as u64 * want.0 as u64;
    let pick = lens
        .modes
        .iter()
        .filter(|m| same_shape(m.0, m.1) && m.0 <= want.0)
        .max_by_key(|m| m.0)
        .or_else(|| lens.modes.iter().filter(|m| same_shape(m.0, m.1)).min_by_key(|m| m.0));
    match pick {
        Some(m) => ((m.0, m.1), fps.min(m.2.max(1))),
        None => (want, fps),
    }
}

/// Кадр видео: [время съёмки, секунды f64 LE][длина BE + NAL]… Возвращает мкс и поток Annex-B.
/// NAL типа 31 — служебная метка самого Camo, декодеру она не нужна.
pub fn video(data: &[u8]) -> Option<(u64, Vec<u8>)> {
    let secs = f64::from_le_bytes(data.get(..8)?.try_into().unwrap());
    if !(0.0..1e11).contains(&secs) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    let mut rest = &data[8..];
    while !rest.is_empty() {
        let n = u32::from_be_bytes(rest.get(..4)?.try_into().unwrap()) as usize;
        let nal = rest.get(4..4usize.checked_add(n)?)?;
        if n == 0 {
            return None;
        }
        if nal[0] & 31 != 31 {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        rest = &rest[4 + n..];
    }
    Some(((secs * 1e6) as u64, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitation_text() {
        let id = uuid();
        assert_eq!((id.len(), &id[14..15]), (36, "4"));
        let t = invitation(&id, &[1; 16]);
        assert_eq!(t.len(), 110);
        let v: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(v["pairingID"], id);
        assert_eq!(B64.decode(v["key"].as_str().unwrap()).unwrap(), [1; 16]);
        let (n, cells) = qr(&t);
        assert_eq!(cells.len(), n * n);
    }

    #[test]
    fn framing() {
        let mut f = Framer::default();
        let raw = [&[1, 0, 3, 0, 0, 0, 0x15][..], b"abc", &[2, 0, 0, 0, 0, 0, 7]].concat();
        for b in &raw[..9] {
            f.push(&[*b]);
            assert!(f.next().unwrap().is_none());
        }
        f.push(&raw[9..]);
        let m = f.next().unwrap().unwrap();
        assert_eq!((m.kind, m.data.as_slice()), (0x15, &b"abc"[..]));
        assert_eq!(f.next().unwrap().unwrap().kind, 7);
        assert!(f.next().unwrap().is_none());
        f.push(&[0, 0, 255, 255, 255, 255, 1]);
        assert!(f.next().is_err());
    }

    #[test]
    fn video_frame() {
        let mut d = 2.5f64.to_le_bytes().to_vec();
        for nal in [&[0x67u8, 1, 2][..], &[0x1F, 9], &[0x65, 5]] {
            d.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            d.extend_from_slice(nal);
        }
        let (pts, out) = video(&d).unwrap();
        assert_eq!(pts, 2_500_000);
        assert_eq!(out, [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x65, 5]);
        assert!(video(&d[..d.len() - 1]).is_none());
        assert!(video(&[0; 5]).is_none());
    }

    #[test]
    fn lens_list_and_modes() {
        let info = json!({"deviceInfo": {"batteryLevel": 0.45, "cameraInfo": {"preferredDefaultCameraID": "b", "cameras": [
            {"uniqueID": "a", "displayName": "Telephoto 5x", "hasTorch": true, "supportedResolutions": []},
            {"uniqueID": "b", "displayName": "Ultra Wide 0.5x", "supportedResolutions": [
                {"s": [1280, 720], "uf": {"d": 60, "n": 1}}, {"s": [1920, 1080], "uf": {"d": 30, "n": 1}}, {"s": [720, 1280]}, {"s": [1440, 1080]}]}
        ]}}});
        let (l, best) = lenses(&info).unwrap();
        assert_eq!((l[0].name.as_str(), l[0].torch, best.as_str()), ("Теле 5×", true, "b"));
        assert_eq!(l[1].name, "Широкая 0.5×");
        assert_eq!(battery(&info), Some(45));
        assert_eq!(choose(&l[1], (1280, 720), 60), ((1280, 720), 60));
        assert_eq!(choose(&l[1], (1920, 1080), 60), ((1920, 1080), 30));
        assert_eq!(choose(&l[1], (3840, 2160), 30), ((1920, 1080), 30)); // чего телефон не предлагает, то не просим
        assert!(lenses(&json!({"batteryLevel": 1.0})).is_none());
    }

    #[test]
    fn book_keeps_one_entry_per_phone() {
        let p = |id: &str, name: &str| Phone { id: id.into(), name: name.into(), password: "p".into(), modulus: "m".into(), exponent: "e".into() };
        let mut b = Book::default();
        b.remember(p("A", "one"));
        b.remember(p("B", "two"));
        b.remember(p("a", "again"));
        assert_eq!(b.phones.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["again", "two"]);
        b.forget("B");
        assert_eq!(b.phones.len(), 1);
    }
}
