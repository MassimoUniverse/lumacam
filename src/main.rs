// В выпуске — без консольного окна; сообщения в режиме --headless всё равно видны,
// если запускать из терминала с перенаправлением вывода.
#![cfg_attr(all(not(debug_assertions), not(feature = "console")), windows_subsystem = "windows")]

mod auto;
mod camo;
mod decode;
mod discovery;
mod droidcam;
mod engine;
mod gpu;
mod mesh;
mod obs_link;
mod pacer;
mod recorder;
mod relay;
mod settings;
mod sps;
mod ui;
mod update;
mod psk;
mod usbmux;
mod vcam;
mod vision;
mod webcam;

use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Args(Vec<String>);

impl Args {
    pub fn get(&self, name: &str) -> Option<String> {
        self.0.iter().position(|a| a == name).and_then(|i| self.0.get(i + 1).cloned())
    }
    pub fn has(&self, name: &str) -> bool {
        self.0.iter().any(|a| a == name)
    }
    pub fn all(&self, name: &str) -> Vec<String> {
        self.0.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).collect()
    }
}

fn apply_overrides(store: &settings::Store, args: &Args) {
    // --set ключ=значение — для тестов и ярлыков
    let mut patch = serde_json::Map::new();
    let cur = serde_json::to_value(store.get()).unwrap_or_default();
    for item in args.all("--set") {
        let Some((k, v)) = item.split_once('=') else { continue };
        let val = match cur.get(k) {
            Some(serde_json::Value::Bool(_)) => serde_json::Value::Bool(matches!(v, "1" | "true" | "yes")),
            Some(serde_json::Value::Number(_)) => v.parse::<i64>().map(Into::into).unwrap_or(serde_json::Value::Null),
            Some(serde_json::Value::String(_)) => serde_json::Value::String(v.to_string()),
            _ => continue,
        };
        patch.insert(k.to_string(), val);
    }
    if let Some(h) = args.get("--host") {
        patch.insert("host".into(), h.into());
    }
    if let Some(p) = args.get("--port").and_then(|p| p.parse::<u16>().ok()) {
        patch.insert("port".into(), p.into());
    }
    if !patch.is_empty() {
        let mut v = cur;
        if let serde_json::Value::Object(m) = &mut v {
            for (k, val) in patch {
                if !val.is_null() {
                    m.insert(k, val);
                }
            }
        }
        if let Ok(s) = serde_json::from_value::<settings::Settings>(v) {
            store.set(s);
        }
    }
}

fn open_store(args: &Args) -> Arc<settings::Store> {
    let store = match args.get("--config") {
        Some(p) => settings::Store::load_from(p.into(), None),
        None => settings::Store::load(),
    };
    apply_overrides(&store, args);
    Arc::new(store)
}

/// Движок без окна: для замеров и проверки на эмуляторе телефона.
fn headless(args: &Args) -> i32 {
    let store = open_store(args);
    let seconds: f64 = args.get("--seconds").and_then(|p| p.parse().ok()).unwrap_or(8.0);
    let mut eng = match engine::Engine::start(store.clone()) {
        Ok(e) => e,
        Err(e) => {
            println!("GPU: {e}");
            return 2;
        }
    };
    println!("gpu: {}", eng.stats().gpu_name);
    let fake_ui = args.has("--preview");
    eng.connect();
    let t0 = Instant::now();
    let mut seen_log = 0usize;
    let mut cpu0 = cpu_time();
    let mut wall0 = Instant::now();
    let mut shot = args.get("--dump").is_some();
    let mut warm = false;
    while t0.elapsed().as_secs_f64() < seconds {
        for _ in 0..10 {
            if fake_ui {
                eng.ui_heartbeat(true, 960); // как будто окно открыто — чтобы замерить цену предпросмотра
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let logs = eng.logs();
        for (t, m) in logs.iter().skip(seen_log) {
            println!("[{t}] {m}");
        }
        seen_log = logs.len();
        let st = eng.source.status();
        let s = eng.stats();
        let cpu = cpu_time();
        let load = (cpu - cpu0) / wall0.elapsed().as_secs_f64() * 100.0;
        cpu0 = cpu;
        wall0 = Instant::now();
        println!(
            "{:?} {}/{} {}x{} in={:.1} out={:.1} к/с | gpu {:.1}/{:.1}/{:.1} мс (медиана/p95/макс), пропущено {} | кадр {:.2} мс | ровность ±{:.2} мс, выравнивание +{:.1} мс, опоздания {:.0}/{:.0}/{:.0} мс | cpu {:.0}% ядра | vcam={} relay={:?} | ev {:+.2} усиление {:.2} уровни {:.2}–{:.2} лиц {} wb R{:.2} B{:.2} фокус {}",
            st.state, st.proto, st.codec, st.size.0, st.size.1, st.fps, s.fps_out, s.gpu_p50, s.gpu_p95, s.gpu_max, s.skipped, s.frame_ms, s.jitter_ms, s.pacer_ms, s.late[0], s.late[1], s.late[2],
            load, s.vcam_active, s.relay_clients, s.info.ev, s.info.gain, s.info.bp, s.info.wp, s.faces.len(), s.info.wb_r, s.info.wb_b, s.info.focus
        );
        if !warm && st.state == droidcam::State::Streaming && t0.elapsed().as_secs_f64() > seconds * 0.5 {
            warm = true;
            if shot {
                shot = false;
                let mut s2 = store.get();
                s2.record_dir = args.get("--dump").unwrap_or_default();
                store.set(s2);
                eng.cmd(engine::Cmd::Snapshot);
            }
            if args.has("--record") {
                eng.cmd(engine::Cmd::ToggleRecord);
            }
        }
    }
    if args.has("--record") {
        eng.cmd(engine::Cmd::ToggleRecord);
        std::thread::sleep(Duration::from_millis(800));
    }
    for t in eng.take_toasts() {
        println!("toast: {} {:?}", t.text, t.path);
    }
    let s = eng.stats();
    println!("итог: кадров выдано {}, vcam_error={:?} relay_error={:?}", s.frames_out, s.vcam_error, s.relay_error);
    eng.shutdown();
    0
}

/// Процессорное время процесса, секунды.
pub fn cpu_time() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        if GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).is_err() {
            return 0.0;
        }
    }
    let f = |t: FILETIME| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 1e7;
    f(k) + f(u)
}

fn main() {
    let args = Args(std::env::args().collect());
    if args.has("--version") {
        println!("{}", update::VERSION);
        return;
    }
    if let Some(action) = args.get("--update") {
        // обновление без окна: check | install
        std::process::exit(update_cli(&action));
    }
    if args.has("--headless") {
        std::process::exit(headless(&args));
    }
    if let Some(action) = args.get("--obs") {
        // управление OBS без окна: info | attach | restore | vcam
        let port = args.get("--relay-port").and_then(|p| p.parse().ok()).unwrap_or_else(|| open_store(&args).get().relay_port);
        let res = obs_link::ObsLink::open().and_then(|mut l| {
            let msg = match action.as_str() {
                "attach" => format!("переведены на LumaCam (порт {port}): {:?}", l.attach_droidcam(port)?),
                "restore" => format!("возвращены к телефону: {:?}", l.restore_droidcam()?),
                "vcam" => format!("камера добавлена в сцену «{}»", l.add_vcam_input()?),
                _ => String::new(),
            };
            let i = l.info()?;
            Ok(format!(
                "{msg}\nOBS {} холст {}x{} @ {:.0} к/с; источники DroidCam: {:?}; на LumaCam: {:?} (порт {:?}); источник «LumaCam»: {}; резервная копия настроек: {}",
                i.version, i.canvas.0, i.canvas.1, i.fps, i.droidcam_inputs, i.droidcam_attached, i.attached_port, i.vcam_input, obs_link::has_backup()
            ))
        });
        match res {
            Ok(m) => println!("{}", m.trim()),
            Err(e) => {
                println!("OBS: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let (Some(a), Some(b)) = (args.get("--mesh-test"), args.get("--out")) {
        println!("{}", mesh::self_test(&a, &b).unwrap_or_else(|e| format!("ошибка: {e}")));
        return;
    }
    if args.has("--cameras") {
        // какие камеры видит программа и что с Camo
        let list = webcam::list();
        for d in &list {
            println!("{}", d.name);
        }
        println!("Camo: {:?}", webcam::camo(&list));
        return;
    }
    if args.has("--camo-pair") {
        // сопряжение без окна: печатает приглашение (LUMACAM_CAMO_SHOW_INVITE) и ждёт телефон
        let mut book = camo::Book::load();
        let p = camo::Pairing::start(book.my_id.clone(), || {});
        let code = loop {
            std::thread::sleep(Duration::from_millis(100));
            match p.state() {
                camo::PairState::Done(phone) => {
                    println!("сопряжён: {}", phone.name);
                    book.remember(phone);
                    break book.save().map_or(1, |_| 0);
                }
                camo::PairState::Failed(e) => {
                    println!("ошибка: {e}");
                    break 1;
                }
                _ => {}
            }
        };
        std::process::exit(code);
    }
    if args.has("--discover") {
        for f in discovery::discover(discovery::DEFAULT_PORT) {
            println!("{}:{} {}", f.host, f.port, if f.confirmed { "(DroidCam)" } else { "" });
        }
        return;
    }
    if let Some(sec) = args.get("--gpu-burn").and_then(|v| v.parse::<f64>().ok()) {
        gpu::burn(sec);
        return;
    }
    if let Some(path) = args.get("--vision-test") {
        match vision::self_test(&path) {
            Ok(m) => println!("{m}"),
            Err(e) => println!("ошибка: {e}"),
        }
        return;
    }
    if args.has("--bench-jpeg") {
        for (w, h) in [(1280u32, 720u32), (1920, 1080)] {
            let n = (w * h) as usize;
            let mut nv = vec![0u8; n + n / 2];
            for (i, b) in nv.iter_mut().enumerate() {
                *b = ((i * 31 + (i / w as usize) * 7) % 251) as u8 / 3 + ((i / 97) % 120) as u8;
            }
            let t = Instant::now();
            let mut size = 0;
            for _ in 0..30 {
                size = relay::encode_jpeg(w, h, &nv, 88).len();
            }
            println!("jpeg {w}x{h}: {:.2} мс/кадр, {} КБ", t.elapsed().as_secs_f64() * 1000.0 / 30.0, size / 1024);
        }
        return;
    }
    std::process::exit(gui(&args));
}

fn update_cli(action: &str) -> i32 {
    let rel = match update::latest() {
        Ok(Some(r)) if update::newer(&r.version, update::VERSION) => r,
        Ok(r) => {
            println!("версия {} — новее нет (на GitHub: {})", update::VERSION, r.map_or("выпусков нет".into(), |r| r.version));
            return 0;
        }
        Err(e) => {
            println!("ошибка: {e}");
            return 1;
        }
    };
    println!("есть новая версия {} (сейчас {}), {} МБ", rel.version, update::VERSION, rel.size / 1_000_000);
    if action != "install" {
        return 0;
    }
    match update::install(&rel, |_| {}) {
        Ok(()) => {
            println!("установлена, заработает при следующем запуске");
            0
        }
        Err(e) => {
            println!("ошибка: {e}");
            1
        }
    }
}

/// Вторая копия не нужна: она не получит ни телефон, ни камеру, ни порт. Показываем окно первой.
fn already_running() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE};
    unsafe {
        let _ = CreateMutexW(None, false, w!("LumaCam-single-instance"));
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return false; // мьютекс живёт, пока жив процесс
        }
        if let Ok(hwnd) = FindWindowW(None, w!("LumaCam")) {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        true
    }
}

fn gui(args: &Args) -> i32 {
    // перезапуск после обновления: прежняя копия ещё держит телефон, порт и метку «уже запущена»
    if let Some(pid) = args.get("--after-update").and_then(|p| p.parse().ok()) {
        update::wait_for_exit(pid);
    }
    if args.get("--screenshot").is_none() && args.get("--config").is_none() && already_running() {
        return 0;
    }
    // обычный запуск — не проверка интерфейса и не отдельные настройки
    let regular = args.get("--screenshot").is_none() && args.get("--config").is_none();
    if regular {
        update::cleanup();
    }
    let updated = args.has("--after-update");
    let store = open_store(args);
    let shot = args.get("--screenshot").map(|path| ui::Shot {
        path,
        after: args.get("--shot-after").and_then(|v| v.parse().ok()).unwrap_or(4.0),
        tab: args.get("--tab").and_then(|v| v.parse().ok()).unwrap_or(0),
        scroll: args.get("--scroll").and_then(|v| v.parse().ok()).unwrap_or(0.0),
        requested: false,
        update: args.get("--shot-update").unwrap_or_default(),
    });
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("LumaCam")
        .with_inner_size([1320.0, 820.0])
        .with_min_inner_size([1080.0, 680.0])
        .with_icon(Arc::new(ui::theme::app_icon()));
    if shot.is_some() {
        // проверка интерфейса: окно за пределами экрана, без фокуса и без кнопки на панели задач
        viewport = viewport.with_position([-6000.0, 80.0]).with_active(false).with_taskbar(false);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    let res = eframe::run_native(
        "LumaCam",
        options,
        Box::new(move |cc| match ui::App::new(cc, store, shot, regular, updated) {
            Ok(app) => Ok(Box::new(app) as Box<dyn eframe::App>),
            Err(e) => Err(e.into()),
        }),
    );
    match res {
        Ok(()) => 0,
        Err(e) => {
            fatal(&format!("LumaCam не запустилась: {e}"));
            1
        }
    }
}

fn fatal(text: &str) {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    println!("{text}");
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("LumaCam"), MB_OK | MB_ICONERROR);
    }
}
