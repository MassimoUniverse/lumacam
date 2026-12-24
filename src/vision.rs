//! Нейросетевые помощники: поиск лиц (YuNet) и силуэт человека (PP-HumanSeg).
//!
//! Обе модели — из OpenCV Zoo, считаются на процессоре библиотекой tract (чистый Rust,
//! без внешних DLL) в отдельном потоке: обработка видео их не ждёт, а берёт последний
//! готовый результат. Модели вшиты в exe.

use crossbeam_channel::{bounded, Receiver, Sender};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tract_onnx::prelude::*;

static FACE_MODEL: &[u8] = include_bytes!("../models/face_detection_yunet_2023mar.onnx");
static SEG_MODEL: &[u8] = include_bytes!("../models/human_segmentation_pphumanseg_2023mar.onnx");

pub const SEG: usize = 192;
const SCORE_MIN: f32 = 0.6;
const NMS_IOU: f32 = 0.3;

type Plan = Arc<TypedRunnableModel>;

/// Лицо в долях кадра: x, y, ширина, высота.
pub type Face = [f32; 4];

fn load(bytes: &[u8], w: usize, h: usize) -> Result<Plan, String> {
    let mut cursor = std::io::Cursor::new(bytes);
    let onnx = tract_onnx::onnx().with_ignore_output_shapes(true);
    // В файле модели записаны размеры всех промежуточных слоёв для кадра 640×640.
    // Убираем их: считаем на своём, маленьком кадре, и размеры выводятся заново.
    let mut proto = onnx.proto_model_for_read(&mut cursor).map_err(|e| format!("{e:#}"))?;
    if let Some(g) = proto.graph.as_mut() {
        g.value_info.clear();
    }
    onnx.model_for_proto_model(&proto)
        .and_then(|m| m.with_input_fact(0, f32::fact([1, 3, h, w]).into()))
        .and_then(|m| m.into_optimized())
        .and_then(|m| m.into_runnable())
        .map_err(|e| format!("{e:#}"))
}

fn iou(a: &Face, b: &Face) -> f32 {
    let iw = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let ih = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    if iw <= 0.0 || ih <= 0.0 {
        return 0.0;
    }
    let inter = iw * ih;
    inter / (a[2] * a[3] + b[2] * b[3] - inter)
}

/// Поиск лиц на маленьком кадре RGBA. Возвращает прямоугольники в долях кадра, крупные первыми.
pub struct FaceDetector {
    plans: HashMap<(usize, usize), Plan>,
}

impl FaceDetector {
    pub fn new() -> Self {
        Self { plans: HashMap::new() }
    }

    pub fn detect(&mut self, w: usize, h: usize, rgba: &[u8]) -> Result<Vec<Face>, String> {
        if w % 32 != 0 || h % 32 != 0 || rgba.len() < w * h * 4 {
            return Err("размер кадра для поиска лиц должен быть кратен 32".into());
        }
        if !self.plans.contains_key(&(w, h)) {
            self.plans.insert((w, h), load(FACE_MODEL, w, h)?);
        }
        let plan = &self.plans[&(w, h)];
        // модель ждёт BGR, 0..255, без нормировки
        let n = w * h;
        let mut data = vec![0f32; 3 * n];
        for (i, px) in rgba.chunks_exact(4).take(n).enumerate() {
            data[i] = px[2] as f32;
            data[n + i] = px[1] as f32;
            data[2 * n + i] = px[0] as f32;
        }
        let input = Tensor::from_shape(&[1, 3, h, w], &data).map_err(|e| e.to_string())?;
        let out = plan.run(tvec!(input.into())).map_err(|e| format!("{e:#}"))?;
        // выходы: по три карты (шаг 8, 16, 32) для класса, «объектности», рамки и точек лица
        let mut cls: Vec<(usize, Vec<f32>)> = Vec::new();
        let mut boxes: Vec<(usize, Vec<f32>)> = Vec::new();
        for t in out.iter() {
            let last = t.shape().last().copied();
            let Ok(view) = t.to_plain_array_view::<f32>() else { continue };
            let v: Vec<f32> = view.iter().copied().collect();
            match last {
                Some(1) => cls.push((v.len(), v)),
                Some(4) => boxes.push((v.len() / 4, v)),
                _ => {}
            }
        }
        let mut found: Vec<(f32, Face)> = Vec::new();
        for stride in [8usize, 16, 32] {
            let (cols, rows) = (w / stride, h / stride);
            let cells = cols * rows;
            let maps: Vec<&[f32]> = cls.iter().filter(|c| c.0 == cells).map(|c| c.1.as_slice()).collect();
            let Some(bbox) = boxes.iter().find(|b| b.0 == cells).map(|b| b.1.as_slice()) else { continue };
            if maps.len() < 2 {
                continue;
            }
            let s = stride as f32;
            for r in 0..rows {
                for c in 0..cols {
                    let i = r * cols + c;
                    let score = (maps[0][i].clamp(0.0, 1.0) * maps[1][i].clamp(0.0, 1.0)).sqrt();
                    if score < SCORE_MIN {
                        continue;
                    }
                    let cx = (c as f32 + bbox[i * 4]) * s;
                    let cy = (r as f32 + bbox[i * 4 + 1]) * s;
                    let bw = bbox[i * 4 + 2].exp() * s;
                    let bh = bbox[i * 4 + 3].exp() * s;
                    if bw < 12.0 || bh < 12.0 {
                        continue;
                    }
                    let x0 = ((cx - bw / 2.0) / w as f32).max(0.0);
                    let y0 = ((cy - bh / 2.0) / h as f32).max(0.0);
                    let x1 = ((cx + bw / 2.0) / w as f32).min(1.0);
                    let y1 = ((cy + bh / 2.0) / h as f32).min(1.0);
                    if x1 - x0 > 0.02 && y1 - y0 > 0.02 {
                        found.push((score, [x0, y0, x1 - x0, y1 - y0]));
                    }
                }
            }
        }
        // подавление повторов: оставляем самую уверенную рамку из пересекающихся
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut keep: Vec<Face> = Vec::new();
        for (_, f) in found {
            if keep.iter().all(|k| iou(k, &f) <= NMS_IOU) {
                keep.push(f);
            }
        }
        keep.sort_by(|a, b| (b[2] * b[3]).total_cmp(&(a[2] * a[3])));
        keep.truncate(4);
        Ok(keep)
    }
}

/// Маска «человек / фон» SEG×SEG, 0..255, сглаженная во времени.
pub struct Segmenter {
    plan: Option<Plan>,
    mask: Vec<f32>,
}

impl Segmenter {
    pub fn new() -> Self {
        Self { plan: None, mask: Vec::new() }
    }

    pub fn reset(&mut self) {
        self.mask.clear();
    }

    pub fn segment(&mut self, rgba: &[u8]) -> Result<Vec<u8>, String> {
        let n = SEG * SEG;
        if rgba.len() < n * 4 {
            return Err("кадр для силуэта меньше ожидаемого".into());
        }
        if self.plan.is_none() {
            self.plan = Some(load(SEG_MODEL, SEG, SEG)?);
        }
        // модель ждёт RGB в диапазоне −1..1
        let mut data = vec![0f32; 3 * n];
        for (i, px) in rgba.chunks_exact(4).take(n).enumerate() {
            data[i] = px[0] as f32 / 127.5 - 1.0;
            data[n + i] = px[1] as f32 / 127.5 - 1.0;
            data[2 * n + i] = px[2] as f32 / 127.5 - 1.0;
        }
        let input = Tensor::from_shape(&[1, 3, SEG, SEG], &data).map_err(|e| e.to_string())?;
        let out = self.plan.as_ref().unwrap().run(tvec!(input.into())).map_err(|e| format!("{e:#}"))?;
        let logits: Vec<f32> = out[0].to_plain_array_view::<f32>().map_err(|e| e.to_string())?.iter().copied().collect();
        if logits.len() < 2 * n {
            return Err("неожиданный ответ модели силуэта".into());
        }
        let fresh = self.mask.len() != n;
        if fresh {
            self.mask = vec![0.0; n];
        }
        for i in 0..n {
            let p = 1.0 / (1.0 + (logits[i] - logits[n + i]).clamp(-30.0, 30.0).exp());
            self.mask[i] = if fresh { p } else { self.mask[i] * 0.45 + p * 0.55 };
        }
        Ok(self.mask.iter().map(|v| (v * 255.0 + 0.5) as u8).collect())
    }
}

// ───────────────────────────────────────────────────────────── фоновый поток
enum Job {
    Faces { w: usize, h: usize, rgba: Vec<u8>, t: f64 },
    Mask { rgba: Vec<u8> },
    Reset,
}

#[derive(Default, Clone)]
pub struct VisionState {
    /// сглаженные лица в долях кадра поиска и время, когда их видели в последний раз
    pub faces: Vec<Face>,
    pub faces_seq: u64,
    pub mask: Option<Arc<Vec<u8>>>,
    pub mask_seq: u64,
    pub face_ms: f32,
    pub mask_ms: f32,
    pub error: String,
}

pub struct Vision {
    tx: Sender<Job>,
    state: Arc<Mutex<VisionState>>,
}

impl Vision {
    pub fn start() -> Self {
        let (tx, rx) = bounded::<Job>(2);
        let state = Arc::new(Mutex::new(VisionState::default()));
        let st = state.clone();
        let _ = std::thread::Builder::new().name("vision".into()).spawn(move || worker(rx, st));
        Self { tx, state }
    }

    /// Отдать кадр на поиск лиц. Если поток занят — кадр пропускается (возьмём следующий).
    pub fn find_faces(&self, w: usize, h: usize, rgba: Vec<u8>, t: f64) {
        let _ = self.tx.try_send(Job::Faces { w, h, rgba, t });
    }

    pub fn find_mask(&self, rgba: Vec<u8>) {
        let _ = self.tx.try_send(Job::Mask { rgba });
    }

    pub fn reset(&self) {
        let _ = self.tx.try_send(Job::Reset);
        let mut s = self.state.lock();
        s.faces.clear();
        s.mask = None;
    }

    pub fn state(&self) -> VisionState {
        self.state.lock().clone()
    }
}

fn worker(rx: Receiver<Job>, state: Arc<Mutex<VisionState>>) {
    let mut det = FaceDetector::new();
    let mut seg = Segmenter::new();
    let mut faces: Vec<Face> = Vec::new();
    let mut last_seen = -1e9f64;
    while let Ok(job) = rx.recv() {
        match job {
            Job::Reset => {
                faces.clear();
                seg.reset();
            }
            Job::Faces { w, h, rgba, t } => {
                let t0 = Instant::now();
                match det.detect(w, h, &rgba) {
                    Ok(found) => {
                        if !found.is_empty() {
                            last_seen = t;
                            // сглаживание: рамка того же лица усредняется с прошлой
                            faces = found
                                .iter()
                                .map(|f| {
                                    let best = faces.iter().filter(|p| iou(f, p) > 0.3).max_by(|a, b| iou(f, a).total_cmp(&iou(f, b)));
                                    match best {
                                        Some(p) => [0.5 * (f[0] + p[0]), 0.5 * (f[1] + p[1]), 0.5 * (f[2] + p[2]), 0.5 * (f[3] + p[3])],
                                        None => *f,
                                    }
                                })
                                .collect();
                        } else if t - last_seen > 0.45 {
                            faces.clear(); // короткие пропуски детектора терпим
                        }
                        let mut s = state.lock();
                        s.faces = faces.clone();
                        s.faces_seq += 1;
                        s.face_ms = t0.elapsed().as_secs_f32() * 1000.0;
                    }
                    Err(e) => state.lock().error = format!("Поиск лиц не работает: {e}"),
                }
            }
            Job::Mask { rgba } => {
                let t0 = Instant::now();
                match seg.segment(&rgba) {
                    Ok(mask) => {
                        let mut s = state.lock();
                        s.mask = Some(Arc::new(mask));
                        s.mask_seq += 1;
                        s.mask_ms = t0.elapsed().as_secs_f32() * 1000.0;
                    }
                    Err(e) => state.lock().error = format!("Силуэт не определяется: {e}"),
                }
            }
        }
    }
}

/// Проверка моделей на картинке: `--vision-test файл.png`.
pub fn self_test(path: &str) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut reader = png::Decoder::new(file).read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = info.color_type.samples();
    let sample = |dw: usize, dh: usize| -> Vec<u8> {
        let mut out = vec![255u8; dw * dh * 4];
        for y in 0..dh {
            for x in 0..dw {
                let (sx, sy) = (x * w / dw, y * h / dh);
                let o = (sy * w + sx) * ch;
                out[(y * dw + x) * 4..(y * dw + x) * 4 + 3].copy_from_slice(&buf[o..o + 3]);
            }
        }
        out
    };
    let mut det = FaceDetector::new();
    let t0 = Instant::now();
    let faces = det.detect(320, 192, &sample(320, 192))?;
    let first = t0.elapsed().as_secs_f32() * 1000.0;
    let t1 = Instant::now();
    for _ in 0..10 {
        det.detect(320, 192, &sample(320, 192))?;
    }
    let face_ms = t1.elapsed().as_secs_f32() * 100.0;
    let mut seg = Segmenter::new();
    let t2 = Instant::now();
    let mask = seg.segment(&sample(SEG, SEG))?;
    let seg_first = t2.elapsed().as_secs_f32() * 1000.0;
    let t3 = Instant::now();
    for _ in 0..10 {
        seg.segment(&sample(SEG, SEG))?;
    }
    let seg_ms = t3.elapsed().as_secs_f32() * 100.0;
    let person = mask.iter().filter(|v| **v > 128).count() as f32 / mask.len() as f32;
    let center = mask[SEG * (SEG * 3 / 5) + SEG * 2 / 5];
    let corner = mask[SEG * 10 + SEG - 10];
    Ok(format!(
        "лица: {faces:?}\nпоиск лиц: {face_ms:.1} мс (первый запуск {first:.0} мс)\nсилуэт: человек занимает {:.0}% кадра, в центре {center}, в углу {corner}; {seg_ms:.1} мс (первый запуск {seg_first:.0} мс)",
        person * 100.0
    ))
}
