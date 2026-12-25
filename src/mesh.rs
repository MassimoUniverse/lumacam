//! Точки лица: 478 точек (MediaPipe Face Mesh V2) на вырезанном и выпрямленном лице,
//! и всё, что из них нужно эффектам: маски кожи, губ, глаз и зубов, опорные места.
//!
//! Модель считает ~15 мс, поэтому живёт в своём потоке. Видео её не ждёт: берёт последний
//! результат и сдвигает его туда, куда лицо успело уехать.

use crossbeam_channel::{bounded, Receiver, Sender};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tract_onnx::prelude::*;

static MODEL: &[u8] = include_bytes!("../models/face_landmarks_478.onnx");

/// Сторона квадрата, на котором считает модель.
pub const SIDE: usize = 256;
pub const POINTS: usize = 478;

type Plan = Arc<TypedRunnableModel>;

pub struct Mesh {
    plan: Plan,
}

impl Mesh {
    pub fn load() -> Result<Self, String> {
        let mut cursor = std::io::Cursor::new(MODEL);
        let onnx = tract_onnx::onnx().with_ignore_output_shapes(true);
        let mut proto = onnx.proto_model_for_read(&mut cursor).map_err(|e| format!("{e:#}"))?;
        if let Some(g) = proto.graph.as_mut() {
            g.value_info.clear();
        }
        let plan = onnx
            .model_for_proto_model(&proto)
            .and_then(|m| m.with_input_fact(0, f32::fact([1, SIDE, SIDE, 3]).into()))
            .and_then(|m| m.into_optimized())
            .and_then(|m| m.into_runnable())
            .map_err(|e| format!("{e:#}"))?;
        Ok(Self { plan })
    }

    /// RGBA SIDE×SIDE → точки в долях квадрата и уверенность, что это лицо (0..1).
    pub fn run(&self, rgba: &[u8]) -> Result<(Vec<[f32; 2]>, f32), String> {
        if rgba.len() < SIDE * SIDE * 4 {
            return Err("вырезка лица меньше ожидаемой".into());
        }
        let mut data = Vec::with_capacity(SIDE * SIDE * 3);
        for px in rgba.chunks_exact(4).take(SIDE * SIDE) {
            data.extend([px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0]);
        }
        let input = Tensor::from_shape(&[1, SIDE, SIDE, 3], &data).map_err(|e| e.to_string())?;
        let out = self.plan.run(tvec!(input.into())).map_err(|e| format!("{e:#}"))?;
        let mut pts = Vec::new();
        let mut score = None;
        for t in out.iter() {
            let Ok(view) = t.to_plain_array_view::<f32>() else { continue };
            let v: Vec<f32> = view.iter().copied().collect();
            if v.len() == POINTS * 3 {
                pts = v.chunks_exact(3).map(|p| [p[0] / SIDE as f32, p[1] / SIDE as f32]).collect();
            } else if v.len() == 1 && score.is_none() {
                score = Some(v[0]);
            }
        }
        if pts.len() != POINTS {
            return Err("неожиданный ответ модели точек лица".into());
        }
        let s = score.unwrap_or(0.0);
        // выход бывает и готовой вероятностью, и логитом
        let p = if (0.0..=1.0).contains(&s) { s } else { 1.0 / (1.0 + (-s).exp()) };
        Ok((pts, p))
    }
}

/// Повёрнутый квадрат вокруг лица, в пикселях повёрнутого кадра телефона.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roi {
    pub c: [f32; 2],
    pub side: f32,
    pub cos: f32,
    pub sin: f32,
}

impl Roi {
    /// Из рамки детектора (в долях кадра w×h).
    pub fn from_box(f: &[f32; 4], w: f32, h: f32) -> Self {
        Self { c: [(f[0] + f[2] * 0.5) * w, (f[1] + f[3] * 0.5) * h], side: 1.5 * (f[2] * w).max(f[3] * h), cos: 1.0, sin: 0.0 }
    }

    /// Из найденных точек: выпрямляем по линии глаз, чтобы наклон головы не мешал модели.
    pub fn from_points(p: &[[f32; 2]]) -> Self {
        let (dx, dy) = (p[263][0] - p[33][0], p[263][1] - p[33][1]);
        // в профиль глаза сливаются — тогда наклон берём по вертикали лица
        let (vx, vy) = (p[152][0] - p[10][0], p[152][1] - p[10][1]);
        let (hx, hy) = (dx + vy, dy - vx);
        let n = (hx * hx + hy * hy).sqrt().max(1e-3);
        let (cos, sin) = (hx / n, hy / n);
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        for i in OVAL {
            let q = p[*i];
            let r = [q[0] * cos + q[1] * sin, -q[0] * sin + q[1] * cos];
            for k in 0..2 {
                lo[k] = lo[k].min(r[k]);
                hi[k] = hi[k].max(r[k]);
            }
        }
        let m = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5];
        Self {
            c: [m[0] * cos - m[1] * sin, m[0] * sin + m[1] * cos],
            side: 1.5 * (hi[0] - lo[0]).max(hi[1] - lo[1]).max(8.0),
            cos,
            sin,
        }
    }

    /// Доли квадрата → пиксели кадра.
    pub fn to_px(&self, t: [f32; 2]) -> [f32; 2] {
        let (x, y) = ((t[0] - 0.5) * self.side, (t[1] - 0.5) * self.side);
        [self.c[0] + x * self.cos - y * self.sin, self.c[1] + x * self.sin + y * self.cos]
    }

    pub fn to_local(&self, p: [f32; 2]) -> [f32; 2] {
        let (x, y) = (p[0] - self.c[0], p[1] - self.c[1]);
        [0.5 + (x * self.cos + y * self.sin) / self.side, 0.5 + (-x * self.sin + y * self.cos) / self.side]
    }

    /// Матрица «доли выходного кадра → доли квадрата»: [a, b, c, d], [сдвиг x, сдвиг y].
    /// crop и dst — как у геометрии кадра, (w, h) — размер повёрнутого кадра телефона.
    pub fn from_out(&self, crop: &[f32; 4], dst: &[f32; 4], w: f32, h: f32) -> ([f32; 4], [f32; 2]) {
        let (kx, ky) = (crop[2] / dst[2] * w, crop[3] / dst[3] * h);
        let o = self.to_local([(crop[0] - dst[0] * crop[2] / dst[2]) * w, (crop[1] - dst[1] * crop[3] / dst[3]) * h]);
        ([kx * self.cos / self.side, ky * self.sin / self.side, -kx * self.sin / self.side, ky * self.cos / self.side], o)
    }
}

pub const OVAL: &[usize] = &[
    10, 338, 297, 332, 284, 251, 389, 356, 454, 323, 361, 288, 397, 365, 379, 378, 400, 377, 152, 148, 176, 149, 150, 136, 172, 58, 132, 93, 234, 127,
    162, 21, 54, 103, 67, 109,
];
const LIPS: &[usize] = &[61, 146, 91, 181, 84, 17, 314, 405, 321, 375, 291, 409, 270, 269, 267, 0, 37, 39, 40, 185];
const MOUTH: &[usize] = &[78, 95, 88, 178, 87, 14, 317, 402, 318, 324, 308, 415, 310, 311, 312, 13, 82, 81, 80, 191];
const EYE_R: &[usize] = &[33, 7, 163, 144, 145, 153, 154, 155, 133, 173, 157, 158, 159, 160, 161, 246];
const EYE_L: &[usize] = &[263, 249, 390, 373, 374, 380, 381, 382, 362, 398, 384, 385, 386, 387, 388, 466];
const BROW_R: &[usize] = &[70, 63, 105, 66, 107, 55, 65, 52, 53, 46];
const BROW_L: &[usize] = &[300, 293, 334, 296, 336, 285, 295, 282, 283, 276];

/// Всё, что шейдеру нужно знать об одном лице. Координаты — в долях квадрата `roi`.
#[derive(Clone, Debug)]
pub struct Look {
    pub id: u64,
    pub t: f64,
    pub roi: Roi,
    /// скорость лица, пиксели в секунду
    pub vel: [f32; 2],
    /// SIDE×SIDE RGBA: кожа, губы, глаза, открытый рот
    pub mask: Arc<Vec<u8>>,
    pub seq: u64,
    /// средний цвет кожи до цветокоррекции
    pub skin: [f32; 3],
    /// центр и радиус
    pub eyes: [[f32; 3]; 2],
    pub nose: [f32; 3],
    /// центр и полуоси
    pub under: [[f32; 4]; 2],
    pub blush: [[f32; 4]; 2],
    /// точки челюсти: по три с каждой стороны, сверху вниз
    pub jaw: [[f32; 2]; 6],
    /// 1 — лицо смотрит в камеру, 0 — в профиль
    pub front: f32,
}

/// Залить многоугольник (доли квадрата) со сглаженными краями; значения складываются по максимуму.
fn fill(buf: &mut [f32], poly: &[[f32; 2]]) {
    const SUB: usize = 4;
    let n = SIDE as f32;
    let (lo, hi) = poly.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[1]), b.max(p[1])));
    let (y0, y1) = ((lo * n).floor().max(0.0) as usize, ((hi * n).ceil().max(0.0) as usize).min(SIDE));
    let mut row = [0f32; SIDE];
    let mut xs: Vec<f32> = Vec::with_capacity(8);
    for y in y0..y1 {
        row.fill(0.0);
        for s in 0..SUB {
            let yy = (y as f32 + (s as f32 + 0.5) / SUB as f32) / n;
            xs.clear();
            for i in 0..poly.len() {
                let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
                if (a[1] <= yy) != (b[1] <= yy) {
                    xs.push((a[0] + (yy - a[1]) / (b[1] - a[1]) * (b[0] - a[0])) * n);
                }
            }
            xs.sort_by(|a, b| a.total_cmp(b));
            for p in xs.chunks_exact(2) {
                let (x0, x1) = (p[0].clamp(0.0, n), p[1].clamp(0.0, n));
                for x in x0 as usize..(x1.ceil() as usize).min(SIDE) {
                    let cover = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                    row[x] += cover / SUB as f32;
                }
            }
        }
        for (d, v) in buf[y * SIDE..(y + 1) * SIDE].iter_mut().zip(row) {
            *d = d.max(v.min(1.0));
        }
    }
}

/// Два прохода усреднения — мягкий край шириной около 2r.
fn soften(buf: &mut Vec<f32>, r: usize) {
    let k = 1.0 / (2 * r + 1) as f32;
    let mut tmp = vec![0f32; SIDE * SIDE];
    for vertical in [false, true, false, true] {
        for a in 0..SIDE {
            let at = |i: usize| if vertical { i * SIDE + a } else { a * SIDE + i };
            let get = |i: isize| buf[at(i.clamp(0, SIDE as isize - 1) as usize)];
            let mut sum: f32 = (-(r as isize)..=r as isize).map(get).sum();
            for i in 0..SIDE as isize {
                tmp[at(i as usize)] = sum * k;
                sum += get(i + r as isize + 1) - get(i - r as isize);
            }
        }
        std::mem::swap(buf, &mut tmp);
    }
}

/// Разложить точки (в долях квадрата) на маски и опорные места.
fn describe(p: &[[f32; 2]]) -> Look {
    let poly = |ix: &[usize]| -> Vec<[f32; 2]> { ix.iter().map(|i| p[*i]).collect() };
    // тот же контур, раздвинутый от своего центра
    let grown = |ix: &[usize], kx: f32, ky: f32| -> Vec<[f32; 2]> {
        let v = poly(ix);
        let n = v.len() as f32;
        let c = v.iter().fold([0.0f32; 2], |a, q| [a[0] + q[0] / n, a[1] + q[1] / n]);
        v.iter().map(|q| [c[0] + (q[0] - c[0]) * kx, c[1] + (q[1] - c[1]) * ky]).collect()
    };
    let n = SIDE * SIDE;
    let mut skin = vec![0f32; n];
    fill(&mut skin, &poly(OVAL));
    let mut holes = vec![0f32; n];
    for ix in [EYE_R, EYE_L] {
        fill(&mut holes, &grown(ix, 1.25, 1.9));
    }
    for ix in [BROW_R, BROW_L] {
        fill(&mut holes, &grown(ix, 1.08, 1.3));
    }
    fill(&mut holes, &grown(LIPS, 1.08, 1.12));
    soften(&mut skin, 5);
    soften(&mut holes, 2);
    let (mut lips, mut mouth, mut eyes) = (vec![0f32; n], vec![0f32; n], vec![0f32; n]);
    fill(&mut lips, &poly(LIPS));
    fill(&mut mouth, &poly(MOUTH));
    fill(&mut eyes, &poly(EYE_R));
    fill(&mut eyes, &poly(EYE_L));
    soften(&mut lips, 1);
    soften(&mut mouth, 1);
    soften(&mut eyes, 1);
    let mut mask = vec![0u8; n * 4];
    for i in 0..n {
        let s = skin[i] * (1.0 - holes[i]);
        let m = mouth[i];
        for (k, v) in [s, lips[i] * (1.0 - m), eyes[i], m].into_iter().enumerate() {
            mask[i * 4 + k] = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }

    let dist = |a: usize, b: usize| ((p[a][0] - p[b][0]).powi(2) + (p[a][1] - p[b][1]).powi(2)).sqrt();
    let mid = |a: usize, b: usize| [(p[a][0] + p[b][0]) * 0.5, (p[a][1] + p[b][1]) * 0.5];
    let eye = |out: usize, inn: usize, up: usize, down: usize| {
        let (h, v) = (mid(out, inn), mid(up, down));
        [(h[0] + v[0]) * 0.5, (h[1] + v[1]) * 0.5, dist(out, inn) * 1.15]
    };
    let under = |lid: usize, low: usize, out: usize, inn: usize| {
        let c = mid(lid, low);
        [c[0], c[1], dist(out, inn) * 0.62, (dist(lid, low) * 0.75).max(0.012)]
    };
    // щёки: по внешней стороне от крыла носа, размер — от видимой ширины этой половины лица
    let (left, right) = ((p[1][0] - p[234][0]).abs(), (p[454][0] - p[1][0]).abs());
    let cheek = |a: usize, b: usize, half: f32| {
        let c = mid(a, b);
        [c[0], c[1], (half * 0.42).max(0.01), 0.075]
    };
    let turn = left.min(right) / left.max(right).max(1e-3);
    let k = ((turn - 0.22) / 0.33).clamp(0.0, 1.0);
    Look {
        id: 0,
        t: 0.0,
        roi: Roi { c: [0.0; 2], side: 1.0, cos: 1.0, sin: 0.0 },
        vel: [0.0; 2],
        mask: Arc::new(mask),
        seq: 0,
        skin: [0.0; 3],
        eyes: [eye(33, 133, 159, 145), eye(263, 362, 386, 374)],
        nose: [p[4][0], (p[4][1] + p[2][1]) * 0.5, dist(129, 358) * 1.05],
        under: [under(145, 119, 33, 133), under(374, 348, 263, 362)],
        blush: [cheek(50, 117, left), cheek(280, 346, right)],
        jaw: [p[132], p[172], p[150], p[361], p[397], p[379]],
        front: k * k * (3.0 - 2.0 * k),
    }
}

// ───────────────────────────────────────────────────────────── фоновый поток
struct Job {
    id: u64,
    roi: Roi,
    rgba: Vec<u8>,
    t: f64,
}

/// Прошлые точки лица — для сглаживания дрожания.
struct Past {
    p: Vec<[f32; 2]>,
    vel: [f32; 2],
    t: f64,
}

/// Дрожание гасим, движение пропускаем: чем быстрее едет точка, тем слабее сглаживание.
fn steady(past: &Past, new: &[[f32; 2]], side: f32, t: f64) -> (Vec<[f32; 2]>, [f32; 2]) {
    let dt = ((t - past.t) as f32).clamp(0.005, 0.5);
    let n = new.len() as f32;
    let shift = new.iter().zip(&past.p).fold([0.0f32; 2], |a, (q, o)| [a[0] + (q[0] - o[0]) / n, a[1] + (q[1] - o[1]) / n]);
    let out = new
        .iter()
        .zip(&past.p)
        .map(|(q, o)| {
            let (dx, dy) = (q[0] - o[0], q[1] - o[1]);
            let speed = (dx * dx + dy * dy).sqrt() / side / dt;
            let cutoff = 1.5 + 30.0 * speed; // Гц
            let a = 1.0 / (1.0 + 1.0 / (std::f32::consts::TAU * cutoff * dt));
            [o[0] + dx * a, o[1] + dy * a]
        })
        .collect();
    let v = [shift[0] / dt, shift[1] / dt];
    (out, [past.vel[0] * 0.4 + v[0] * 0.6, past.vel[1] * 0.4 + v[1] * 0.6])
}

#[derive(Default)]
pub struct MeshState {
    pub looks: HashMap<u64, Look>,
    /// лица, в которых модель не уверена, и рамка по её же точкам — с ней вторая попытка обычно удаётся
    pub lost: Vec<(u64, Option<Roi>)>,
    pub ms: f32,
    pub error: String,
}

pub struct Tracker {
    tx: Sender<Job>,
    busy: Arc<AtomicBool>,
    state: Arc<Mutex<MeshState>>,
    tracks: Vec<Track>,
    next_id: u64,
    last_job: f64,
}

struct Track {
    id: u64,
    seen: f64,
    /// куда смотреть, пока точек ещё нет
    start: Roi,
    /// плавное появление и исчезновение, 0..1
    alpha: f32,
    asked: f64,
    /// неудачные попытки подряд и уточнённая рамка для следующей
    tries: u32,
    hint: Option<Roi>,
}

impl Track {
    /// Куда смотреть, пока лицо не «схватилось»: уточнённая рамка либо рамка детектора чуть другого размера.
    fn guess(&self) -> Roi {
        let mut r = self.hint.unwrap_or(self.start);
        if self.hint.is_none() {
            r.side *= [1.0, 0.85, 1.15][(self.tries / 4 % 3) as usize];
        }
        r
    }
}

/// Лицо, готовое к отрисовке: квадрат уже сдвинут на место в текущем кадре.
#[derive(Clone, Debug)]
pub struct Shown {
    pub look: Look,
    pub alpha: f32,
}

pub const MAX_FACES: usize = 2;

impl Tracker {
    pub fn start() -> Self {
        let (tx, rx) = bounded::<Job>(1);
        let state = Arc::new(Mutex::new(MeshState::default()));
        let busy = Arc::new(AtomicBool::new(false));
        let (st, b) = (state.clone(), busy.clone());
        let _ = std::thread::Builder::new().name("face-mesh".into()).spawn(move || worker(rx, st, b));
        Self { tx, busy, state, tracks: Vec::new(), next_id: 1, last_job: -1.0 }
    }

    pub fn reset(&mut self) {
        self.tracks.clear();
        let mut s = self.state.lock();
        s.looks.clear();
        s.lost.clear();
    }

    pub fn info(&self) -> (f32, String) {
        let s = self.state.lock();
        (s.ms, s.error.clone())
    }

    /// Обновить список лиц по детектору (доли повёрнутого кадра w×h).
    /// Возвращает лица для отрисовки и вырезку, которую нужно снять с этого кадра.
    pub fn update(&mut self, faces: &[[f32; 4]], w: f32, h: f32, now: f64, dt: f32) -> (Vec<Shown>, Option<(u64, Roi)>) {
        let mut st = self.state.lock();
        if !st.error.is_empty() {
            return (Vec::new(), None);
        }
        for (id, hint) in std::mem::take(&mut st.lost) {
            if let Some(t) = self.tracks.iter_mut().find(|t| t.id == id) {
                t.tries += 1;
                t.hint = hint.filter(|_| t.tries % 4 != 0);
            }
        }
        for f in faces.iter().take(MAX_FACES) {
            let b = Roi::from_box(f, w, h);
            let near = |t: &Track| {
                let r = st.looks.get(&t.id).map(|l| l.roi).unwrap_or(t.start);
                let d = ((r.c[0] - b.c[0]).powi(2) + (r.c[1] - b.c[1]).powi(2)).sqrt();
                d < 0.35 * r.side.max(b.side) && r.side < 2.2 * b.side && b.side < 2.2 * r.side
            };
            match self.tracks.iter().position(near) {
                Some(i) => {
                    self.tracks[i].seen = now;
                    self.tracks[i].start = b;
                }
                None if self.tracks.len() < MAX_FACES => {
                    self.tracks.push(Track { id: self.next_id, seen: now, start: b, alpha: 0.0, asked: -1.0, tries: 0, hint: None });
                    self.next_id += 1;
                }
                None => {}
            }
        }
        let mut shown = Vec::new();
        for t in self.tracks.iter_mut() {
            let live = now - t.seen < 0.7;
            let look = st.looks.get(&t.id).filter(|l| now - l.t < 0.4);
            let goal = if live && look.is_some() { 1.0 } else { 0.0 };
            t.alpha += (goal - t.alpha) * (1.0 - (-dt / 0.09).exp());
            if let Some(l) = look {
                t.tries = 0;
                t.hint = None;
                let mut l = l.clone();
                // лицо успело сдвинуться, пока модель считала
                let k = ((now - l.t) as f32).clamp(0.0, 0.09);
                l.roi.c[0] += l.vel[0] * k;
                l.roi.c[1] += l.vel[1] * k;
                shown.push(Shown { look: l, alpha: t.alpha });
            }
        }
        self.tracks.retain(|t| now - t.seen < 0.7 || t.alpha > 0.03);
        let alive: Vec<u64> = self.tracks.iter().map(|t| t.id).collect();
        st.looks.retain(|id, _| alive.contains(id));
        drop(st);

        // следующая вырезка: по очереди, 30 раз в секунду на лицо
        let gap = 0.029 / self.tracks.len().max(1) as f64;
        let mut job = None;
        if now - self.last_job >= gap && !self.busy.load(Ordering::Acquire) {
            if let Some(t) = self.tracks.iter_mut().filter(|t| now - t.seen < 0.7 && (t.tries < 12 || now - t.asked > 0.4)).min_by(|a, b| a.asked.total_cmp(&b.asked)) {
                let roi = shown.iter().find(|s| s.look.id == t.id).map(|s| s.look.roi).unwrap_or_else(|| t.guess());
                t.asked = now;
                self.last_job = now;
                job = Some((t.id, roi));
            }
        }
        (shown, job)
    }

    pub fn submit(&self, id: u64, roi: Roi, rgba: Vec<u8>, t: f64) {
        self.busy.store(true, Ordering::Release);
        if self.tx.try_send(Job { id, roi, rgba, t }).is_err() {
            self.busy.store(false, Ordering::Release);
        }
    }
}

fn worker(rx: Receiver<Job>, state: Arc<Mutex<MeshState>>, busy: Arc<AtomicBool>) {
    let mut model: Option<Mesh> = None;
    let mut past: HashMap<u64, Past> = HashMap::new();
    let mut seq = 0u64;
    while let Ok(j) = rx.recv() {
        let t0 = std::time::Instant::now();
        let mut hint = None;
        let res = (|| -> Result<Option<Look>, String> {
            if model.is_none() {
                model = Some(Mesh::load()?);
            }
            let (pts, score) = model.as_ref().unwrap().run(&j.rgba)?;
            let px: Vec<[f32; 2]> = pts.iter().map(|p| j.roi.to_px(*p)).collect();
            // уже найденное лицо отпускаем не сразу: рука у рта или волосы сбивают уверенность
            if score < if past.contains_key(&j.id) { 0.25 } else { 0.5 } {
                let r = Roi::from_points(&px);
                hint = (score > 0.02 && r.side > j.roi.side * 0.4 && r.side < j.roi.side * 1.6).then_some(r);
                return Ok(None);
            }
            let (px, vel) = match past.get(&j.id).filter(|p| j.t - p.t < 0.3) {
                Some(p) => steady(p, &px, j.roi.side, j.t),
                None => (px, [0.0; 2]),
            };
            let roi = Roi::from_points(&px);
            let local: Vec<[f32; 2]> = px.iter().map(|p| roi.to_local(*p)).collect();
            let mut look = describe(&local);
            look.skin = describe_tone(&pts, &j.rgba);
            past.retain(|_, p| j.t - p.t < 2.0);
            if let Some(prev) = state.lock().looks.get(&j.id) {
                for k in 0..3 {
                    look.skin[k] = prev.skin[k] * 0.9 + look.skin[k] * 0.1;
                }
            }
            past.insert(j.id, Past { p: px, vel, t: j.t });
            seq += 1;
            Ok(Some(Look { id: j.id, t: j.t, roi, vel, seq, ..look }))
        })();
        let mut s = state.lock();
        s.ms = t0.elapsed().as_secs_f32() * 1000.0;
        match res {
            Ok(Some(l)) => {
                s.looks.insert(j.id, l);
            }
            Ok(None) => {
                s.looks.remove(&j.id);
                s.lost.push((j.id, hint));
                past.remove(&j.id);
            }
            Err(e) => s.error = format!("Точки лица не определяются: {e}"),
        }
        drop(s);
        busy.store(false, Ordering::Release);
    }
}

/// Средний цвет кожи: щёки, лоб и нос — без маски, по небольшим квадратам вокруг точек.
fn describe_tone(p: &[[f32; 2]], rgba: &[u8]) -> [f32; 3] {
    let mut v: Vec<[f32; 3]> = Vec::new();
    for i in [50usize, 280, 205, 425, 151, 9, 5, 117, 346, 187, 411] {
        let (cx, cy) = ((p[i][0] * SIDE as f32) as i32, (p[i][1] * SIDE as f32) as i32);
        for y in cy - 3..=cy + 3 {
            for x in cx - 3..=cx + 3 {
                if (0..SIDE as i32).contains(&x) && (0..SIDE as i32).contains(&y) {
                    let o = (y as usize * SIDE + x as usize) * 4;
                    v.push([rgba[o] as f32 / 255.0, rgba[o + 1] as f32 / 255.0, rgba[o + 2] as f32 / 255.0]);
                }
            }
        }
    }
    if v.len() < 30 {
        return [0.7, 0.55, 0.48];
    }
    // середина по яркости: блики и тени (волосы, оправа) не участвуют
    v.sort_by(|a, b| (a[0] + a[1] + a[2]).total_cmp(&(b[0] + b[1] + b[2])));
    let m = &v[v.len() * 3 / 10..v.len() * 8 / 10];
    let n = m.len() as f32;
    m.iter().fold([0.0; 3], |a, c| [a[0] + c[0] / n, a[1] + c[1] / n, a[2] + c[2] / n])
}

/// `--mesh-test лицо.rgba выход.txt` — точки и время счёта.
pub fn self_test(path: &str, out: &str) -> Result<String, String> {
    let px = std::fs::read(path).map_err(|e| e.to_string())?;
    let t = std::time::Instant::now();
    let m = Mesh::load()?;
    let load = t.elapsed().as_millis();
    let (pts, p) = m.run(&px)?;
    let mut ms: Vec<f32> = (0..40)
        .map(|_| {
            let t = std::time::Instant::now();
            let _ = m.run(&px);
            t.elapsed().as_secs_f32() * 1000.0
        })
        .collect();
    ms.sort_by(|a, b| a.total_cmp(b));
    let text: String = pts.iter().map(|p| format!("{:.5} {:.5}\n", p[0], p[1])).collect();
    std::fs::write(out, text).map_err(|e| e.to_string())?;
    Ok(format!("загрузка {load} мс, уверенность {p:.3}, счёт {:.1} мс (худший {:.1})", ms[20], ms[39]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roi_round_trip() {
        let r = Roi { c: [300.0, 200.0], side: 180.0, cos: 0.6, sin: 0.8 };
        for t in [[0.0, 0.0], [0.3, 0.9], [1.0, 0.5]] {
            let q = r.to_local(r.to_px(t));
            assert!((q[0] - t[0]).abs() < 1e-4 && (q[1] - t[1]).abs() < 1e-4);
        }
    }

    #[test]
    fn output_matrix_matches_geometry() {
        // выходной кадр показывает правую нижнюю часть повёрнутого кадра 1920×1080, с полями по бокам
        let r = Roi { c: [1200.0, 700.0], side: 400.0, cos: 0.8, sin: -0.6 };
        let (crop, dst) = ([0.4, 0.3, 0.5, 0.6], [0.1, 0.0, 0.8, 1.0]);
        let (m, o) = r.from_out(&crop, &dst, 1920.0, 1080.0);
        for uv in [[0.1f32, 0.0f32], [0.5, 0.5], [0.77, 0.21]] {
            let p = [((uv[0] - dst[0]) / dst[2] * crop[2] + crop[0]) * 1920.0, ((uv[1] - dst[1]) / dst[3] * crop[3] + crop[1]) * 1080.0];
            let want = r.to_local(p);
            let got = [m[0] * uv[0] + m[1] * uv[1] + o[0], m[2] * uv[0] + m[3] * uv[1] + o[1]];
            assert!((want[0] - got[0]).abs() < 1e-3 && (want[1] - got[1]).abs() < 1e-3, "{want:?} {got:?}");
        }
    }

    #[test]
    fn polygon_fill_covers_inside_only() {
        let mut b = vec![0f32; SIDE * SIDE];
        fill(&mut b, &[[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]]);
        assert_eq!(b[128 * SIDE + 128], 1.0);
        assert_eq!(b[128 * SIDE + 20], 0.0);
        let area: f32 = b.iter().sum::<f32>() / (SIDE * SIDE) as f32;
        assert!((area - 0.25).abs() < 0.003, "{area}");
        soften(&mut b, 5);
        assert!((b.iter().sum::<f32>() / (SIDE * SIDE) as f32 - 0.25).abs() < 0.003);
        assert!(b[128 * SIDE + 64] > 0.3 && b[128 * SIDE + 64] < 0.7);
    }

    #[test]
    fn jitter_is_damped_and_motion_is_kept() {
        let base = vec![[100.0f32, 100.0f32]; POINTS];
        let past = Past { p: base.clone(), vel: [0.0; 2], t: 0.0 };
        let near: Vec<_> = base.iter().map(|p| [p[0] + 0.3, p[1]]).collect();
        let (a, _) = steady(&past, &near, 300.0, 0.033);
        assert!(a[0][0] - 100.0 < 0.15); // дрожь на треть пикселя гасится больше чем вдвое
        let far: Vec<_> = base.iter().map(|p| [p[0] + 30.0, p[1]]).collect();
        let (b, v) = steady(&past, &far, 300.0, 0.033);
        assert!(b[0][0] - 100.0 > 27.0); // а движение проходит почти целиком
        assert!(v[0] > 400.0);
    }

    #[test]
    fn model_loads_and_rejects_noise() {
        let m = Mesh::load().unwrap();
        let (p, score) = m.run(&vec![127u8; SIDE * SIDE * 4]).unwrap();
        assert_eq!(p.len(), POINTS);
        assert!(score < 0.5, "{score}");
    }
}
