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
    let code = https_get(API_HOST, API_PATH, 2 * 1024 * 1024, None, |chunk, _| body.extend_from_slice(chunk))?;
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
    download(rel, &new, &mut progress)?; // начатый файл остаётся: повтор продолжит с того же места
    let res = check_runs(&new, &rel.version).and_then(|_| swap(&exe, &new));
    if res.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    res
}

/// Часть файла с `from` по `to` включительно: код ответа и тело по кускам.
type Fetch<'a> = dyn FnMut(u64, u64, &mut dyn FnMut(&[u8])) -> Result<u32, String> + 'a;

/// Столько раз подряд можно не получить ни байта, прежде чем сдаться.
const EMPTY_TRIES: u32 = 6;
const MIN_PART: u64 = 256 * 1024;

fn download(rel: &Release, to: &Path, progress: &mut impl FnMut(f32)) -> Result<(), String> {
    let rest = rel.url.strip_prefix("https://").unwrap_or("");
    let (host, path) = rest.split_once('/').ok_or("Неверный адрес файла")?;
    let path = format!("/{path}");
    download_parts(
        rel,
        to,
        rel.size,
        &mut |from, till, body| https_get(host, &path, till + 1 - from, Some((from, till)), |chunk, _| body(chunk)),
        &mut |d| std::thread::sleep(d),
        progress,
    )
}

/// Скачать файл, продолжая с места обрыва. Если связь рвётся посреди файла, просим куски
/// поменьше — такие, какие успевают дойти. Начатое остаётся на диске до следующей попытки.
fn download_parts(rel: &Release, to: &Path, mut part: u64, fetch: &mut Fetch, wait: &mut dyn FnMut(Duration), progress: &mut impl FnMut(f32)) -> Result<(), String> {
    use std::io::Write;
    let mut hash = Sha256::new();
    let mut got = 0u64;
    if let Ok(begun) = std::fs::read(to) {
        if (begun.len() as u64) < rel.size {
            hash.update(&begun);
            got = begun.len() as u64;
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(got == 0)
        .append(got > 0)
        .open(to)
        .map_err(|e| format!("Нет доступа к папке программы ({e}). Скачайте новую версию вручную"))?;
    let mut empty = 0;
    while got < rel.size {
        let from = got;
        let till = (from + part.max(MIN_PART)).min(rel.size) - 1;
        let mut failed: Option<std::io::Error> = None;
        let res = fetch(from, till, &mut |chunk| {
            if failed.is_some() {
                return;
            }
            match file.write_all(chunk) {
                Ok(()) => {
                    hash.update(chunk);
                    got += chunk.len() as u64;
                    progress(got as f32 / rel.size as f32);
                }
                Err(e) => failed = Some(e),
            }
        });
        if let Some(e) = failed {
            return Err(format!("Не удалось записать файл: {e}"));
        }
        match res {
            Ok(200 | 206) if got == till + 1 => {
                empty = 0;
                part = part.saturating_mul(2).min(rel.size); // связь держится — можно просить больше
                continue;
            }
            Ok(200 | 206) | Err(_) => {}
            Ok(c @ (408 | 429 | 500..=599)) if empty + 1 >= EMPTY_TRIES => return Err(format!("Файл обновления недоступен (ошибка {c})")),
            Ok(408 | 429 | 500..=599) => {}
            Ok(c) => return Err(format!("Файл обновления недоступен (ошибка {c})")),
        }
        let came = got - from;
        if came > 0 {
            empty = 0;
            part = came.max(MIN_PART); // столько связь выдерживает
            continue;
        }
        empty += 1;
        part = (part / 4).max(MIN_PART);
        if empty >= EMPTY_TRIES {
            let why = res.err().unwrap_or_else(|| "GitHub не прислал ни байта".into());
            return Err(format!(
                "Связь с GitHub обрывается: скачано {} из {} МБ. {why}. Нажмите «Повторить» — загрузка продолжится с этого места",
                got / 1_000_000,
                rel.size / 1_000_000
            ));
        }
        wait(Duration::from_secs(1 << empty.min(4)));
    }
    file.flush().map_err(|e| format!("Не удалось записать файл: {e}"))?;
    drop(file);
    if format!("{:x}", hash.finalize()) != rel.sha256 {
        let _ = std::fs::remove_file(to); // продолжать испорченный файл нельзя
        return Err("Контрольная сумма файла не совпала — обновление не установлено. Попробуйте ещё раз".into());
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
/// Больше `limit` байт не принимаем. Тело отдаётся по частям, лишь когда ответ — 200 или,
/// если просили только часть файла (`range`, границы включительно), 206.
fn https_get(host: &str, path: &str, limit: u64, range: Option<(u64, u64)>, mut body: impl FnMut(&[u8], u64)) -> Result<u32, String> {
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
        // часть файла можно попросить снова, поэтому застрявшую загрузку ждём недолго
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 15_000, if range.is_some() { 12_000 } else { 30_000 }).map_err(net)?;
        let conn = Handle(WinHttpConnect(session.0, &HSTRING::from(host), 443, 0));
        if conn.0.is_null() {
            return Err(last());
        }
        let req = Handle(WinHttpOpenRequest(conn.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err(last());
        }
        if let Some((from, till)) = range {
            let h: Vec<u16> = format!("Range: bytes={from}-{till}").encode_utf16().collect();
            WinHttpAddRequestHeaders(req.0, &h, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE).map_err(net)?;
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
        // ответ 200 на просьбу о середине файла — это файл с начала, его дописывать нельзя
        let whole = range.map_or(true, |(from, _)| from == 0);
        if code != 206 && !(code == 200 && whole) {
            return if code == 200 { Err("GitHub не умеет продолжать загрузку".into()) } else { Ok(code) };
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

    fn demo(data: &[u8]) -> Release {
        Release {
            version: "2.5.0".into(),
            notes: String::new(),
            page: String::new(),
            url: String::new(),
            size: data.len() as u64,
            sha256: format!("{:x}", Sha256::digest(data)),
        }
    }

    fn temp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("lumacam-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    /// Связь, которая рвётся каждые 832 КБ, а порой не даёт и начать.
    #[test]
    fn download_survives_cuts() {
        let data: Vec<u8> = (0..5_000_000u32).map(|i| (i ^ (i >> 7)) as u8).collect();
        let (rel, to) = (demo(&data), temp("cuts"));
        let (mut n, mut waited) = (0, 0);
        let mut fetch = |from: u64, till: u64, body: &mut dyn FnMut(&[u8])| {
            n += 1;
            if n % 4 == 0 {
                return Err("обрыв".to_string());
            }
            let want = &data[from as usize..=till as usize];
            let part = &want[..want.len().min(832 * 1024)];
            part.chunks(50_000).for_each(|c| body(c));
            if part.len() < want.len() { Err("обрыв".into()) } else { Ok(206) }
        };
        let mut last = 0.0;
        download_parts(&rel, &to, rel.size, &mut fetch, &mut |_| waited += 1, &mut |p| { assert!(p >= last); last = p }).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), data);
        assert!(waited > 0 && last == 1.0);
        let _ = std::fs::remove_file(&to);
    }

    #[test]
    fn download_resumes_after_giving_up() {
        let data = vec![7u8; 900_000];
        let (rel, to) = (demo(&data), temp("resume"));
        let mut first = true;
        let e = download_parts(&rel, &to, rel.size, &mut |from, _, body| {
            if std::mem::take(&mut first) { body(&data[from as usize..300_000]) }
            Err("нет связи".into())
        }, &mut |_| {}, &mut |_| {}).unwrap_err();
        assert!(e.contains("Повторить"), "{e}");
        let mut starts = Vec::new();
        download_parts(&rel, &to, rel.size, &mut |from, till, body| {
            starts.push(from);
            body(&data[from as usize..=till as usize]);
            Ok(206)
        }, &mut |_| {}, &mut |_| {}).unwrap();
        assert_eq!(starts[0], 300_000);
        assert_eq!(std::fs::read(&to).unwrap(), data);
        // чужое начало файла не подойдёт по сумме: такой файл удаляется, а не ставится
        std::fs::write(&to, [1u8; 1000]).unwrap();
        assert!(download_parts(&rel, &to, rel.size, &mut |from, till, body| { body(&data[from as usize..=till as usize]); Ok(206) }, &mut |_| {}, &mut |_| {}).is_err());
        assert!(!to.exists());
    }

    /// Нужен интернет: `cargo test --release -- --ignored real_github`
    #[test]
    #[ignore]
    fn real_github_download_in_parts() {
        let rel = latest().unwrap().unwrap();
        let to = temp("real").with_extension("exe");
        let (host, path) = rel.url.strip_prefix("https://").unwrap().split_once('/').unwrap();
        let path = format!("/{path}");
        let mut n = 0;
        // больше 3 МБ за раз не отдаём, как при обрыве
        download_parts(&rel, &to, rel.size, &mut |from, till, body| {
            n += 1;
            let till = till.min(from + 3_000_000);
            https_get(host, &path, till + 1 - from, Some((from, till)), |c, _| body(c))
        }, &mut |_| {}, &mut |_| {}).unwrap();
        println!("запросов: {n}");
        check_runs(&to, &rel.version).unwrap();
        let _ = std::fs::remove_file(&to);
    }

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
