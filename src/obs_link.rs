//! Связь с OBS Studio через встроенный obs-websocket (v5).
//!
//! Нужна, чтобы одной кнопкой завести LumaCam в OBS с правильными настройками:
//!   * если в сценах уже есть источник «DroidCam OBS» — перенаправить его на «режим телефона»
//!     LumaCam (позиция, размер и фильтры источника при этом не трогаются);
//!   * иначе — добавить «Устройство захвата видео» с виртуальной камерой.
//! Исходные настройки источников сохраняются и возвращаются кнопкой «Вернуть как было».

use base64::Engine as _;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::settings::app_dir;

const BACKUP: &str = "obs_backup.json";
pub const VCAM_INPUT: &str = "LumaCam";
const DROIDCAM_KIND: &str = "droidcam_obs";
/// ключи настроек плагина DroidCam OBS, которые мы меняем и потом возвращаем
const DROIDCAM_KEYS: [&str; 8] =
    ["device_list", "wifi_ip", "app_port", "video_format", "cur_dev_id", "cur_dev_ip", "cur_dev_type", "unbuffered_output"];
const FORMAT_MJPG: i64 = 1;
const DEV_WIFI: &str = "dev_id_wifi";

fn config_path() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("obs-studio/plugin_config/obs-websocket/config.json")
}

pub fn installed() -> bool {
    config_path().is_file()
}

#[derive(Clone, Debug, Default)]
pub struct ObsInfo {
    pub version: String,
    pub fps: f32,
    pub canvas: (u32, u32),
    pub droidcam_inputs: Vec<String>,
    pub droidcam_attached: Vec<String>,
    /// порт, на который настроены переведённые источники
    pub attached_port: Option<u16>,
    pub vcam_input: bool,
    pub has_droidcam_plugin: bool,
}

pub struct ObsLink {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    n: u32,
}

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

impl ObsLink {
    pub fn open() -> Result<Self, String> {
        let text = std::fs::read_to_string(config_path()).map_err(|_| "OBS Studio не найден на этом компьютере".to_string())?;
        let cfg: Value = serde_json::from_str(&text).map_err(|_| "Не читается конфигурация OBS".to_string())?;
        if !cfg.get("server_enabled").and_then(|v| v.as_bool()).unwrap_or(false) {
            return Err("В OBS выключен сервер WebSocket: Сервис → Настройки сервера WebSocket → «Включить сервер WebSocket»".into());
        }
        let port = cfg.get("server_port").and_then(|v| v.as_u64()).unwrap_or(4455);
        let stream = TcpStream::connect_timeout(&([127, 0, 0, 1], port as u16).into(), Duration::from_millis(1500))
            .map_err(|_| "OBS не запущен".to_string())?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(4)));
        let (mut ws, _) = tungstenite::client(format!("ws://127.0.0.1:{port}"), MaybeTlsStream::Plain(stream))
            .map_err(|e| format!("Не удалось договориться с OBS: {e}"))?;
        let hello = read_json(&mut ws)?;
        let mut ident = json!({"rpcVersion": 1, "eventSubscriptions": 0});
        if let Some(auth) = hello.get("d").and_then(|d| d.get("authentication")) {
            let pass = cfg.get("server_password").and_then(|v| v.as_str()).unwrap_or("");
            let salt = auth.get("salt").and_then(|v| v.as_str()).unwrap_or("");
            let challenge = auth.get("challenge").and_then(|v| v.as_str()).unwrap_or("");
            let secret = b64(&Sha256::digest(format!("{pass}{salt}").as_bytes()));
            ident["authentication"] = Value::String(b64(&Sha256::digest(format!("{secret}{challenge}").as_bytes())));
        }
        ws.send(Message::Text(json!({"op": 1, "d": ident}).to_string())).map_err(|e| e.to_string())?;
        let reply = read_json(&mut ws)?;
        if reply.get("op").and_then(|v| v.as_i64()) != Some(2) {
            return Err("OBS отклонил подключение".into());
        }
        Ok(Self { ws, n: 0 })
    }

    pub fn call(&mut self, request: &str, data: Value) -> Result<Value, String> {
        self.n += 1;
        let rid = format!("lumacam-{}", self.n);
        let msg = json!({"op": 6, "d": {"requestType": request, "requestId": rid, "requestData": data}});
        self.ws.send(Message::Text(msg.to_string())).map_err(|e| format!("OBS не ответил на {request}: {e}"))?;
        let deadline = Instant::now() + Duration::from_secs(7);
        while Instant::now() < deadline {
            let m = read_json(&mut self.ws)?;
            if m.get("op").and_then(|v| v.as_i64()) == Some(7) && m["d"]["requestId"] == rid {
                let status = &m["d"]["requestStatus"];
                if !status.get("result").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let why = status.get("comment").and_then(|v| v.as_str()).map(|s| s.to_string())
                        .unwrap_or_else(|| status.get("code").map(|c| c.to_string()).unwrap_or_default());
                    return Err(format!("{request}: {why}"));
                }
                return Ok(m["d"].get("responseData").cloned().unwrap_or(Value::Null));
            }
        }
        Err(format!("OBS не ответил на {request}"))
    }

    fn input_settings(&mut self, name: &str) -> Result<Map<String, Value>, String> {
        let r = self.call("GetInputSettings", json!({"inputName": name}))?;
        Ok(r.get("inputSettings").and_then(|v| v.as_object()).cloned().unwrap_or_default())
    }

    pub fn info(&mut self) -> Result<ObsInfo, String> {
        let ver = self.call("GetVersion", json!({}))?;
        let video = self.call("GetVideoSettings", json!({}))?;
        let num = video.get("fpsNumerator").and_then(|v| v.as_f64()).unwrap_or(30.0);
        let den = video.get("fpsDenominator").and_then(|v| v.as_f64()).unwrap_or(1.0).max(1.0);
        let inputs = self.call("GetInputList", json!({}))?;
        let inputs = inputs.get("inputs").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let name_of = |i: &Value| i.get("inputName").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let droid: Vec<String> = inputs
            .iter()
            .filter(|i| i.get("inputKind").and_then(|v| v.as_str()) == Some(DROIDCAM_KIND))
            .map(name_of)
            .collect();
        let mut attached = Vec::new();
        let mut attached_port = None;
        for name in &droid {
            let st = self.input_settings(name)?;
            let local = |k: &str| st.get(k).and_then(|v| v.as_str()) == Some("127.0.0.1");
            if local("cur_dev_ip") || local("wifi_ip") {
                attached.push(name.clone());
                attached_port = st.get("app_port").and_then(|v| v.as_u64()).map(|p| p as u16).or(attached_port);
            }
        }
        let kinds = self.call("GetInputKindList", json!({"unversioned": true}))?;
        let has_plugin = kinds
            .get("inputKinds")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().any(|k| k.as_str() == Some(DROIDCAM_KIND)))
            .unwrap_or(false);
        Ok(ObsInfo {
            version: ver.get("obsVersion").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            fps: (num / den) as f32,
            canvas: (
                video.get("baseWidth").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                video.get("baseHeight").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            ),
            vcam_input: inputs.iter().any(|i| name_of(i) == VCAM_INPUT),
            droidcam_inputs: droid,
            droidcam_attached: attached,
            attached_port,
            has_droidcam_plugin: has_plugin,
        })
    }

    /// Плагин читает адрес только по кнопке «Activate» — нажимаем её за пользователя.
    fn reactivate(&mut self, name: &str) -> Result<(), String> {
        let st = self.input_settings(name)?;
        let press = json!({"inputName": name, "propertyName": "connect"});
        if st.get("activated").and_then(|v| v.as_bool()).unwrap_or(false) {
            self.call("PressInputPropertiesButton", press.clone())?;
            std::thread::sleep(Duration::from_millis(250));
        }
        self.call("PressInputPropertiesButton", press)?;
        Ok(())
    }

    /// Перевести источники «DroidCam OBS» на LumaCam. Возвращает их имена.
    pub fn attach_droidcam(&mut self, port: u16) -> Result<Vec<String>, String> {
        let names = self.info()?.droidcam_inputs;
        let mut backup = load_backup();
        let mut done = Vec::new();
        for name in names {
            let st = self.input_settings(&name)?;
            let is = |k: &str, v: &str| st.get(k).and_then(|x| x.as_str()) == Some(v);
            if is("wifi_ip", "127.0.0.1")
                && is("cur_dev_ip", "127.0.0.1")
                && st.get("app_port").and_then(|v| v.as_u64()) == Some(port as u64)
                && st.get("activated").and_then(|v| v.as_bool()).unwrap_or(false)
            {
                done.push(name);
                continue;
            }
            let saved = backup.entry("droidcam").or_insert_with(|| json!({}));
            if saved.get(&name).is_none() {
                let mut old = Map::new();
                for k in DROIDCAM_KEYS {
                    old.insert(k.to_string(), st.get(k).cloned().unwrap_or(Value::Null));
                }
                saved[&name] = Value::Object(old);
                save_backup(&backup);
            }
            self.call(
                "SetInputSettings",
                json!({"inputName": name, "overlay": true, "inputSettings": {
                    "device_list": DEV_WIFI, "wifi_ip": "127.0.0.1", "app_port": port,
                    "video_format": FORMAT_MJPG,
                    // Без буфера. С буфером OBS показывает кадры по меткам времени и после каждой
                    // заминки сети отстаёт на её длину навсегда (до 30 кадров = 0,5 с на 60 к/с);
                    // замер в эфире под CS2: 370 мс с буфером, 33 мс без него. Ровный темп кадров
                    // и так обеспечивает LumaCam.
                    "unbuffered_output": true}}),
            )?;
            self.reactivate(&name)?;
            done.push(name);
        }
        Ok(done)
    }

    pub fn restore_droidcam(&mut self) -> Result<Vec<String>, String> {
        let mut backup = load_backup();
        let saved = backup.get("droidcam").and_then(|v| v.as_object()).cloned().unwrap_or_default();
        let existing = self.info()?.droidcam_inputs;
        let mut done = Vec::new();
        for (name, old) in saved {
            if existing.contains(&name) {
                let cur = self.input_settings(&name)?;
                let mut new: Map<String, Value> = cur.into_iter().filter(|(k, _)| !DROIDCAM_KEYS.contains(&k.as_str())).collect();
                if let Some(o) = old.as_object() {
                    for (k, v) in o {
                        if !v.is_null() {
                            new.insert(k.clone(), v.clone());
                        }
                    }
                }
                self.call("SetInputSettings", json!({"inputName": name, "overlay": false, "inputSettings": new}))?;
                self.reactivate(&name)?;
                done.push(name);
            }
        }
        backup.insert("droidcam".into(), json!({}));
        save_backup(&backup);
        Ok(done)
    }

    /// Добавить в текущую сцену «Устройство захвата видео» с виртуальной камерой.
    pub fn add_vcam_input(&mut self) -> Result<String, String> {
        let cur = self.call("GetCurrentProgramScene", json!({}))?;
        let scene = cur
            .get("sceneName")
            .or_else(|| cur.get("currentProgramSceneName"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let inputs = self.call("GetInputList", json!({}))?;
        let exists = inputs
            .get("inputs")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().any(|i| i.get("inputName").and_then(|v| v.as_str()) == Some(VCAM_INPUT)))
            .unwrap_or(false);
        if !exists {
            self.call(
                "CreateInput",
                json!({"sceneName": scene, "inputName": VCAM_INPUT, "inputKind": "dshow_input", "inputSettings": {}, "sceneItemEnabled": true}),
            )?;
        }
        let items = self.call("GetInputPropertiesListPropertyItems", json!({"inputName": VCAM_INPUT, "propertyName": "video_device_id"}))?;
        let device = items
            .get("propertyItems")
            .and_then(|v| v.as_array())
            .and_then(|a| {
                a.iter().find(|i| {
                    i.get("itemName").and_then(|v| v.as_str()).map(|n| n.to_lowercase().contains("obs virtual camera")).unwrap_or(false)
                })
            })
            .and_then(|i| i.get("itemValue").cloned())
            .ok_or_else(|| "OBS не видит устройство «OBS Virtual Camera»".to_string())?;
        self.call(
            "SetInputSettings",
            json!({"inputName": VCAM_INPUT, "overlay": true, "inputSettings": {
                "video_device_id": device,
                "res_type": 0,          // разрешение и FPS — как отдаёт LumaCam
                "buffering": 0,         // 0 = авто. Замер: с выключенной (2) OBS теряет 1–4 % кадров на 60 к/с
                "deactivate_when_not_showing": false,
                "active": true}}),
        )?;
        Ok(scene)
    }
}

fn read_json(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>) -> Result<Value, String> {
    loop {
        match ws.read() {
            Ok(Message::Text(t)) => return serde_json::from_str(&t).map_err(|e| e.to_string()),
            Ok(Message::Close(_)) => return Err("OBS закрыл соединение".into()),
            Ok(_) => continue,
            Err(e) => return Err(format!("OBS не отвечает: {e}")),
        }
    }
}

fn load_backup() -> Map<String, Value> {
    std::fs::read_to_string(app_dir().join(BACKUP))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn save_backup(data: &Map<String, Value>) {
    if let Ok(t) = serde_json::to_string_pretty(data) {
        let _ = std::fs::write(app_dir().join(BACKUP), t);
    }
}

pub fn has_backup() -> bool {
    load_backup().get("droidcam").and_then(|v| v.as_object()).map(|m| !m.is_empty()).unwrap_or(false)
}
