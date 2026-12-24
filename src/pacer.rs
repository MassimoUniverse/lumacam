//! Выравнивание кадров по времени перед выдачей.
//!
//! По Wi-Fi кадры приходят неравномерно (±5 мс и больше), хотя телефон снимал их строго
//! через равные промежутки. Каждый кадр несёт метку времени съёмки — по ней мы и выпускаем
//! кадры наружу: «время съёмки + постоянная поправка». Цена — несколько миллисекунд
//! задержки (ровно столько, сколько составляет разброс сети), зато в OBS и в виртуальной
//! камере кадры идут равномерно, без микрорывков.

use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Item<T> {
    frame: T,
    pts: Option<u64>,
    ready: Instant,
}

pub struct Pacer<T: Send + 'static> {
    tx: Sender<Item<T>>,
    rx: Receiver<Item<T>>,
    pub enabled: Arc<AtomicBool>,
    delay_us: Arc<AtomicU32>,
    reset: Arc<AtomicBool>,
    /// опоздания кадров за последние секунды, мс: медиана, 98-й процентиль, максимум
    lateness: Arc<Mutex<[f32; 3]>>,
}

struct Clock {
    epoch: Instant,
    off: Option<f64>,
    late: f64,
    /// опоздания последних ~10 секунд и запас, который по ним выбран
    hist: VecDeque<f32>,
    margin: f64,
    diag: [f32; 3],
    last_pts: Option<u64>,
    /// когда выпущен предыдущий кадр и обычный шаг между кадрами, с
    last_due: Option<Instant>,
    step: Option<f64>,
    delay_ms: f64,
}

impl Clock {
    /// Когда выпускать кадр со временем съёмки `pts`, готовый в момент `ready`.
    fn due(&mut self, pts: u64, ready: Instant) -> Option<Instant> {
        let t = pts as f64 * 1e-6;
        let r = (ready - self.epoch).as_secs_f64();
        let d = r - t; // часы телефона и ПК разные — важна только разность
        let jumped = self.last_pts.map(|p| !(pts > p && pts - p < 1_000_000)).unwrap_or(false);
        if let (Some(p), false) = (self.last_pts, jumped) {
            let dt = (pts - p) as f64 * 1e-6;
            self.step = Some(self.step.map(|s| s * 0.9 + dt * 0.1).unwrap_or(dt));
        }
        self.last_pts = Some(pts);
        let off = match self.off {
            Some(o) if !jumped && (d - o).abs() <= 0.25 => o,
            _ => {
                // первый кадр или разрыв — синхронизация заново
                self.off = Some(d);
                self.late = 0.004;
                self.hist.clear();
                self.margin = 0.008;
                self.last_due = None;
                self.step = None;
                return None;
            }
        };
        let late = (d - off).max(0.0);
        self.late += (late - self.late) * 0.03;
        // Запас берём по 98-му процентилю опозданий за последние ~10 секунд, а не по среднему.
        // По Wi-Fi и когда видеокарту занимает игра, отдельные кадры опаздывают на 20–30 мс:
        // при малом запасе они выходят пачкой. Редкие выбросы сильнее 98 % запас не раздувают —
        // такой кадр просто выйдет чуть позже, но не вплотную к соседнему (см. ниже).
        if self.hist.len() >= 600 {
            self.hist.pop_front();
        }
        self.hist.push_back(late as f32);
        if self.hist.len() % 8 == 0 || self.hist.len() < 8 {
            let mut v: Vec<f32> = self.hist.iter().copied().collect();
            v.sort_by(|a, b| a.total_cmp(b));
            let p98 = v[(v.len() * 98 / 100).min(v.len() - 1)];
            self.margin = (p98 as f64 * 1.1 + 0.002).clamp(0.003, 0.060);
            self.diag = [v[v.len() / 2] * 1000.0, p98 * 1000.0, v[v.len() - 1] * 1000.0];
        }
        // отслеживаем самое быстрое прохождение; медленно «отпускаем» вверх на случай
        // расхождения часов телефона и компьютера
        let off = d.min(off + 0.00005);
        self.off = Some(off);
        let margin = self.margin;
        self.delay_ms += (margin * 1000.0 - self.delay_ms) * 0.05;
        let mut due = self.epoch + Duration::from_secs_f64((t + off + margin).max(0.0));
        // и даже опоздавший кадр не выпускаем вплотную к предыдущему: приёмник, который
        // забирает «последний кадр» по таймеру, иначе один из двух не увидит
        if let (Some(prev), Some(step)) = (self.last_due, self.step) {
            let min_gap = Duration::from_secs_f64((step * 0.6).min(0.025));
            if due < prev + min_gap {
                due = prev + min_gap;
            }
        }
        self.last_due = Some(due.max(ready));
        Some(due)
    }
}

impl<T: Send + 'static> Pacer<T> {
    pub fn new(mut sink: impl FnMut(T, Option<u64>) + Send + 'static) -> Self {
        let (tx, rx) = bounded::<Item<T>>(8);
        let enabled = Arc::new(AtomicBool::new(true));
        let delay_us = Arc::new(AtomicU32::new(0));
        let reset = Arc::new(AtomicBool::new(false));
        let lateness = Arc::new(Mutex::new([0f32; 3]));
        let (rx2, en, du, rs, lt) = (rx.clone(), enabled.clone(), delay_us.clone(), reset.clone(), lateness.clone());
        let _ = std::thread::Builder::new().name("pacer".into()).spawn(move || {
            let mut clock = Clock { epoch: Instant::now(), off: None, late: 0.004, hist: VecDeque::with_capacity(600), margin: 0.008, diag: [0.0; 3], last_pts: None, last_due: None, step: None, delay_ms: 0.0 };
            while let Ok(item) = rx2.recv() {
                if rs.swap(false, Ordering::Relaxed) {
                    clock.off = None;
                    clock.last_pts = None;
                }
                if let (Some(pts), true) = (item.pts, en.load(Ordering::Relaxed)) {
                    if let Some(due) = clock.due(pts, item.ready) {
                        let now = Instant::now();
                        if due > now {
                            let wait = due - now;
                            if wait > Duration::from_micros(500) && wait < Duration::from_millis(100) {
                                std::thread::sleep(wait);
                            }
                        }
                    }
                    du.store((clock.delay_ms * 1000.0) as u32, Ordering::Relaxed);
                    if let Ok(mut l) = lt.try_lock() {
                        *l = clock.diag;
                    }
                }
                sink(item.frame, item.pts);
            }
        });
        Self { tx, rx, enabled, delay_us, reset, lateness }
    }

    pub fn submit(&self, frame: T, pts: Option<u64>) {
        let mut item = Item { frame, pts, ready: Instant::now() };
        loop {
            match self.tx.try_send(item) {
                Ok(()) => return,
                Err(TrySendError::Full(back)) => {
                    // выдача не успевает — выбрасываем самый старый кадр
                    let _ = self.rx.try_recv();
                    item = back;
                }
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
    }

    pub fn reset(&self) {
        self.reset.store(true, Ordering::Relaxed);
    }

    /// Опоздания кадров за последние секунды, мс: медиана, 98-й процентиль, максимум.
    pub fn lateness(&self) -> [f32; 3] {
        self.lateness.lock().map(|l| *l).unwrap_or([0.0; 3])
    }

    /// Сколько задержки добавляет выравнивание, мс.
    pub fn delay_ms(&self) -> f32 {
        self.delay_us.load(Ordering::Relaxed) as f32 / 1000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn evens_out_jitter() {
        let times = Arc::new(Mutex::new(Vec::new()));
        let t2 = times.clone();
        let pacer = Pacer::new(move |_: u32, _| t2.lock().unwrap().push(Instant::now()));
        let start = Instant::now();
        let mut seed = 12345u32;
        for i in 0..150u32 {
            // кадры «сняты» каждые 16.667 мс, а приходят с разбросом до 8 мс
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let jitter = (seed >> 16) % 8000;
            let arrive = start + Duration::from_micros(i as u64 * 16667 + jitter as u64);
            let now = Instant::now();
            if arrive > now {
                std::thread::sleep(arrive - now);
            }
            pacer.submit(i, Some(1_000_000 + i as u64 * 16667));
        }
        std::thread::sleep(Duration::from_millis(80));
        let t = times.lock().unwrap();
        assert!(t.len() >= 145, "выдано {}", t.len());
        let gaps: Vec<f64> = t.windows(2).skip(60).map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0).collect();
        let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
        let dev = (gaps.iter().map(|g| (g - mean).powi(2)).sum::<f64>() / gaps.len() as f64).sqrt();
        assert!((mean - 16.667).abs() < 0.5, "средний интервал {mean:.2}");
        assert!(dev < 1.5, "разброс {dev:.2} мс");
    }
}
