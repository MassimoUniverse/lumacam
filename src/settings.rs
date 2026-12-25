//! Настройки: одна плоская структура, JSON на диске, профили картинки.
//! Имена полей совпадают со старой (Python) версией, поэтому её файл подхватывается как есть.

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub fn app_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let p = base.join("LumaCam");
    let _ = std::fs::create_dir_all(&p);
    p
}

pub fn default_media_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Videos").join("LumaCam")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    // ---- подключение
    pub host: String,
    pub port: u16,
    pub transport: String, // wifi | usb | camo | camera
    /// объектив телефона с Camo; пусто — тот, что предложит телефон
    pub camo_lens: String,
    /// камера этого компьютера; пусто — Camo
    pub camera: String,
    pub protocol: String,  // auto | obs | classic | mjpeg
    pub codec: String,     // avc | jpg
    pub resolution: String,
    pub auto_reconnect: bool,
    pub connect_on_start: bool,

    // ---- автоматика
    pub auto_exposure: bool,
    pub ae_strength: i32,
    pub ae_compensation: i32,
    pub ae_face_priority: bool,
    pub auto_contrast: bool,
    pub auto_wb: bool,
    pub awb_strength: i32,
    pub wb_lock: bool,
    pub low_light: bool,
    pub smart_af: bool,
    pub auto_sharpen: bool,

    // ---- ручная коррекция
    pub exposure: i32,
    pub contrast: i32,
    pub highlights: i32,
    pub shadows: i32,
    pub temperature: i32,
    pub tint: i32,
    pub saturation: i32,
    pub vibrance: i32,
    pub sharpen: i32,
    pub denoise: i32,
    pub clarity: i32,
    pub vignette: i32,
    pub look: String,
    pub look_amount: i32,

    // ---- портрет
    pub auto_frame: bool,
    pub frame_tightness: i32,
    pub frame_speed: i32,
    pub bg_mode: String, // off | blur | color
    pub bg_blur: i32,
    pub bg_color: String,
    /// общий выключатель эффектов лица; сами эффекты ниже, 0 — нет
    pub beauty: bool,
    pub skin_smooth: i32,
    pub face_tone: i32,
    pub face_glow: i32,
    pub face_under_eyes: i32,
    pub face_eyes: i32,
    pub face_teeth: i32,
    pub face_slim: i32,
    pub face_eye_size: i32,
    pub face_nose: i32,
    pub face_lips: i32,
    pub face_blush: i32,
    pub face_lips_color: String,
    pub face_blush_color: String,
    pub show_faces: bool,

    // ---- геометрия
    pub rotate: i32,
    pub mirror: bool,
    pub flip_v: bool,
    pub zoom: i32,
    pub pan_x: i32,
    pub pan_y: i32,
    pub fit_mode: String, // fill | fit

    // ---- выход
    pub out_resolution: String, // "auto" = как у источника
    pub out_fps: u32,
    pub vcam_enabled: bool,
    pub relay_enabled: bool,
    pub relay_port: u16,
    pub smooth_pacing: bool,
    /// просить у Windows приоритет на видеокарте (иначе под игрой кадры ждут по 33 мс)
    pub gpu_priority: bool,
    pub record_dir: String,

    // ---- помощники в превью
    pub show_histogram: bool,
    pub show_peaking: bool,
    pub show_zebra: bool,
    pub show_grid: bool,
    pub compare_split: bool,

    // ---- интерфейс
    pub profile: String,
    pub onboarding_done: bool,
    /// раз в полдня спрашивать у GitHub, нет ли новой версии
    pub check_updates: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 4747,
            transport: "wifi".into(),
            camera: String::new(),
            camo_lens: String::new(),
            protocol: "auto".into(),
            codec: "avc".into(),
            resolution: "1280x720".into(),
            auto_reconnect: true,
            connect_on_start: true,
            auto_exposure: true,
            ae_strength: 80,
            ae_compensation: 0,
            ae_face_priority: true,
            auto_contrast: true,
            auto_wb: true,
            awb_strength: 70,
            wb_lock: false,
            low_light: true,
            smart_af: true,
            auto_sharpen: true,
            exposure: 0,
            contrast: 0,
            highlights: 0,
            shadows: 0,
            temperature: 0,
            tint: 0,
            saturation: 0,
            vibrance: 0,
            sharpen: 20,
            denoise: 0,
            clarity: 0,
            vignette: 0,
            look: "none".into(),
            look_amount: 100,
            auto_frame: false,
            frame_tightness: 45,
            frame_speed: 50,
            bg_mode: "off".into(),
            bg_blur: 60,
            bg_color: "#101418".into(),
            beauty: true,
            skin_smooth: 0,
            face_tone: 0,
            face_glow: 0,
            face_under_eyes: 0,
            face_eyes: 0,
            face_teeth: 0,
            face_slim: 0,
            face_eye_size: 0,
            face_nose: 0,
            face_lips: 0,
            face_blush: 0,
            face_lips_color: "#c2474f".into(),
            face_blush_color: "#e0746c".into(),
            show_faces: false,
            rotate: 0,
            mirror: false,
            flip_v: false,
            zoom: 100,
            pan_x: 0,
            pan_y: 0,
            fit_mode: "fill".into(),
            out_resolution: "auto".into(),
            out_fps: 60,
            vcam_enabled: true,
            relay_enabled: true,
            relay_port: 4747,
            smooth_pacing: true,
            gpu_priority: true,
            record_dir: String::new(),
            show_histogram: false,
            show_peaking: false,
            show_zebra: false,
            show_grid: false,
            compare_split: false,
            profile: "Авто".into(),
            onboarding_done: false,
            check_updates: true,
        }
    }
}

pub fn parse_size(text: &str) -> Option<(u32, u32)> {
    let t = text.to_ascii_lowercase();
    let (w, h) = t.split_once('x')?;
    let w: u32 = w.trim().parse().ok()?;
    let h: u32 = h.trim().chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()?;
    if (160..=3840).contains(&w) && (120..=2160).contains(&h) {
        Some((w - w % 2, h - h % 2))
    } else {
        None
    }
}

impl Settings {
    /// Включён ли хоть один эффект лица — тогда нужны точки лица.
    pub fn beauty_on(&self) -> bool {
        self.beauty
            && [
                self.skin_smooth, self.face_tone, self.face_glow, self.face_under_eyes, self.face_eyes, self.face_teeth,
                self.face_slim, self.face_eye_size, self.face_nose, self.face_lips, self.face_blush,
            ]
            .iter()
            .any(|v| *v > 0)
    }
    pub fn src_size(&self) -> (u32, u32) {
        parse_size(&self.resolution).unwrap_or((1280, 720))
    }
    /// «auto» — как у телефона, но 4K уменьшается до 1080p (4K нужен для приближения без потерь).
    pub fn out_size(&self) -> (u32, u32) {
        parse_size(&self.out_resolution).unwrap_or_else(|| {
            let (w, h) = self.src_size();
            if w > 1920 || h > 1080 {
                (1920, 1080)
            } else {
                (w, h)
            }
        })
    }
}

/// Поля, образующие «профиль картинки».
pub const PROFILE_KEYS: &[&str] = &[
    "auto_exposure", "ae_strength", "ae_compensation", "auto_contrast", "auto_wb",
    "awb_strength", "low_light", "auto_sharpen", "exposure", "contrast", "highlights",
    "shadows", "temperature", "tint", "saturation", "vibrance", "sharpen", "denoise",
    "clarity", "vignette", "look", "look_amount", "ae_face_priority", "auto_frame",
    "frame_tightness", "frame_speed", "bg_mode", "bg_blur", "bg_color", "skin_smooth",
    "beauty", "face_tone", "face_glow", "face_under_eyes", "face_eyes", "face_teeth",
    "face_slim", "face_eye_size", "face_nose", "face_lips", "face_blush", "face_lips_color", "face_blush_color",
];

pub fn builtin_profiles() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("Авто", "Сбалансированная картинка для любого света", json!({
            "beauty": true,
            "auto_exposure": true, "ae_strength": 80, "ae_compensation": 0, "auto_contrast": true,
            "auto_wb": true, "awb_strength": 70, "low_light": true, "auto_sharpen": true,
            "sharpen": 20, "exposure": 0, "contrast": 0, "highlights": 0, "shadows": 0,
            "temperature": 0, "tint": 0, "saturation": 0, "vibrance": 0, "denoise": 0,
            "clarity": 0, "vignette": 0, "look": "none", "look_amount": 100})),
        ("Созвон", "Светлое лицо, мягкие тени", json!({
            "beauty": true,
            "auto_exposure": true, "ae_strength": 90, "ae_compensation": 8, "auto_contrast": true,
            "auto_wb": true, "awb_strength": 75, "low_light": true, "auto_sharpen": true,
            "sharpen": 25, "vibrance": 10, "clarity": 0, "look": "none", "exposure": 0,
            "contrast": 4, "saturation": 0, "temperature": 4, "tint": 0, "highlights": -10,
            "shadows": 10, "denoise": 10, "vignette": 0, "look_amount": 100})),
        ("Стрим", "Контрастно и сочно, лёгкая виньетка", json!({
            "beauty": true,
            "auto_exposure": true, "ae_strength": 85, "ae_compensation": 5, "auto_contrast": true,
            "auto_wb": true, "awb_strength": 65, "low_light": true, "auto_sharpen": true,
            "sharpen": 35, "vibrance": 25, "saturation": 5, "contrast": 12, "clarity": 20,
            "look": "none", "exposure": 0, "temperature": 0, "tint": 0, "highlights": -15,
            "shadows": 5, "denoise": 15, "vignette": 12, "look_amount": 100})),
        ("Кино", "Teal & orange, глубокая виньетка", json!({
            "beauty": true,
            "auto_exposure": true, "ae_strength": 70, "ae_compensation": -6, "auto_contrast": true,
            "auto_wb": true, "awb_strength": 55, "low_light": true, "auto_sharpen": true,
            "sharpen": 15, "look": "cinema", "look_amount": 100, "vignette": 30, "contrast": 8,
            "saturation": -5, "vibrance": 5, "clarity": 10, "exposure": 0, "temperature": 0,
            "tint": 0, "highlights": -20, "shadows": 0, "denoise": 10})),
        ("Тёмная комната", "Вытягивает тени и давит шум", json!({
            "beauty": true,
            "auto_exposure": true, "ae_strength": 100, "ae_compensation": 15, "auto_contrast": true,
            "auto_wb": true, "awb_strength": 60, "low_light": true, "auto_sharpen": false,
            "sharpen": 10, "denoise": 55, "shadows": 30, "highlights": -10, "contrast": 0,
            "vibrance": 10, "saturation": 0, "clarity": 0, "look": "none", "exposure": 0,
            "temperature": 0, "tint": 0, "vignette": 0, "look_amount": 100})),
        ("Без обработки", "Картинка как с телефона", json!({
            "beauty": false,
            "auto_exposure": false, "auto_contrast": false, "auto_wb": false, "low_light": false,
            "auto_sharpen": false, "sharpen": 0, "exposure": 0, "contrast": 0, "highlights": 0,
            "shadows": 0, "temperature": 0, "tint": 0, "saturation": 0, "vibrance": 0,
            "denoise": 0, "clarity": 0, "vignette": 0, "look": "none", "look_amount": 100,
            "ae_strength": 80, "ae_compensation": 0, "awb_strength": 70})),
    ]
}

fn overlay(base: &Settings, patch: &Map<String, Value>) -> Settings {
    let mut v = serde_json::to_value(base).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut v {
        for (k, val) in patch {
            if let Some(cur) = m.get(k) {
                // принимаем только значения того же типа — чужой файл не сломает настройки
                let same = matches!(
                    (cur, val),
                    (Value::Bool(_), Value::Bool(_))
                        | (Value::Number(_), Value::Number(_))
                        | (Value::String(_), Value::String(_))
                );
                if same {
                    m.insert(k.clone(), val.clone());
                }
            }
        }
    }
    serde_json::from_value(v).unwrap_or_else(|_| base.clone())
}

pub struct Store {
    inner: RwLock<Settings>,
    version: AtomicU64,
    saved_version: AtomicU64,
    path: PathBuf,
    profiles_path: PathBuf,
    user_profiles: RwLock<Map<String, Value>>,
}

impl Store {
    pub fn load() -> Self {
        Self::load_from(app_dir().join("settings2.json"), Some(app_dir().join("settings.json")))
    }

    pub fn load_from(path: PathBuf, legacy: Option<PathBuf>) -> Self {
        let mut s = Settings::default();
        let mut imported = false;
        let read = |p: &PathBuf| -> Option<Map<String, Value>> {
            let text = std::fs::read_to_string(p).ok()?;
            match serde_json::from_str::<Value>(&text).ok()? {
                Value::Object(m) => Some(m),
                _ => None,
            }
        };
        if let Some(m) = read(&path) {
            s = overlay(&s, &m);
        } else if let Some(m) = legacy.as_ref().and_then(read) {
            s = overlay(&s, &m); // первый запуск: берём адрес телефона и коррекцию из старой версии
            s.connect_on_start = true;
            s.out_resolution = "auto".into();
            s.profile = "Авто".into();
            imported = true;
        }
        if s.record_dir.is_empty() {
            s.record_dir = default_media_dir().to_string_lossy().into_owned();
        }
        let profiles_path = path.with_file_name("profiles2.json");
        let user_profiles = read(&profiles_path).unwrap_or_default();
        Self {
            inner: RwLock::new(s),
            version: AtomicU64::new(1),
            // 0 = «ещё не записано»: импортированные настройки попадут в файл при первом сохранении
            saved_version: AtomicU64::new(if imported { 0 } else { 1 }),
            path,
            profiles_path,
            user_profiles: RwLock::new(user_profiles),
        }
    }

    pub fn get(&self) -> Settings {
        self.inner.read().clone()
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }

    pub fn set(&self, s: Settings) {
        let mut g = self.inner.write();
        if *g != s {
            *g = s;
            self.version.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn update(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.get();
        f(&mut s);
        self.set(s);
    }

    /// Записать на диск, если что-то менялось.
    pub fn save_if_dirty(&self) {
        let v = self.version();
        if self.saved_version.swap(v, Ordering::Relaxed) == v {
            return;
        }
        if let Ok(text) = serde_json::to_string_pretty(&*self.inner.read()) {
            let tmp = self.path.with_extension("tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    // ---- профили
    pub fn profile_names(&self) -> Vec<(String, String, bool)> {
        let mut v: Vec<(String, String, bool)> = builtin_profiles()
            .into_iter()
            .map(|(n, d, _)| (n.to_string(), d.to_string(), true))
            .collect();
        for k in self.user_profiles.read().keys() {
            v.push((k.clone(), "Свой профиль".into(), false));
        }
        v
    }

    pub fn apply_profile(&self, name: &str) -> bool {
        let patch = builtin_profiles()
            .into_iter()
            .find(|(n, _, _)| *n == name)
            .map(|(_, _, v)| v)
            .or_else(|| self.user_profiles.read().get(name).cloned());
        let Some(Value::Object(m)) = patch else { return false };
        let mut s = overlay(&self.get(), &m);
        s.profile = name.to_string();
        self.set(s);
        true
    }

    pub fn save_profile(&self, name: &str) {
        let v = serde_json::to_value(self.get()).unwrap_or(Value::Null);
        let mut out = Map::new();
        if let Value::Object(m) = v {
            for k in PROFILE_KEYS {
                if let Some(val) = m.get(*k) {
                    out.insert((*k).to_string(), val.clone());
                }
            }
        }
        self.user_profiles.write().insert(name.to_string(), Value::Object(out));
        self.write_profiles();
        self.update(|s| s.profile = name.to_string());
    }

    pub fn delete_profile(&self, name: &str) {
        if self.user_profiles.write().remove(name).is_some() {
            self.write_profiles();
        }
    }

    fn write_profiles(&self) {
        if let Ok(text) = serde_json::to_string_pretty(&*self.user_profiles.read()) {
            let _ = std::fs::write(&self.profiles_path, text);
        }
    }

    /// Профиль «изменён», если текущие значения разошлись с сохранёнными.
    pub fn profile_modified(&self) -> bool {
        let s = self.get();
        let patch = builtin_profiles()
            .into_iter()
            .find(|(n, _, _)| *n == s.profile)
            .map(|(_, _, v)| v)
            .or_else(|| self.user_profiles.read().get(&s.profile).cloned());
        match patch {
            Some(Value::Object(m)) => overlay(&s, &m) != s,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1280x720"), Some((1280, 720)));
        assert_eq!(parse_size("1921X1081/"), Some((1920, 1080)));
        assert_eq!(parse_size("auto"), None);
        assert_eq!(parse_size("10x10"), None);
    }

    #[test]
    fn overlay_keeps_types() {
        let s = Settings::default();
        let m: Map<String, Value> =
            serde_json::from_str(r#"{"host":"1.2.3.4","port":"oops","sharpen":55,"nope":1}"#).unwrap();
        let o = overlay(&s, &m);
        assert_eq!(o.host, "1.2.3.4");
        assert_eq!(o.port, 4747);
        assert_eq!(o.sharpen, 55);
    }

    #[test]
    fn profiles_apply() {
        let dir = std::env::temp_dir().join(format!("lumacam-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let st = Store::load_from(dir.join("s.json"), None);
        assert!(st.apply_profile("Кино"));
        assert_eq!(st.get().look, "cinema");
        assert!(!st.profile_modified());
        st.update(|s| s.vignette = 1);
        assert!(st.profile_modified());
        st.save_profile("Мой");
        assert!(!st.profile_modified());
        st.save_if_dirty();
        let again = Store::load_from(dir.join("s.json"), None);
        assert_eq!(again.get().profile, "Мой");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
