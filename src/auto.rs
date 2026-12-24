//! Автоматика и тон: автоэкспозиция, автоуровни, баланс белого, слежение за резкостью,
//! сборка таблицы цвета. Работает по маленькой копии кадра, которую отдаёт видеокарта.
//!
//! Вся тональная коррекция сведена к одной таблице 256×3 — видеокарта применяет её
//! одной выборкой на канал.

use crate::gpu::{FOCUS_H, FOCUS_W, STAT_H, STAT_W};
use crate::settings::Settings;

const SW: usize = STAT_W as usize;
const SH: usize = STAT_H as usize;
const LUMA: [f32; 3] = [0.299, 0.587, 0.114];

pub struct Look {
    pub key: &'static str,
    pub label: &'static str,
    pub temperature: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub fade: f32,
    pub vignette: f32,
    /// оттенок теней и светов, порядок R, G, B
    pub sh_tint: [f32; 3],
    pub hl_tint: [f32; 3],
}

const fn look(key: &'static str, label: &'static str) -> Look {
    Look { key, label, temperature: 0.0, contrast: 0.0, saturation: 0.0, fade: 0.0, vignette: 0.0, sh_tint: [0.0; 3], hl_tint: [0.0; 3] }
}

pub const LOOKS: &[Look] = &[
    look("none", "Без образа"),
    Look { temperature: 0.35, saturation: 0.05, hl_tint: [0.03, 0.0, -0.02], ..look("warm", "Тёплый") },
    Look { temperature: -0.30, contrast: 0.05, sh_tint: [-0.01, 0.0, 0.02], ..look("cool", "Холодный") },
    Look { contrast: 0.15, saturation: -0.08, fade: 0.03, sh_tint: [-0.04, 0.02, 0.05], hl_tint: [0.05, 0.0, -0.05], ..look("cinema", "Кино") },
    Look { contrast: 0.12, saturation: 0.25, ..look("vivid", "Сочный") },
    Look { contrast: -0.10, fade: 0.04, saturation: -0.03, temperature: 0.10, ..look("soft", "Мягкий") },
    Look { fade: 0.07, saturation: -0.15, temperature: 0.25, contrast: -0.05, sh_tint: [0.0, 0.01, 0.03], hl_tint: [0.04, 0.01, -0.04], ..look("vintage", "Винтаж") },
    Look { saturation: -1.0, contrast: 0.10, ..look("bw", "Ч/Б") },
    Look { saturation: -1.0, contrast: 0.35, vignette: 0.30, ..look("noir", "Нуар") },
];

pub fn find_look(key: &str) -> &'static Look {
    LOOKS.iter().find(|l| l.key == key).unwrap_or(&LOOKS[0])
}

// ---------------------------------------------------------------- кривые
/// «Экспозиционная» кривая: наклон g в тенях, 0→0 и 1→1 — без клиппинга.
fn rational(v: f32, g: f32) -> f32 {
    g * v / ((g - 1.0) * v + 1.0)
}

fn scurve(v: f32, c: f32) -> f32 {
    let k = 2f32.powf(c * 1.2);
    let a = v.powf(k);
    let b = (1.0 - v).powf(k);
    a / (a + b + 1e-9)
}

/// Честное умножение канала на k в тенях и средних тонах; к белой точке кривая плавно
/// сходится в (1, 1), поэтому пересвеченное белое остаётся белым.
fn wb_curve(v: f32, k0: f32) -> f32 {
    if (k0 - 1.0).abs() < 0.002 {
        return v;
    }
    let (k, vk, y0, end);
    if k0 > 1.0 {
        k = k0.min(1.6);
        y0 = ((2.5 - k) / 1.5).min(0.9); // чем меньше усиление, тем позже «плечо»
        vk = y0 / k;
        end = 0.25 * (1.0 - y0);
    } else {
        k = k0.max(0.6);
        vk = 0.7;
        y0 = k * vk;
        end = 1.4 * (1.0 - y0);
    }
    if v <= vk {
        return (k * v).clamp(0.0, 1.0);
    }
    let d = 1.0 - vk;
    let t = (v - vk) / d;
    let (t2, t3) = (t * t, t * t * t);
    let out = (2.0 * t3 - 3.0 * t2 + 1.0) * y0 + (t3 - 2.0 * t2 + t) * (k * d) + (-2.0 * t3 + 3.0 * t2) + (t3 - t2) * end;
    out.clamp(0.0, 1.0)
}

pub struct LutParams {
    pub bp: f32,
    pub wp: f32,
    pub gain: f32,
    /// усиления R, G, B
    pub wb: [f32; 3],
    pub contrast: f32,
    pub shadows: f32,
    pub highlights: f32,
    pub fade: f32,
    pub sh_tint: [f32; 3],
    pub hl_tint: [f32; 3],
}

fn normalize_wb(wb: [f32; 3]) -> [f32; 3] {
    let l = wb[0] * LUMA[0] + wb[1] * LUMA[1] + wb[2] * LUMA[2];
    [wb[0] / l, wb[1] / l, wb[2] / l]
}

/// Таблица 256×RGBA: ББ → уровни → экспозиция → тон.
pub fn build_lut(p: &LutParams) -> [u8; 1024] {
    let span = (p.wp - p.bp).max(0.05);
    let wb = normalize_wb(p.wb); // яркость не меняется
    let gain = p.gain.max(0.05);
    let a_sh = p.shadows * if p.shadows > 0.0 { 1.6 } else { 0.8 };
    let b_hl = p.highlights * if p.highlights > 0.0 { 0.8 } else { 1.6 };
    let mut lut = [255u8; 1024];
    for c in 0..3 {
        for i in 0..256 {
            let x = i as f32 / 255.0;
            // оттенок — множитель, поэтому ББ идёт до вычитания «чёрной точки»
            let mut v = ((wb_curve(x, wb[c]) - p.bp) / span).clamp(0.0, 1.0);
            v = rational(v, gain).clamp(0.0, 1.0);
            if p.contrast != 0.0 {
                v = scurve(v, p.contrast);
            }
            if a_sh != 0.0 {
                v += a_sh * v * (1.0 - v).powi(3);
            }
            if b_hl != 0.0 {
                v += b_hl * (1.0 - v) * v.powi(3);
            }
            if p.fade != 0.0 {
                v = p.fade + v * (1.0 - p.fade);
            }
            if p.sh_tint[c] != 0.0 {
                v += p.sh_tint[c] * 6.75 * v * (1.0 - v).powi(2);
            }
            if p.hl_tint[c] != 0.0 {
                v += p.hl_tint[c] * 6.75 * v * v * (1.0 - v);
            }
            lut[i * 4 + c] = (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
    lut
}

fn ease(dt: f32, tau: f32) -> f32 {
    1.0 - (-dt.max(1e-3) / tau.max(1e-3)).exp()
}

// ---------------------------------------------------------------- геометрия
pub struct Geometry {
    pub crop: [f32; 4],
    pub rot: [f32; 4],
    pub dst: [f32; 4],
    pub minify: f32,
}

/// Поворот/зеркало, затем обрезка под формат выхода с ручным зумом и сдвигом.
pub fn geometry(src: (u32, u32), out: (u32, u32), s: &Settings) -> Geometry {
    Framer::default().update(src, out, s, &[], 0.0, 0.033, false).0
}

/// Кадрирование: ручной зум и сдвиг либо «авто-кадр» — плавное слежение за лицом.
#[derive(Default)]
pub struct Framer {
    /// текущая рамка в пикселях повёрнутого кадра: центр x, центр y, высота
    fr: Option<[f32; 3]>,
    moving: bool,
    last_face_t: f64,
}

impl Framer {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// `faces` — лица в долях повёрнутого (и отзеркаленного) кадра телефона, крупные первыми.
    /// Возвращает геометрию и те же лица в долях выходного кадра.
    pub fn update(&mut self, src: (u32, u32), out: (u32, u32), s: &Settings, faces: &[[f32; 4]], now: f64, dt: f32, ai: bool) -> (Geometry, Vec<[f32; 4]>) {
        let rot = s.rotate.rem_euclid(360);
        let (sw, sh) = if rot == 90 || rot == 270 { (src.1 as f32, src.0 as f32) } else { (src.0 as f32, src.1 as f32) };
        let (ow, oh) = (out.0 as f32, out.1 as f32);
        let (ar, dst, dw) = if s.fit_mode == "fit" {
            let ar = sw / sh;
            let (dw, dh) = if ow / oh > ar { (oh * ar, oh) } else { (ow, ow / ar) };
            (ar, [(ow - dw) * 0.5 / ow, (oh - dh) * 0.5 / oh, dw / ow, dh / oh], dw)
        } else {
            (ow / oh, [0.0, 0.0, 1.0, 1.0], ow)
        };
        let mw = sw.min(sh * ar);
        let mh = mw / ar;
        let z = (s.zoom as f32 / 100.0).max(1.0);
        // ---- цель: ручной зум/сдвиг или лицо
        let mut ch_t = mh / z;
        let mut cw_t = ch_t * ar;
        let mut cx_t = sw / 2.0 + s.pan_x as f32 / 100.0 * (sw - cw_t) / 2.0;
        let mut cy_t = sh / 2.0 + s.pan_y as f32 / 100.0 * (sh - ch_t) / 2.0;
        let animated = s.auto_frame && ai;
        if animated {
            if let Some(big) = faces.first() {
                self.last_face_t = now;
                // держим в кадре всех, кто сопоставим по размеру с самым крупным лицом
                let group: Vec<&[f32; 4]> = faces.iter().filter(|f| f[2] * f[3] > 0.45 * big[2] * big[3]).collect();
                let x0 = group.iter().map(|f| f[0]).fold(f32::MAX, f32::min) * sw;
                let x1 = group.iter().map(|f| f[0] + f[2]).fold(0.0, f32::max) * sw;
                let y0 = group.iter().map(|f| f[1]).fold(f32::MAX, f32::min) * sh;
                let y1 = group.iter().map(|f| f[1] + f[3]).fold(0.0, f32::max) * sh;
                let face_h = group.iter().map(|f| f[3]).fold(0.0, f32::max) * sh;
                let ratio = 0.20 + 0.34 * (s.frame_tightness as f32 / 100.0);
                ch_t = (face_h / ratio).max((y1 - y0) * 1.5).max((x1 - x0) * 1.7 / ar);
                ch_t = ch_t.max(mh / 4.0).min(mh / z);
                cw_t = ch_t * ar;
                cx_t = (x0 + x1) / 2.0;
                cy_t = (y0 + y1) / 2.0 + 0.07 * ch_t;
            } else if let (Some(fr), true) = (self.fr, now - self.last_face_t < 1.6) {
                // лицо пропало ненадолго — стоим
                cx_t = fr[0];
                cy_t = fr[1];
                ch_t = fr[2];
                cw_t = ch_t * ar;
            }
        }
        cx_t = cx_t.clamp(cw_t / 2.0, (sw - cw_t / 2.0).max(cw_t / 2.0));
        cy_t = cy_t.clamp(ch_t / 2.0, (sh - ch_t / 2.0).max(ch_t / 2.0));
        let (cx, cy, ch);
        if animated {
            let cur = self.fr.unwrap_or([cx_t, cy_t, ch_t]);
            let (mut x, mut y, mut h) = (cur[0], cur[1], cur[2].min(mh));
            let err = ((cx_t - x).abs() / (h * ar)).max((cy_t - y).abs() / h).max((ch_t / h - 1.0).abs());
            if err > 0.09 {
                self.moving = true;
            }
            if self.moving {
                // мёртвая зона: рамка трогается только при заметном смещении и доезжает до конца
                let a = ease(dt, 0.95 - 0.75 * (s.frame_speed as f32 / 100.0));
                x += (cx_t - x) * a;
                y += (cy_t - y) * a;
                h += (ch_t - h) * a;
                if err < 0.012 {
                    self.moving = false;
                }
            }
            let w = h * ar;
            x = x.clamp(w / 2.0, (sw - w / 2.0).max(w / 2.0));
            y = y.clamp(h / 2.0, (sh - h / 2.0).max(h / 2.0));
            self.fr = Some([x, y, h]);
            cx = x;
            cy = y;
            ch = h;
        } else {
            self.fr = None;
            self.moving = false;
            cx = cx_t;
            cy = cy_t;
            ch = ch_t;
        }
        let cw = ch * ar;
        let (x0f, y0f) = (cx - cw / 2.0, cy - ch / 2.0);
        // матрица: координаты повёрнутого кадра → координаты источника
        let m = match rot {
            90 => [0.0, 1.0, -1.0, 0.0],
            180 => [-1.0, 0.0, 0.0, -1.0],
            270 => [0.0, -1.0, 1.0, 0.0],
            _ => [1.0, 0.0, 0.0, 1.0],
        };
        let fx = if s.mirror { -1.0 } else { 1.0 };
        let fy = if s.flip_v { -1.0 } else { 1.0 };
        let geo = Geometry {
            crop: [x0f / sw, y0f / sh, cw / sw, ch / sh],
            rot: [m[0] * fx, m[1] * fy, m[2] * fx, m[3] * fy],
            dst,
            minify: (cw / dw - 1.0).clamp(0.0, 1.0),
        };
        let mut faces_out = Vec::new();
        for f in faces {
            let bx0 = (((f[0] * sw - x0f) / cw) * dst[2] + dst[0]).max(0.0);
            let by0 = (((f[1] * sh - y0f) / ch) * dst[3] + dst[1]).max(0.0);
            let bx1 = ((((f[0] + f[2]) * sw - x0f) / cw) * dst[2] + dst[0]).min(1.0);
            let by1 = ((((f[1] + f[3]) * sh - y0f) / ch) * dst[3] + dst[1]).min(1.0);
            if (bx1 - bx0) * ow > 12.0 && (by1 - by0) * oh > 12.0 {
                faces_out.push([bx0, by0, bx1 - bx0, by1 - by0]);
            }
        }
        (geo, faces_out)
    }
}

/// Прямоугольник лица в координатах маленькой копии для замеров.
fn stat_rect(f: &[f32; 4]) -> (usize, usize, usize, usize) {
    let x0 = ((f[0] * SW as f32) as usize).min(SW - 2);
    let y0 = ((f[1] * SH as f32) as usize).min(SH - 2);
    let x1 = (((f[0] + f[2]) * SW as f32) as usize).max(x0 + 2).min(SW);
    let y1 = (((f[1] + f[3]) * SH as f32) as usize).max(y0 + 2).min(SH);
    (x0, y0, x1, y1)
}

// ---------------------------------------------------------------- автоматика
#[derive(Clone, Debug, Default)]
pub struct Info {
    pub ev: f32,
    pub wb_r: f32,
    pub wb_b: f32,
    pub focus: u8,
    pub low_light: bool,
    pub gain: f32,
    /// автоуровни: чёрная и белая точки
    pub bp: f32,
    pub wp: f32,
}

pub struct Auto {
    first: bool,
    pub ae_gain: f32,
    pub bp: f32,
    pub wp: f32,
    ae_moving: bool,
    lv_moving: bool,
    pub wb: [f32; 3],
    wb_moving: bool,
    wb_dt: f32,
    wb_pick: Option<(f32, f32)>,
    sharp: f32,
    sharp_peak: f32,
    soft_since: Option<f64>,
    last_af_t: f64,
    af_fails: u32,
    af_check: Option<(f64, f32)>,
    prev_gray: Vec<u8>,
    motion: f32,
    had_face: bool,
    face_gone_t: f64,
    pub hist: [f32; 256],
    /// гистограммы R, G, B для отрисовки
    pub hist_rgb: [[f32; 256]; 3],
    center_w: Vec<f32>,
    /// автоматика просит телефон перефокусироваться
    pub af_request: bool,
    pub af_count: u32,
}

impl Default for Auto {
    fn default() -> Self {
        Self::new()
    }
}

impl Auto {
    pub fn new() -> Self {
        let mut center_w = Vec::with_capacity(SW * SH);
        for y in 0..SH {
            let ys = -1.0 + 2.0 * y as f32 / (SH - 1) as f32;
            for x in 0..SW {
                let xs = -1.0 + 2.0 * x as f32 / (SW - 1) as f32;
                center_w.push(0.35 + 0.65 * (-(xs * xs + ys * ys) / 0.9).exp());
            }
        }
        Self {
            first: true,
            ae_gain: 1.0,
            bp: 0.0,
            wp: 1.0,
            ae_moving: true,
            lv_moving: true,
            wb: [1.0; 3],
            wb_moving: true,
            wb_dt: 0.0,
            wb_pick: None,
            sharp: 0.0,
            sharp_peak: 0.0,
            soft_since: None,
            last_af_t: -1e9,
            af_fails: 0,
            af_check: None,
            prev_gray: Vec::new(),
            motion: 0.0,
            had_face: true, // первое появление лица на старте не считаем
            face_gone_t: 0.0,
            hist: [0.0; 256],
            hist_rgb: [[0.0; 256]; 3],
            center_w,
            af_request: false,
            af_count: 0,
        }
    }

    pub fn reset(&mut self) {
        let n = self.af_count;
        *self = Self::new();
        self.af_count = n;
    }

    /// Пипетка: точка (0..1) в кадре, которая должна стать нейтрально-серой.
    pub fn pick_wb(&mut self, nx: f32, ny: f32) {
        self.wb_pick = Some((nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0)));
    }

    pub fn focus_score(&self) -> u8 {
        if self.sharp_peak <= 0.0 {
            0
        } else {
            (100.0 * (self.sharp / self.sharp_peak).min(1.0)).round() as u8
        }
    }

    pub fn request_af(&mut self, now: f64) {
        self.af_request = true;
        self.af_count += 1;
        self.last_af_t = now;
        self.af_check = Some((now, self.sharp));
        self.soft_since = None;
    }

    /// Обновить состояние по свежим замерам. `rgba` — STAT_W×STAT_H, `focus` — FOCUS_W×FOCUS_H.
    /// `faces` — лица в долях выходного кадра; `faces_live` — работает ли сейчас поиск лиц.
    pub fn update(&mut self, rgba: &[u8], focus: &[u8], s: &Settings, now: f64, dt: f32, faces: &[[f32; 4]], faces_live: bool) {
        if rgba.len() < SW * SH * 4 {
            return;
        }
        let mut gray = vec![0u8; SW * SH];
        for (i, px) in rgba.chunks_exact(4).take(SW * SH).enumerate() {
            gray[i] = (px[0] as f32 * LUMA[0] + px[1] as f32 * LUMA[1] + px[2] as f32 * LUMA[2] + 0.5) as u8;
        }
        if self.prev_gray.len() == gray.len() {
            let sum: u32 = gray.iter().zip(&self.prev_gray).map(|(a, b)| a.abs_diff(*b) as u32).sum();
            let m = sum as f32 / gray.len() as f32;
            self.motion = self.motion * 0.6 + m * 0.4;
        }
        self.auto_tone(rgba, &gray, s, dt, faces);
        self.auto_wb(rgba, &gray, s, dt, faces);
        self.focus(focus, s, now, dt, faces, faces_live);
        self.prev_gray = gray;
        self.first = false;
    }

    /// Автоуровни + автоэкспозиция (решается по гистограмме, без обратной связи).
    fn auto_tone(&mut self, rgba: &[u8], gray: &[u8], s: &Settings, dt: f32, faces: &[[f32; 4]]) {
        let mut hist = [0f32; 256];
        let mut whist = [0f32; 256];
        for (i, g) in gray.iter().enumerate() {
            hist[*g as usize] += 1.0;
            whist[*g as usize] += self.center_w[i];
        }
        let mut hrgb = [[0f32; 256]; 3];
        for px in rgba.chunks_exact(4).take(SW * SH) {
            hrgb[0][px[0] as usize] += 1.0;
            hrgb[1][px[1] as usize] += 1.0;
            hrgb[2][px[2] as usize] += 1.0;
        }
        self.hist_rgb = hrgb;
        let total: f32 = hist.iter().sum::<f32>().max(1.0);
        self.hist = hist;

        // Гистограмма самого яркого из трёх каналов: по ней видно, сколько осталось до среза.
        // По яркости этого не понять — у светлой кожи красный канал на 15–20 % выше яркости.
        let mut mhist = [0f32; 256];
        for px in rgba.chunks_exact(4).take(SW * SH) {
            mhist[px[0].max(px[1]).max(px[2]) as usize] += 1.0;
        }
        let pct = |h: &[f32; 256], q: f32| -> f32 {
            let mut acc = 0.0;
            for (i, v) in h.iter().enumerate() {
                acc += v / total;
                if acc >= q {
                    return i as f32 / 255.0;
                }
            }
            1.0
        };

        // ---- уровни (автоконтраст)
        let (mut bp_t, mut wp_t) = (0.0f32, 1.0f32);
        if s.auto_contrast {
            let lo = pct(&hist, 0.004);
            let hi = pct(&mhist, 0.995);
            let floor_wp = if s.low_light { 0.42 } else { 0.62 };
            bp_t = lo.min(0.12) * 0.85;
            // Белую точку двигаем, только когда света действительно пустые (тусклая картинка),
            // и оставляем над самым ярким треть запаса. Раньше она ставилась по яркости почти
            // вплотную — светлая кожа и белые предметы срезались в чистый белый.
            wp_t = if hi >= 0.88 {
                1.0
            } else {
                let w = hi.max(floor_wp);
                w + (1.0 - w) * 0.35
            };
            if wp_t - bp_t < 0.25 {
                bp_t = (wp_t - 0.25).max(0.0);
            }
        }
        if self.first {
            self.bp = bp_t;
            self.wp = wp_t;
        } else {
            if (bp_t - self.bp).abs() > 0.02 || (wp_t - self.wp).abs() > 0.03 {
                self.lv_moving = true;
            }
            if self.lv_moving {
                let a = ease(dt, 0.6);
                self.bp += (bp_t - self.bp) * a;
                self.wp += (wp_t - self.wp) * a;
                if (bp_t - self.bp).abs() < 0.004 && (wp_t - self.wp).abs() < 0.006 {
                    self.lv_moving = false;
                }
            }
        }

        // ---- экспозиция
        // Телефон уже сам подбирает экспозицию, и чаще всего верно. Поэтому у нас не «цель», а
        // коридор допустимой средней яркости: пока картинка в нём — не трогаем вообще; вышла —
        // подтягиваем ровно до границы. Раньше целью была одна фиксированная яркость, и кадр с
        // тёмной одеждой и тёмной стеной «вытягивался» вместе с уже хорошо освещённым лицом.
        let mut g_t = 1.0f32;
        if s.auto_exposure {
            let total_w: f32 = whist.iter().sum::<f32>().max(1e-6);
            for w in whist.iter_mut() {
                *w /= total_w;
            }
            let (mut lo_ok, mut hi_ok) = (0.34f32, 0.56f32);
            if s.ae_face_priority {
                if let Some(f) = faces.first() {
                    // лицо важнее фона: яркость меряем в основном по нему
                    let (x0, y0, x1, y1) = stat_rect(f);
                    let mut fh = [0f32; 256];
                    let mut n = 0.0f32;
                    for y in y0..y1 {
                        for x in x0..x1 {
                            fh[gray[y * SW + x] as usize] += 1.0;
                            n += 1.0;
                        }
                    }
                    if n >= 16.0 {
                        for i in 0..256 {
                            whist[i] = 0.3 * whist[i] + 0.7 * fh[i] / n;
                        }
                        lo_ok = 0.44;
                        hi_ok = 0.66;
                    }
                }
            }
            let shift = s.ae_compensation as f32 / 100.0 * 0.16;
            lo_ok = (lo_ok + shift).clamp(0.15, 0.80);
            hi_ok = (hi_ok + shift).clamp(lo_ok + 0.05, 0.90);
            let span = (self.wp - self.bp).max(0.05);
            let mut v = [0f32; 256];
            for (i, x) in v.iter_mut().enumerate() {
                *x = ((i as f32 / 255.0 - self.bp) / span).clamp(0.0, 1.0);
            }
            let mean_at = |g: f32| -> f32 { whist.iter().zip(&v).map(|(w, x)| w * rational(*x, g)).sum::<f32>() };
            let now = mean_at(1.0);
            let target = now.clamp(lo_ok, hi_ok);
            if (target - now).abs() > 1e-4 {
                let (mut lo_g, mut hi_g) = (0.35f32.ln(), if s.low_light { 5.5f32.ln() } else { 3.2f32.ln() });
                for _ in 0..14 {
                    // бинарный поиск усиления
                    let mid = 0.5 * (lo_g + hi_g);
                    if mean_at(mid.exp()) < target {
                        lo_g = mid;
                    } else {
                        hi_g = mid;
                    }
                }
                let mut g = (0.5 * (lo_g + hi_g) * (s.ae_strength as f32 / 100.0)).exp();
                if g > 1.0 {
                    // осветляя, не поднимаем самые яркие 2 % выше 0.92 — иначе они уйдут в срез
                    let p = ((pct(&mhist, 0.98) - self.bp) / span).clamp(0.01, 1.0);
                    let cap = if p >= 0.92 { 1.0 } else { 0.92 * (1.0 - p) / (p * 0.08) };
                    g = g.min(cap.max(1.0));
                }
                g_t = g;
            }
        }
        if self.first {
            self.ae_gain = g_t;
        } else {
            let err = (g_t / self.ae_gain).ln();
            if err.abs() > 0.06 {
                self.ae_moving = true;
            }
            if self.ae_moving {
                self.ae_gain *= (err * ease(dt, 0.45)).exp();
                if err.abs() < 0.012 {
                    self.ae_moving = false;
                }
            }
        }
    }

    fn auto_wb(&mut self, rgba: &[u8], gray: &[u8], s: &Settings, dt: f32, faces: &[[f32; 4]]) {
        if let Some((nx, ny)) = self.wb_pick.take() {
            let cx = (nx * (SW - 1) as f32) as i32;
            let cy = (ny * (SH - 1) as f32) as i32;
            let mut mean = [0f32; 3];
            let mut n = 0.0;
            for y in (cy - 3).max(0)..(cy + 4).min(SH as i32) {
                for x in (cx - 3).max(0)..(cx + 4).min(SW as i32) {
                    let o = (y as usize * SW + x as usize) * 4;
                    for c in 0..3 {
                        mean[c] += rgba[o + c] as f32;
                    }
                    n += 1.0;
                }
            }
            if n > 0.0 {
                for m in &mut mean {
                    *m = *m / n + 1.0;
                }
                let avg = (mean[0] + mean[1] + mean[2]) / 3.0;
                self.wb = normalize_wb([
                    (avg / mean[0]).clamp(0.5, 2.0),
                    (avg / mean[1]).clamp(0.5, 2.0),
                    (avg / mean[2]).clamp(0.5, 2.0),
                ]);
                self.wb_moving = false;
            }
            return;
        }
        if !s.auto_wb {
            self.wb = [1.0; 3];
            return;
        }
        if s.wb_lock && !self.first {
            return;
        }
        // освещение меняется медленно — пересчитываем 10 раз в секунду
        self.wb_dt += dt;
        if !self.first && self.wb_dt < 0.1 {
            return;
        }
        let dt = std::mem::take(&mut self.wb_dt);
        let n_px = SW * SH;
        let mut valid = vec![0f32; n_px];
        let mut n = 0.0f32;
        let mut gw = [0f32; 3];
        // кожа не должна «охлаждать» картинку — лица из замера исключаем
        let rects: Vec<(usize, usize, usize, usize)> = faces.iter().map(stat_rect).collect();
        let in_face = |i: usize| {
            let (x, y) = (i % SW, i / SW);
            rects.iter().any(|r| x >= r.0 && x < r.2 && y >= r.1 && y < r.3)
        };
        for i in 0..n_px {
            // слишком тёмное шумит, срезанное в белое потеряло цвет — их не считаем; при этом
            // светлые, но не срезанные предметы (бумага, белая стена) — лучшие свидетели цвета
            let top = rgba[i * 4].max(rgba[i * 4 + 1]).max(rgba[i * 4 + 2]);
            if gray[i] > 28 && top < 252 && !in_face(i) {
                valid[i] = 1.0;
                n += 1.0;
                for c in 0..3 {
                    gw[c] += rgba[i * 4 + c] as f32;
                }
            }
        }
        if n < n_px as f32 * 0.05 {
            return;
        }
        for g in &mut gw {
            *g = *g / n + 1.0;
        }
        // 1) Ищем то, что и так почти серое или белое: бумага, стены, потолок, серая мебель.
        //    Их оттенок и есть оттенок света. Начинаем от «ничего не менять» и несколькими
        //    шагами (mean-shift) сходимся к ближайшему нейтральному набору.
        //    Раньше отправной точкой было среднее по кадру («серый мир»), и цветная стена
        //    сдвигала баланс: синяя стена → картинка теплела, кожа краснела.
        let mut k = [1.0f32; 3];
        let mut found = false;
        for _ in 0..4 {
            let mut nt = [0f32; 3];
            let mut wn = 0.0f32;
            for i in 0..n_px {
                if valid[i] == 0.0 {
                    continue;
                }
                let r = rgba[i * 4] as f32;
                let g = rgba[i * 4 + 1] as f32;
                let b = rgba[i * 4 + 2] as f32;
                let (c0, c1, c2) = (r * k[0], g * k[1], b * k[2]);
                let mx = c0.max(c1).max(c2);
                let mn = c0.min(c1).min(c2);
                let chroma = (mx - mn) / (mx + 8.0);
                let w = (-(chroma / 0.14).powi(2)).exp();
                wn += w;
                nt[0] += w * r;
                nt[1] += w * g;
                nt[2] += w * b;
            }
            if wn < n_px as f32 * 0.015 {
                found = false;
                break;
            }
            for v in &mut nt {
                *v = *v / wn + 1.0;
            }
            k = [nt[1] / nt[0], 1.0, nt[1] / nt[2]];
            found = true;
        }
        // 2) Нейтрального в кадре нет вовсе (всё залито цветным светом или кадр одноцветный) —
        //    тогда остаётся только среднее по кадру, и ему верим вполсилы.
        let gains_gw = [gw[1] / gw[0], 1.0, gw[1] / gw[2]];
        let mut gains = if found { k } else { [gains_gw[0].sqrt(), 1.0, gains_gw[2].sqrt()] };
        if found {
            // Телефон уже сам сводит баланс белого, а серые предметы редко бывают идеально
            // серыми (на них ложится отсвет цветных стен). Поэтому небольшой оттенок считаем
            // погрешностью и не трогаем; исправляем только явный — от ламп накаливания и т. п.
            // Замер на реальной сцене с синей стеной: оценка «−15 % синего» при правильном
            // исходном цвете кожи — после этого порога остаётся −4 %.
            let mag = gains.iter().map(|g| g.ln().abs()).fold(0.0f32, f32::max);
            let t = ((mag - 0.10) / 0.16).clamp(0.0, 1.0);
            let gate = t * t * (3.0 - 2.0 * t);
            for g in &mut gains {
                *g = (g.ln() * gate).exp();
            }
        }
        let strength = s.awb_strength as f32 / 100.0;
        for g in &mut gains {
            *g = g.clamp(0.72, 1.40).powf(strength);
        }
        let gains = normalize_wb(gains);
        if self.first {
            self.wb = gains;
            return;
        }
        let err = (0..3).map(|c| (gains[c] / self.wb[c]).ln().abs()).fold(0.0f32, f32::max);
        if err > 0.035 {
            self.wb_moving = true;
        }
        if self.wb_moving {
            let a = ease(dt, 0.9);
            let mut w = self.wb;
            for c in 0..3 {
                w[c] *= ((gains[c] / self.wb[c]).ln() * a).exp();
            }
            self.wb = normalize_wb(w);
            if err < 0.008 {
                self.wb_moving = false;
            }
        }
    }

    fn focus(&mut self, g: &[u8], s: &Settings, now: f64, dt: f32, faces: &[[f32; 4]], faces_live: bool) {
        let (w, h) = (FOCUS_W as usize, FOCUS_H as usize);
        if g.len() < w * h {
            return;
        }
        // лапласиан 3×3 (как cv2.Laplacian ksize=3) и его разброс
        let (mut sum, mut sum2, mut gs, mut gs2) = (0f64, 0f64, 0f64, 0f64);
        let mut n = 0f64;
        for y in 1..h - 1 {
            let (r0, r1, r2) = (&g[(y - 1) * w..y * w], &g[y * w..(y + 1) * w], &g[(y + 1) * w..(y + 2) * w]);
            for x in 1..w - 1 {
                let lap = 2 * (r0[x - 1] as i32 + r0[x + 1] as i32 + r2[x - 1] as i32 + r2[x + 1] as i32) - 8 * r1[x] as i32;
                let l = lap as f64;
                sum += l;
                sum2 += l * l;
                let v = r1[x] as f64;
                gs += v;
                gs2 += v * v;
                n += 1.0;
            }
        }
        let var_lap = (sum2 / n - (sum / n).powi(2)).max(0.0);
        let var_g = (gs2 / n - (gs / n).powi(2)).max(0.0);
        let score = (var_lap / (var_g + 40.0)) as f32;
        self.sharp = if self.sharp == 0.0 { score } else { self.sharp + (score - self.sharp) * ease(dt, 0.3) };
        self.sharp_peak = self.sharp.max(self.sharp_peak * 0.5f32.powf(dt / 25.0));

        if !s.smart_af {
            self.soft_since = None;
            return;
        }
        let moving = self.motion > 6.0;
        if faces_live {
            let face_now = !faces.is_empty();
            if face_now && !self.had_face {
                if now - self.face_gone_t > 2.5 && now - self.last_af_t > 3.0 {
                    self.request_af(now); // человек вернулся в кадр
                }
            } else if !face_now && self.had_face {
                self.face_gone_t = now;
            }
            self.had_face = face_now;
        }
        if let Some((t_req, before)) = self.af_check {
            // оцениваем прошлый запрос
            if now - t_req > 2.0 {
                if self.sharp > before * 1.15 {
                    self.af_fails = 0;
                } else {
                    self.af_fails += 1;
                    self.sharp_peak = self.sharp.max(self.sharp_peak * 0.7);
                }
                self.af_check = None;
            }
        }
        let soft = self.sharp < 0.6 * self.sharp_peak;
        if soft && !moving {
            let since = *self.soft_since.get_or_insert(now);
            let cooldown = if self.af_fails < 2 { 4.0 } else { 30.0 };
            if now - since > 1.0 && now - self.last_af_t > cooldown {
                self.request_af(now);
            }
        } else {
            self.soft_since = None;
        }
    }

    pub fn low_light(&self, s: &Settings) -> bool {
        s.low_light && self.ae_gain > 1.7
    }

    /// Параметры таблицы цвета из автоматики и ручных ползунков.
    pub fn lut_params(&self, s: &Settings) -> LutParams {
        let look = find_look(&s.look);
        let la = s.look_amount as f32 / 100.0;
        let g_manual = 2f32.powf(s.exposure as f32 / 100.0 * 2.0);
        let temp = s.temperature as f32 / 100.0 + look.temperature * la;
        let tint = s.tint as f32 / 100.0;
        let manual = [(0.28 * temp).exp(), (-0.16 * tint).exp(), (-0.28 * temp).exp()];
        let wb = normalize_wb([self.wb[0] * manual[0], self.wb[1] * manual[1], self.wb[2] * manual[2]]);
        LutParams {
            bp: self.bp,
            wp: self.wp,
            gain: self.ae_gain * g_manual,
            wb,
            contrast: (s.contrast as f32 / 100.0 + look.contrast * la).clamp(-1.0, 1.0),
            shadows: s.shadows as f32 / 100.0,
            highlights: s.highlights as f32 / 100.0,
            fade: look.fade * la,
            sh_tint: [look.sh_tint[0] * la, look.sh_tint[1] * la, look.sh_tint[2] * la],
            hl_tint: [look.hl_tint[0] * la, look.hl_tint[1] * la, look.hl_tint[2] * la],
        }
    }

    /// Реальный сдвиг яркости в ступенях (уровни + экспозиция) по текущей гистограмме.
    pub fn ev_shift(&self, lut: &[u8; 1024]) -> f32 {
        let total: f32 = self.hist.iter().sum();
        if total <= 0.0 {
            return 0.0;
        }
        let before: f32 = self.hist.iter().enumerate().map(|(i, h)| h * i as f32).sum::<f32>() / total;
        let after: f32 = self.hist.iter().enumerate().map(|(i, h)| h * lut[i * 4 + 1] as f32).sum::<f32>() / total;
        ((after + 2.0) / (before + 2.0)).log2()
    }
}

/// Насыщенность, сочность, резкость, виньетка, чёткость, шумоподавление — то, что идёт в шейдер.
pub struct ShaderParams {
    pub saturation: f32,
    pub vibrance: f32,
    pub sharpen: f32,
    pub vignette: f32,
    pub clarity: f32,
    pub denoise: f32,
}

pub fn shader_params(a: &Auto, s: &Settings) -> ShaderParams {
    let look = find_look(&s.look);
    let la = s.look_amount as f32 / 100.0;
    let low = a.low_light(s);
    let mut dn = s.denoise as f32 / 100.0;
    if low {
        dn = dn.max(((a.ae_gain - 1.7) * 0.5 + 0.25).min(0.6));
    }
    let mut sharpen = s.sharpen as f32 / 100.0 * 1.4;
    if s.auto_sharpen && a.sharp_peak > 0.0 {
        let softness = 1.0 - (a.sharp / (a.sharp_peak + 1e-6)).min(1.0);
        sharpen += 0.5 * softness;
    }
    if low {
        sharpen *= 0.5;
    }
    ShaderParams {
        saturation: ((1.0 + s.saturation as f32 / 100.0) * (1.0 + look.saturation * la)).max(0.0),
        vibrance: s.vibrance as f32 / 100.0,
        sharpen,
        vignette: (s.vignette as f32 / 100.0 + look.vignette * la).min(1.0),
        clarity: s.clarity as f32 / 100.0,
        denoise: dn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn neutral() -> LutParams {
        LutParams { bp: 0.0, wp: 1.0, gain: 1.0, wb: [1.0; 3], contrast: 0.0, shadows: 0.0, highlights: 0.0, fade: 0.0, sh_tint: [0.0; 3], hl_tint: [0.0; 3] }
    }

    #[test]
    fn identity_lut() {
        let l = build_lut(&neutral());
        for i in 0..256 {
            assert_eq!(l[i * 4] as usize, i);
            assert_eq!(l[i * 4 + 3], 255);
        }
    }

    #[test]
    fn lut_is_monotonic() {
        for &(gain, wb, c) in &[(2.5, [1.3, 1.0, 0.8], 0.4), (0.5, [0.7, 1.0, 1.4], -0.5), (4.0, [1.6, 1.0, 0.6], 1.0)] {
            let l = build_lut(&LutParams { gain, wb, contrast: c, bp: 0.05, wp: 0.9, shadows: 0.5, highlights: -0.5, ..neutral() });
            for ch in 0..3 {
                for i in 1..256 {
                    assert!(l[i * 4 + ch] >= l[(i - 1) * 4 + ch], "канал {ch}, вход {i}");
                }
            }
        }
    }

    #[test]
    fn white_stays_white_under_wb() {
        let l = build_lut(&LutParams { wb: [1.35, 1.0, 0.75], ..neutral() });
        assert!(l[255 * 4] >= 250 && l[255 * 4 + 1] >= 250 && l[255 * 4 + 2] >= 250);
    }

    fn flat(r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut v = Vec::with_capacity(SW * SH * 4);
        for i in 0..SW * SH {
            // лёгкая текстура, чтобы гистограмма не была одной палкой
            let d = (i % 7) as i16 - 3;
            v.extend_from_slice(&[(r as i16 + d).clamp(0, 255) as u8, (g as i16 + d).clamp(0, 255) as u8, (b as i16 + d).clamp(0, 255) as u8, 255]);
        }
        v
    }

    #[test]
    fn dark_scene_gets_brighter() {
        let mut a = Auto::new();
        let s = Settings::default();
        let img = flat(40, 40, 40);
        let focus = vec![128u8; (FOCUS_W * FOCUS_H) as usize];
        for i in 0..40 {
            a.update(&img, &focus, &s, i as f64 * 0.05, 0.05, &[], false);
        }
        assert!(a.ae_gain > 1.5, "усиление {}", a.ae_gain);
        let lut = build_lut(&a.lut_params(&s));
        assert!(a.ev_shift(&lut) > 0.55, "сдвиг {}", a.ev_shift(&lut));
    }

    #[test]
    fn warm_cast_is_neutralised() {
        let mut a = Auto::new();
        let s = Settings::default();
        let img = flat(150, 120, 90); // тёплый оттенок
        let focus = vec![128u8; (FOCUS_W * FOCUS_H) as usize];
        for i in 0..60 {
            a.update(&img, &focus, &s, i as f64 * 0.05, 0.05, &[], false);
        }
        assert!(a.wb[0] < 0.97 && a.wb[2] > 1.05, "ББ {:?}", a.wb);
    }

    #[test]
    fn auto_frame_follows_face() {
        let mut s = Settings::default();
        s.auto_frame = true;
        let mut fr = Framer::default();
        // лицо в правой части кадра 1920×1080
        let face = [[0.70f32, 0.30, 0.10, 0.22]];
        let mut geo = fr.update((1920, 1080), (1280, 720), &s, &face, 0.0, 0.033, true).0;
        for i in 1..200 {
            geo = fr.update((1920, 1080), (1280, 720), &s, &face, i as f64 * 0.033, 0.033, true).0;
        }
        let cx = geo.crop[0] + geo.crop[2] / 2.0;
        assert!(geo.crop[2] < 0.9, "кадр должен приблизиться: {:?}", geo.crop);
        // лицо у правого края: кадр уезжает вправо до упора, но за границу картинки не выходит
        assert!(cx > 0.62 && geo.crop[0] + geo.crop[2] <= 1.0001, "кадр сдвинулся к лицу: {:?}", geo.crop);
        // лицо в выходном кадре оказывается около центра
        let (_, out) = fr.update((1920, 1080), (1280, 720), &s, &face, 7.0, 0.033, true);
        let fx = out[0][0] + out[0][2] / 2.0;
        assert!((fx - 0.5).abs() < 0.12, "лицо по центру: {fx}");
        // без авто-кадра лица просто переносятся в координаты выхода
        s.auto_frame = false;
        let (g2, out2) = fr.update((1920, 1080), (1280, 720), &s, &face, 8.0, 0.033, true);
        assert_eq!(g2.crop, [0.0, 0.0, 1.0, 1.0]);
        assert!((out2[0][0] - 0.70).abs() < 1e-3);
    }

    #[test]
    fn face_priority_brightens_dark_face() {
        let s = Settings::default();
        let focus = vec![128u8; (FOCUS_W * FOCUS_H) as usize];
        // светлый фон и тёмное лицо в центре
        let mut img = flat(170, 170, 170);
        for y in 30..80 {
            for x in 70..120 {
                let o = (y * SW + x) * 4;
                img[o..o + 3].copy_from_slice(&[45, 45, 45]);
            }
        }
        let face = [[70.0 / SW as f32, 30.0 / SH as f32, 50.0 / SW as f32, 50.0 / SH as f32]];
        let (mut plain, mut faced) = (Auto::new(), Auto::new());
        for i in 0..40 {
            plain.update(&img, &focus, &s, i as f64 * 0.05, 0.05, &[], false);
            faced.update(&img, &focus, &s, i as f64 * 0.05, 0.05, &face, true);
        }
        assert!(faced.ae_gain > plain.ae_gain * 1.15, "с лицом {} без лица {}", faced.ae_gain, plain.ae_gain);
    }

    /// Комнатная сцена: хорошо освещённое лицо, чёрная футболка, тёмная стена, белый плакат.
    /// Телефон выставил экспозицию верно — автоматика не должна ни осветлять, ни срезать света.
    #[test]
    fn well_lit_scene_is_left_alone() {
        let s = Settings::default();
        let focus = vec![128u8; (FOCUS_W * FOCUS_H) as usize];
        let mut img = flat(70, 85, 120); // синяя стена
        let mut put = |x0: usize, y0: usize, x1: usize, y1: usize, c: [u8; 3]| {
            for y in y0..y1 {
                for x in x0..x1 {
                    let o = (y * SW + x) * 4;
                    img[o..o + 3].copy_from_slice(&c);
                }
            }
        };
        put(40, 70, 150, 108, [18, 18, 20]); // чёрная футболка
        put(76, 28, 112, 72, [214, 168, 150]); // лицо: красный канал заметно выше яркости
        put(140, 0, 192, 20, [248, 248, 246]); // белый плакат
        let face = [[76.0 / SW as f32, 28.0 / SH as f32, 36.0 / SW as f32, 44.0 / SH as f32]];
        for with_face in [true, false] {
            let mut a = Auto::new();
            for i in 0..40 {
                a.update(&img, &focus, &s, i as f64 * 0.05, 0.05, if with_face { &face } else { &[] }, with_face);
            }
            assert!((a.ae_gain - 1.0).abs() < 0.08, "усиление {} (лицо найдено: {with_face})", a.ae_gain);
            assert!(a.wp > 0.99, "белая точка {}", a.wp);
            let lut = build_lut(&a.lut_params(&s));
            // красный канал кожи (214) не должен упереться в потолок
            assert!(lut[214 * 4] < 236, "кожа после обработки: {}", lut[214 * 4]);
        }
    }

    /// Тусклая картинка без ярких участков: контраст растягиваем, но с запасом — в срез не уходим.
    #[test]
    fn dull_scene_keeps_headroom() {
        let s = Settings::default();
        let focus = vec![128u8; (FOCUS_W * FOCUS_H) as usize];
        let mut img = flat(90, 90, 90);
        for i in 0..SW * 20 {
            img[i * 4..i * 4 + 3].copy_from_slice(&[150, 150, 150]); // самое яркое в кадре
        }
        let mut a = Auto::new();
        for i in 0..40 {
            a.update(&img, &focus, &s, i as f64 * 0.05, 0.05, &[], false);
        }
        assert!(a.wp < 0.9 && a.wp > 0.7, "белая точка {}", a.wp);
        let lut = build_lut(&a.lut_params(&s));
        assert!(lut[153 * 4] < 240, "самое яркое после обработки: {}", lut[153 * 4]);
    }

    /// Нейтральные предметы слегка отдают синим (отсвет стены): это не повод перекрашивать кожу.
    /// А заметно жёлтый свет на тех же предметах исправляем — в сторону холодного.
    #[test]
    fn small_tint_ignored_clear_cast_fixed() {
        let s = Settings::default();
        let focus = vec![128u8; (FOCUS_W * FOCUS_H) as usize];
        for (paper, expect_fix) in [([176u8, 182, 196], false), ([204u8, 186, 156], true)] {
            let mut img = flat(70, 85, 120);
            for i in 0..SW * 40 {
                img[i * 4..i * 4 + 3].copy_from_slice(&paper); // «серые» предметы занимают треть кадра
            }
            let mut a = Auto::new();
            for i in 0..80 {
                a.update(&img, &focus, &s, i as f64 * 0.05, 0.05, &[], false);
            }
            if expect_fix {
                assert!(a.wb[2] > a.wb[0] + 0.05, "жёлтый свет должен исправляться: {:?}", a.wb);
            } else {
                assert!((a.wb[0] - 1.0).abs() < 0.03 && (a.wb[2] - 1.0).abs() < 0.04, "слабый оттенок не трогаем: {:?}", a.wb);
            }
        }
    }

    #[test]
    fn geometry_fill_and_rotate() {
        let mut s = Settings::default();
        let g = geometry((1920, 1080), (1280, 720), &s);
        assert_eq!(g.crop, [0.0, 0.0, 1.0, 1.0]);
        assert!((g.minify - 0.5).abs() < 1e-3);
        s.rotate = 90;
        let g = geometry((1920, 1080), (1280, 720), &s);
        // повёрнутый кадр 1080×1920, вырезаем из него 16:9 по центру
        assert!((g.crop[2] - 1.0).abs() < 1e-4 && g.crop[3] < 0.33);
        s.rotate = 0;
        s.zoom = 200;
        let g = geometry((1280, 720), (1280, 720), &s);
        assert!((g.crop[2] - 0.5).abs() < 1e-4 && (g.crop[0] - 0.25).abs() < 1e-4);
    }
}
