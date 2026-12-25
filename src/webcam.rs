//! Камеры этого компьютера: Camo Studio, веб-камеры, карты захвата.
//!
//! Camo Studio отдаёт свой результат обычной камерой Windows с именем «Camo». Берём её через
//! Media Foundation, вместе с любыми другими камерами. Телефон с Camo без Studio — в camo.rs.

use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use windows::core::{implement, w, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, E_ACCESSDENIED, HWND};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNORMAL};

use crate::decode::{self, Layout, Nv12};

const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const CAMO: &str = "Camo";

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub name: String,
}

/// Что с камерой Camo на этом компьютере.
#[derive(Clone, Debug, PartialEq)]
pub enum Camo {
    Ready,
    /// установлена, но камеры в системе нет: Camo Studio включает её, только пока открыта
    Closed,
    Missing,
}

pub fn is_camo(name: &str) -> bool {
    name.to_lowercase().starts_with("camo")
}

unsafe fn string(a: &IMFActivate, key: &windows::core::GUID) -> String {
    let mut p = PWSTR::null();
    let mut n = 0u32;
    if a.GetAllocatedString(key, &mut p, &mut n).is_err() || p.is_null() {
        return String::new();
    }
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

unsafe fn activates() -> Result<Vec<IMFActivate>, windows::core::Error> {
    let mut attrs = None;
    MFCreateAttributes(&mut attrs, 1)?;
    let attrs = attrs.ok_or_else(|| windows::core::Error::from(E_ACCESSDENIED))?;
    attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
    let mut arr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    MFEnumDeviceSources(&attrs, &mut arr, &mut n)?;
    let mut out = Vec::new();
    for i in 0..n as usize {
        if let Some(a) = std::ptr::read(arr.add(i)) {
            out.push(a);
        }
    }
    CoTaskMemFree(Some(arr as *const _));
    Ok(out)
}

/// Камеры, которые сейчас видит Windows; Camo — первой.
pub fn list() -> Vec<Device> {
    decode::com_init();
    let mut out: Vec<Device> = unsafe {
        activates()
            .map(|v| v.iter().map(|a| Device { name: string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME) }).collect())
            .unwrap_or_default()
    };
    out.retain(|d| !d.name.is_empty());
    out.sort_by_key(|d| !is_camo(&d.name));
    out.dedup();
    out
}

fn reg_str(key: HKEY, sub: &str, value: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 260];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(key, &HSTRING::from(sub), value, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
    (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(0)]))
}

/// Драйвер камеры Camo ставится как корневое устройство со службой camodriver.
fn camo_instance() -> Option<String> {
    (0..10).map(|i| format!(r"ROOT\CAMERA\{i:04}")).find(|id| {
        reg_str(HKEY_LOCAL_MACHINE, &format!(r"SYSTEM\CurrentControlSet\Enum\{id}"), w!("Service"))
            .map(|s| s.eq_ignore_ascii_case("camodriver"))
            .unwrap_or(false)
    })
}

pub fn camo(devices: &[Device]) -> Camo {
    if devices.iter().any(|d| is_camo(&d.name)) {
        return Camo::Ready;
    }
    match camo_instance() {
        Some(_) => Camo::Closed,
        None => Camo::Missing,
    }
}

fn shell(verb: PCWSTR, file: &str, args: &str, show: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD) -> bool {
    let r = unsafe { ShellExecuteW(HWND::default(), verb, &HSTRING::from(file), &HSTRING::from(args), PCWSTR::null(), show) };
    r.0 as isize > 32
}

pub fn open_camo_studio() -> bool {
    shell(w!("open"), "camo-studio:", "", SW_SHOWNORMAL)
}

pub fn open_camo_site() -> bool {
    shell(w!("open"), "https://reincubate.com/camo/", "", SW_SHOWNORMAL)
}

// ───────────────────────────────────────────────────────────── захват
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mode {
    index: u32,
    w: u32,
    h: u32,
    fps: f32,
    /// чем меньше, тем дешевле превратить кадр в NV12
    cost: u32,
}

/// Режим камеры, ближайший к желаемому: сначала размер (лучше больше, чем меньше),
/// потом частота, потом формат без лишнего декодирования.
fn choose(modes: &[Mode], want: (u32, u32), fps: f32) -> Option<Mode> {
    let score = |m: &Mode| {
        let (a, b) = ((m.w * m.h) as f32, (want.0 * want.1) as f32);
        let size = if a >= b { a / b - 1.0 } else { (b / a - 1.0) * 2.0 };
        let ar = ((m.w as f32 / m.h as f32) / (want.0 as f32 / want.1 as f32)).ln().abs();
        let rate = if m.fps + 0.5 >= fps { (m.fps / fps - 1.0).max(0.0) * 0.01 } else { fps / m.fps.max(1.0) - 1.0 };
        size * 10.0 + ar * 10.0 + rate + m.cost as f32 * 0.001
    };
    modes.iter().copied().filter(|m| m.w >= 160 && m.h >= 120).min_by(|a, b| score(a).total_cmp(&score(b)))
}

enum Event {
    Sample(IMFSample),
    /// обращение прошло, но кадра в нём нет
    Empty,
    Changed,
    End,
    Error(HRESULT),
}

#[implement(IMFSourceReaderCallback)]
struct Callback {
    tx: Sender<Event>,
}

impl IMFSourceReaderCallback_Impl for Callback_Impl {
    fn OnReadSample(&self, status: HRESULT, _stream: u32, flags: u32, _ts: i64, sample: Option<&IMFSample>) -> windows::core::Result<()> {
        if status.is_err() {
            let _ = self.tx.send(Event::Error(status));
            return Ok(());
        }
        if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
            let _ = self.tx.send(Event::Changed);
        }
        let _ = self.tx.send(match sample {
            Some(s) => Event::Sample(s.clone()),
            None if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 => Event::End,
            None => Event::Empty,
        });
        Ok(())
    }
    fn OnFlush(&self, _stream: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnEvent(&self, _stream: u32, _event: Option<&IMFMediaEvent>) -> windows::core::Result<()> {
        Ok(())
    }
}

pub struct Capture {
    source: IMFMediaSource,
    reader: IMFSourceReader,
    rx: Receiver<Event>,
    layout: Layout,
    pub name: String,
    pub format: &'static str,
    pub size: (u32, u32),
    pub fps: f32,
}

fn explain(name: &str, code: HRESULT) -> String {
    let camo = is_camo(name);
    if code == E_ACCESSDENIED {
        return "Windows не пускает к камере. Откройте «Параметры → Конфиденциальность и защита → Камера» и разрешите доступ классическим приложениям.".into();
    }
    if code == MF_E_HW_MFT_FAILED_START_STREAMING || code == MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED || code.0 as u32 == 0x8007_00AA {
        return format!("Камера «{name}» занята другой программой. Закройте её там (OBS, браузер, Zoom) и попробуйте снова.");
    }
    if code == MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED {
        return if camo { "Камера Camo отключилась. Проверьте, что Camo Studio открыта.".into() } else { format!("Камера «{name}» отключилась") };
    }
    format!("Камера «{name}» не запустилась: {} (0x{:08X})", code.message(), code.0)
}

fn format_of(sub: &windows::core::GUID) -> (&'static str, u32) {
    if *sub == MFVideoFormat_NV12 {
        ("NV12", 0)
    } else if *sub == MFVideoFormat_YUY2 {
        ("YUY2", 1)
    } else if *sub == MFVideoFormat_UYVY || *sub == MFVideoFormat_I420 || *sub == MFVideoFormat_YV12 || *sub == MFVideoFormat_IYUV {
        ("YUV", 2)
    } else if *sub == MFVideoFormat_RGB32 || *sub == MFVideoFormat_ARGB32 || *sub == MFVideoFormat_RGB24 {
        ("RGB", 3)
    } else if *sub == MFVideoFormat_MJPG {
        ("MJPEG", 6)
    } else if *sub == MFVideoFormat_H264 {
        ("H.264", 8)
    } else {
        ("видео", 12)
    }
}

impl Capture {
    /// `name` пустой — взять Camo.
    pub fn open(name: &str, want: (u32, u32), fps: f32) -> Result<Self, String> {
        decode::com_init();
        unsafe {
            let all = activates().map_err(|e| explain(name, e.code()))?;
            let named: Vec<(String, &IMFActivate)> = all.iter().map(|a| (string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME), a)).collect();
            let found = if name.is_empty() { named.iter().find(|n| is_camo(&n.0)) } else { named.iter().find(|n| n.0 == name) };
            let Some((name, act)) = found else {
                if name.is_empty() || is_camo(name) {
                    return Err(match camo_instance() {
                        Some(_) => "Camo Studio закрыта. Откройте её и подключите телефон — LumaCam подхватит картинку сама.".into(),
                        None => "Камера Camo не найдена. Установите Camo Studio на компьютер и Camo на телефон.".into(),
                    });
                }
                return Err(format!("Камера «{name}» не найдена. Проверьте, что она подключена."));
            };
            let source: IMFMediaSource = act.ActivateObject().map_err(|e| explain(name, e.code()))?;
            Self::start(source.clone(), name, want, fps).map_err(|e| {
                let _ = source.Shutdown();
                explain(name, e.code())
            })
        }
    }

    unsafe fn start(source: IMFMediaSource, name: &str, want: (u32, u32), fps: f32) -> windows::core::Result<Self> {
        let (tx, rx) = unbounded();
        let cb: IMFSourceReaderCallback = Callback { tx }.into();
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 3)?;
        let attrs = attrs.ok_or_else(|| windows::core::Error::from(E_ACCESSDENIED))?;
        attrs.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &cb)?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, &attrs)?;

        let mut modes = Vec::new();
        let mut i = 0;
        while let Ok(t) = reader.GetNativeMediaType(FIRST_VIDEO, i) {
            let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            let rate = t.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
            let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
            modes.push(Mode {
                index: i,
                w: (size >> 32) as u32,
                h: size as u32,
                fps: if rate as u32 > 0 { (rate >> 32) as f32 / rate as u32 as f32 } else { 30.0 },
                cost: format_of(&sub).1,
            });
            i += 1;
        }
        let mode = choose(&modes, want, fps).ok_or_else(|| windows::core::Error::from(MF_E_INVALIDMEDIATYPE))?;
        let native = reader.GetNativeMediaType(FIRST_VIDEO, mode.index)?;
        let format = format_of(&native.GetGUID(&MF_MT_SUBTYPE)?).0;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(FIRST_VIDEO, true)?;
        reader.SetCurrentMediaType(FIRST_VIDEO, None, &native)?;
        if format != "NV12" {
            // дальше конвертирует сама Windows: YUY2, MJPEG и прочее → NV12
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(FIRST_VIDEO, None, &t)?;
        }
        let layout = Layout::of(&reader.GetCurrentMediaType(FIRST_VIDEO)?);
        let cap = Self { source, reader, rx, layout, name: name.to_string(), format, size: (mode.w, mode.h), fps: mode.fps };
        cap.request()?;
        Ok(cap)
    }

    unsafe fn request(&self) -> windows::core::Result<()> {
        self.reader.ReadSample(FIRST_VIDEO, 0, None, None, None, None)
    }

    /// Следующий кадр. `Ok(None)` — за отведённое время ничего не пришло.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Nv12>, String> {
        let until = std::time::Instant::now() + timeout;
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            match self.rx.recv_timeout(left) {
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => return Err(format!("Камера «{}» отключилась", self.name)),
                Ok(Event::Error(code)) => return Err(explain(&self.name, code)),
                Ok(Event::End) => return Err(format!("Камера «{}» перестала присылать видео", self.name)),
                Ok(Event::Changed) => unsafe {
                    if let Ok(t) = self.reader.GetCurrentMediaType(FIRST_VIDEO) {
                        self.layout = Layout::of(&t);
                    }
                },
                Ok(ev) => {
                    // следующий кадр просим сразу: пока разбираем этот, камера уже готовит новый
                    unsafe { self.request() }.map_err(|e| explain(&self.name, e.code()))?;
                    if let Event::Sample(s) = ev {
                        if let Some(f) = unsafe { self.layout.extract(&s) } {
                            return Ok(Some(f));
                        }
                    }
                }
            }
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.source.Shutdown();
        }
    }
}

/// Название для подписей: пустая настройка означает Camo.
pub fn title(name: &str) -> &str {
    if name.is_empty() { CAMO } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(index: u32, w: u32, h: u32, fps: f32, cost: u32) -> Mode {
        Mode { index, w, h, fps, cost }
    }

    #[test]
    fn picks_exact_size_and_rate() {
        let modes = [m(0, 640, 480, 30.0, 0), m(1, 1280, 720, 30.0, 0), m(2, 1280, 720, 60.0, 6), m(3, 1920, 1080, 60.0, 6)];
        assert_eq!(choose(&modes, (1280, 720), 60.0).unwrap().index, 2); // 60 к/с важнее дешёвого формата
        assert_eq!(choose(&modes, (1280, 720), 30.0).unwrap().index, 1);
        assert_eq!(choose(&modes, (1920, 1080), 60.0).unwrap().index, 3);
        assert_eq!(choose(&modes, (3840, 2160), 30.0).unwrap().index, 3); // нет 4K — берём самое крупное
    }

    #[test]
    fn prefers_cheap_format_and_ignores_garbage() {
        let modes = [m(0, 0, 0, 30.0, 0), m(1, 1280, 720, 30.0, 6), m(2, 1280, 720, 30.0, 0)];
        assert_eq!(choose(&modes, (1280, 720), 30.0).unwrap().index, 2);
        assert!(choose(&modes[..1], (1280, 720), 30.0).is_none());
    }

    #[test]
    fn camo_names() {
        assert!(is_camo("Camo") && is_camo("Camo Camera") && !is_camo("DroidCam Video"));
        assert_eq!(title(""), "Camo");
    }
}
