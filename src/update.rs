//! Обновления с GitHub: узнать о новой версии, скачать, проверить, подменить exe.
//!
//! Ничего не происходит без нажатия: фоновая проверка только сообщает о новой версии.
//! Скачанный файл ставится, лишь когда сошлись размер и SHA-256 (их публикует GitHub) и новая
//! программа сама запустилась и назвала ожидаемую версию. Работающий exe в Windows нельзя
//! перезаписать, но можно переименовать — поэтому старый становится `*.old.exe`, а новый
//! занимает его имя; если второй шаг не удался, старый возвращается на место.

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/MassimoUniverse/lumacam";
const API_HOST: &str = "api.github.com";
const API_PATH: &str = "/repos/MassimoUniverse/lumacam/releases/latest";
const ASSET: &str = "LumaCam.exe";
/// Программа весит около 40 МБ; всё, что намного больше, — точно не она.
const MAX_EXE: u64 = 300 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub page: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading(Release, f32),
    /// новый exe уже на месте старого, осталось перезапустить программу
    Installed(Release),
    /// не вышло; если известно, что именно ставили, — можно повторить
    Failed(String, Option<Release>),
}

pub struct Updater {
    state: Arc<Mutex<State>>,
    last_check: Option<Instant>,
}

impl Updater {
    pub fn new() -> Self {
        Self { state: Arc::new(Mutex::new(State::Idle)), last_check: None }
    }

    pub fn state(&self) -> State {
        self.state.lock().clone()
    }

    /// Проверить сейчас. `quiet` — фоновая проверка: о пропавшем интернете не сообщаем.
    pub fn check(&mut self, quiet: bool) {
        {
            let mut st = self.state.lock();
            if matches!(*st, State::Checking | State::Downloading(..) | State::Installed(_)) {
                return;
            }
            *st = State::Checking;
        }
        self.last_check = Some(Instant::now());
        let state = self.state.clone();
        std::thread::spawn(move || {
            let next = match latest() {
                Ok(Some(r)) if newer(&r.version, VERSION) => State::Available(r),
                Ok(_) => State::UpToDate,
                Err(_) if quiet => State::Idle,
                Err(e) => State::Failed(e, None),
            };
            *state.lock() = next;
        });
    }

    /// Фоновая проверка: вскоре после запуска и дальше дважды в сутки.
    pub fn tick(&mut self, since_start: Duration) {
        let due = match self.last_check {
            None => since_start > Duration::from_secs(5),
            Some(t) => t.elapsed() > Duration::from_secs(12 * 3600),
        };
        if due {
            self.check(true);
        }
    }

    pub fn install(&self, rel: Release) {
        {
            let mut st = self.state.lock();
            if matches!(*st, State::Checking | State::Downloading(..) | State::Installed(_)) {
                return;
            }
            *st = State::Downloading(rel.clone(), 0.0);
        }
        let state = self.state.clone();
        std::thread::spawn(move || {
            let res = install(&rel, |p| *state.lock() = State::Downloading(rel.clone(), p));
            *state.lock() = match res {
                Ok(()) => State::Installed(rel),
                Err(e) => State::Failed(e, Some(rel)),
            };
        });
    }

    /// Для снимков интерфейса: показать нужное состояние без сети.
    pub fn force(&mut self, st: State) {
        self.last_check = Some(Instant::now());
        *self.state.lock() = st;
    }
}

// ───────────────────────────────────────────────────────────── версии

fn parse(v: &str) -> Option<[u32; 3]> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let mut out = [0u32; 3];
    let mut n = 0;
    for part in v.split('.') {
        if n == 3 {
            return None;
        }
        out[n] = part.parse().ok()?; // «2.1.0-beta» сюда не проходит: пробные версии не предлагаем
        n += 1;
    }
    (n >= 2).then_some(out)
}

/// Строго новее: откат на старую версию обновлением быть не может.
pub fn newer(candidate: &str, current: &str) -> bool {
    match (parse(candidate), parse(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

// ───────────────────────────────────────────────────────────── что лежит на GitHub

/// Последний выпуск; `None` — выпусков ещё нет.
pub fn latest() -> Result<Option<Release>, String> {
    let mut body = Vec::new();
    let code = https_get(API_HOST, API_PATH, 2 * 1024 * 1024, |chunk, _| body.extend_from_slice(chunk))?;
    match code {
        200 => parse_release(&body).map(Some),
        404 => Ok(None),
        403 | 429 => Err("GitHub временно ограничил число запросов — попробуйте через час".into()),
        c => Err(format!("GitHub ответил ошибкой {c}")),
    }
}

fn parse_release(body: &[u8]) -> Result<Release, String> {
    let bad = || "Не удалось разобрать ответ GitHub".to_string();
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| bad())?;
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let version = text("tag_name").trim_start_matches(['v', 'V']).to_string();
    parse(&version).ok_or_else(bad)?;
    let asset = v
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|a| a.iter().find(|x| x.get("name").and_then(|n| n.as_str()) == Some(ASSET)))
        .ok_or_else(|| format!("В выпуске {version} нет файла {ASSET}"))?;
    let url = asset.get("browser_download_url").and_then(|u| u.as_str()).unwrap_or("").to_string();
    // качаем только из своего репозитория, что бы ни было написано в ответе
    if !url.starts_with(&format!("{REPO_URL}/releases/download/")) {
        return Err(bad());
    }
    let sha256 = asset
        .get("digest")
        .and_then(|d| d.as_str())
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|d| d.len() == 64 && d.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| "GitHub не сообщил контрольную сумму файла — обновление не ставлю".to_string())?
        .to_ascii_lowercase();
    let size = asset.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
    if size == 0 || size > MAX_EXE {
        return Err(bad());
    }
    Ok(Release { page: format!("{REPO_URL}/releases/tag/v{version}"), notes: plain(&text("body")), version, url, size, sha256 })
}

/// Описание выпуска без разметки: окну хватает обычного текста.
fn plain(md: &str) -> String {
    let mut out = String::new();
    for line in md.lines() {
        let l = line.trim_end().trim_start_matches('#').trim_start().replace("**", "").replace('`', "");
        let l = match l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
            Some(rest) => format!("•  {rest}"),
            None => l,
        };
        if l.is_empty() && (out.is_empty() || out.ends_with("\n\n")) {
            continue;
        }
        out.push_str(&l);
        out.push('\n');
    }
    out.trim().chars().take(3000).collect()
}

// ───────────────────────────────────────────────────────────── установка

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or("LumaCam");
    exe.with_file_name(format!("{stem}.{suffix}.exe"))
}

pub fn install(rel: &Release, mut progress: impl FnMut(f32)) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("Не нашёл свой файл: {e}"))?;
    let new = sibling(&exe, "new");
    let res = download(rel, &new, &mut progress).and_then(|_| check_runs(&new, &rel.version)).and_then(|_| swap(&exe, &new));
    if res.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    res
}

fn download(rel: &Release, to: &Path, progress: &mut impl FnMut(f32)) -> Result<(), String> {
    use std::io::Write;
    let file = std::fs::File::create(to).map_err(|e| format!("Нет доступа к папке программы ({e}). Скачайте новую версию вручную"))?;
    let mut file = std::io::BufWriter::new(file);
    let mut hash = Sha256::new();
    let mut got = 0u64;
    let mut failed: Option<std::io::Error> = None;
    let rest = rel.url.strip_prefix("https://").unwrap_or("");
    let (host, path) = rest.split_once('/').ok_or("Неверный адрес файла")?;
    let code = https_get(host, &format!("/{path}"), rel.size, |chunk, _| {
        hash.update(chunk);
        got += chunk.len() as u64;
        if failed.is_none() {
            failed = file.write_all(chunk).err();
        }
        progress(got as f32 / rel.size as f32);
    })?;
    if code != 200 {
        return Err(format!("Файл обновления недоступен (ошибка {code})"));
    }
    if let Some(e) = failed.or_else(|| file.flush().err()) {
        return Err(format!("Не удалось записать файл: {e}"));
    }
    if got != rel.size {
        return Err("Файл скачался не полностью — попробуйте ещё раз".into());
    }
    if format!("{:x}", hash.finalize()) != rel.sha256 {
        return Err("Контрольная сумма файла не совпала — обновление не установлено".into());
    }
    Ok(())
}

/// Новая программа должна запуститься на этом компьютере и назвать свою версию.
fn check_runs(exe: &Path, version: &str) -> Result<(), String> {
    use std::io::Read;
    let err = |e: String| format!("Новая версия не запускается на этом компьютере ({e}) — оставил прежнюю");
    let mut child = std::process::Command::new(exe)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| err(e.to_string()))?;
    let t = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => break,
            Ok(Some(s)) => return Err(err(s.to_string())),
            Ok(None) if t.elapsed() > Duration::from_secs(20) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err("не отвечает".into()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(err(e.to_string())),
        }
    }
    let mut out = String::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = s.read_to_string(&mut out);
    }
    if out.trim() == version {
        Ok(())
    } else {
        Err(err(format!("версия «{}» вместо {version}", out.trim())))
    }
}

fn swap(exe: &Path, new: &Path) -> Result<(), String> {
    let old = sibling(exe, "old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|e| format!("Не удалось заменить программу: {e}"))?;
    if let Err(e) = std::fs::rename(new, exe) {
        let back = std::fs::rename(&old, exe);
        return Err(match back {
            Ok(()) => format!("Не удалось заменить программу: {e}. Осталась прежняя версия"),
            Err(_) => format!("Не удалось заменить программу: {e}. Прежняя версия лежит рядом: {}", old.display()),
        });
    }
    Ok(())
}

/// Запустить установленную версию; она подождёт, пока эта закроется и отпустит телефон и порт.
pub fn restart(exe: &Path) -> Result<(), String> {
    std::process::Command::new(exe)
        .args(["--after-update", &std::process::id().to_string()])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Не удалось перезапустить: {e}. Закройте LumaCam и откройте снова"))
}

/// Дождаться выхода прежней копии.
pub fn wait_for_exit(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, 20_000);
            let _ = CloseHandle(h);
        }
    }
}

/// Убрать файлы, оставшиеся от прошлого обновления.
pub fn cleanup() {
    std::thread::spawn(|| {
        let Ok(exe) = std::env::current_exe() else { return };
        for f in [sibling(&exe, "old"), sibling(&exe, "new")] {
            for _ in 0..10 {
                if !f.exists() || std::fs::remove_file(&f).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500)); // прежняя копия ещё закрывается
            }
        }
    });
}

pub fn open_page(url: &str) {
    if url.starts_with(REPO_URL) {
        let _ = std::process::Command::new("explorer").arg(url).spawn();
    }
}

// ───────────────────────────────────────────────────────────── HTTPS средствами Windows

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
        }
    }
}

/// GET по HTTPS (сертификаты и прокси — системные, перенаправления только на https).
/// Больше `limit` байт не принимаем. Тело отдаётся по частям, лишь когда ответ — 200.
fn https_get(host: &str, path: &str, limit: u64, mut body: impl FnMut(&[u8], u64)) -> Result<u32, String> {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;
    let net = |e: windows::core::Error| format!("Нет связи с GitHub (код {})", e.code().0 & 0xFFFF);
    let last = || net(windows::core::Error::from_win32());
    unsafe {
        let agent = HSTRING::from(format!("LumaCam/{VERSION}"));
        let session = Handle(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(last());
        }
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 15_000, 30_000).map_err(net)?;
        let conn = Handle(WinHttpConnect(session.0, &HSTRING::from(host), 443, 0));
        if conn.0.is_null() {
            return Err(last());
        }
        let req = Handle(WinHttpOpenRequest(conn.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err(last());
        }
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(net)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(net)?;
        let (mut code, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut code as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(net)?;
        if code != 200 {
            return Ok(code);
        }
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let mut n = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut n).map_err(net)?;
            if n == 0 {
                return Ok(code);
            }
            total += n as u64;
            if total > limit {
                return Err("GitHub прислал больше данных, чем обещал".into());
            }
            body(&buf[..n as usize], total);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("2.10.0", "2.9.9"));
        assert!(newer("v2.1.1", "2.1.0"));
        assert!(!newer("2.1.0", "2.1.0"));
        assert!(!newer("2.0.9", "2.1.0"));
        assert!(!newer("3.0.0-beta", "2.1.0"));
        assert!(!newer("чепуха", "2.1.0"));
    }

    fn answer(url: &str, digest: &str) -> String {
        serde_json::json!({"tag_name": "v2.5.0", "body": "## Новое\r\n- **быстрее**\r\n\r\n\r\n- `тише`",
            "assets": [{"name": "readme.txt"}, {"name": "LumaCam.exe", "size": 5, "browser_download_url": url, "digest": digest}]})
        .to_string()
    }

    #[test]
    fn release_is_read_and_checked() {
        let good = format!("{REPO_URL}/releases/download/v2.5.0/LumaCam.exe");
        let sum = format!("sha256:{}", "a".repeat(64));
        let r = parse_release(answer(&good, &sum).as_bytes()).unwrap();
        assert_eq!((r.version.as_str(), r.size), ("2.5.0", 5));
        assert_eq!(r.notes, "Новое\n•  быстрее\n\n•  тише");
        // чужой адрес и отсутствие контрольной суммы не принимаем
        assert!(parse_release(answer("https://example.com/LumaCam.exe", &sum).as_bytes()).is_err());
        assert!(parse_release(answer(&good, "").as_bytes()).is_err());
        assert!(parse_release(b"<html>").is_err());
    }

    #[test]
    fn swap_replaces_and_rolls_back() {
        let dir = std::env::temp_dir().join(format!("lumacam-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("LumaCam.exe");
        let new = sibling(&exe, "new");
        std::fs::write(&exe, "старая").unwrap();
        std::fs::write(&new, "новая").unwrap();
        swap(&exe, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "новая");
        assert_eq!(std::fs::read_to_string(sibling(&exe, "old")).unwrap(), "старая");
        // нового файла больше нет — прежний должен остаться на месте
        assert!(swap(&exe, &new).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "новая");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
