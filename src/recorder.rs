//! Запись в MP4 (H.264) средствами Windows — Media Foundation Sink Writer.
//! Кодирует видеокарта, если умеет; иначе встроенный программный кодер.

use crossbeam_channel::{bounded, Sender, TrySendError};
use std::time::Instant;
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::*;

use crate::decode::com_init;

enum Msg {
    Frame(Vec<u8>, u64),
    Stop,
}

/// Запись идёт в своём потоке: медленный старт кодера или диск не должны задерживать
/// кадры, которые в это же время уходят в OBS и виртуальную камеру.
pub struct Recorder {
    tx: Sender<Msg>,
    thread: std::thread::JoinHandle<Result<(), String>>,
    pub path: String,
    pub w: u32,
    pub h: u32,
    started: Instant,
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

impl Recorder {
    pub fn start(dir: &str, w: u32, h: u32, fps: u32) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("не создаётся папка {dir}: {e}"))?;
        let path = std::path::Path::new(dir).join(format!("LumaCam_{}.mp4", crate::engine::stamp()));
        let path_s = path.to_string_lossy().into_owned();
        let (tx, rx) = bounded::<Msg>(30);
        let p2 = path_s.clone();
        let thread = std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || -> Result<(), String> {
                let mut w = Writer::open(&p2, w, h, fps)?;
                while let Ok(m) = rx.recv() {
                    match m {
                        Msg::Frame(nv12, ts) => w.write(&nv12, ts)?,
                        Msg::Stop => break,
                    }
                }
                w.finish()
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { tx, thread, path: path_s, w, h, started: Instant::now() })
    }

    /// Отдать кадр NV12 в запись. Ошибка — запись прервалась (нет места, кодер отказал).
    pub fn write(&mut self, nv12: &[u8], ts_us: u64) -> Result<(), String> {
        match self.tx.try_send(Msg::Frame(nv12.to_vec(), ts_us)) {
            // кодер не успевает — пропускаем кадр: эфир важнее записи
            Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
            Err(TrySendError::Disconnected(_)) => Err("кодер остановился".into()),
        }
    }

    pub fn seconds(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }

    /// Дописать файл. Занимает до секунды — вызывать не из потока выдачи кадров.
    pub fn finish(self) -> Result<(), String> {
        let _ = self.tx.send(Msg::Stop);
        self.thread.join().map_err(|_| "поток записи упал".to_string())?
    }
}

struct Writer {
    writer: IMFSinkWriter,
    stream: u32,
    w: u32,
    h: u32,
    fps: u32,
    start_us: Option<u64>,
    last_us: u64,
}

impl Writer {
    fn open(path_s: &str, w: u32, h: u32, fps: u32) -> Result<Self, String> {
        com_init();
        let fps = fps.clamp(1, 120);
        let bitrate = ((w as u64 * h as u64 * fps as u64) as f64 * 0.11) as u32; // ≈ 6 Мбит/с на 720p60
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2).map_err(err)?;
            let attrs = attrs.ok_or("нет атрибутов")?;
            let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            let _ = attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path_s), None, &attrs).map_err(err)?;
            let common = |t: &IMFMediaType| -> windows::core::Result<()> {
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
                t.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32)?;
                Ok(())
            };
            let out = MFCreateMediaType().map_err(err)?;
            common(&out).map_err(err)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(err)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate.max(1_500_000)).map_err(err)?;
            let stream = writer.AddStream(&out).map_err(err)?;
            let inp = MFCreateMediaType().map_err(err)?;
            common(&inp).map_err(err)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(err)?;
            inp.SetUINT32(&MF_MT_DEFAULT_STRIDE, w).map_err(err)?;
            writer.SetInputMediaType(stream, &inp, None).map_err(err)?;
            writer.BeginWriting().map_err(err)?;
            Ok(Self { writer, stream, w, h, fps, start_us: None, last_us: 0 })
        }
    }

    fn write(&mut self, nv12: &[u8], ts_us: u64) -> Result<(), String> {
        let need = (self.w * self.h * 3 / 2) as usize;
        if nv12.len() < need {
            return Ok(());
        }
        let start = *self.start_us.get_or_insert(ts_us);
        let t = ts_us.saturating_sub(start).max(self.last_us + 1);
        self.last_us = t;
        unsafe {
            let buf = MFCreateMemoryBuffer(need as u32).map_err(err)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).map_err(err)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), p, need);
            buf.Unlock().map_err(err)?;
            buf.SetCurrentLength(need as u32).map_err(err)?;
            let sample = MFCreateSample().map_err(err)?;
            sample.AddBuffer(&buf).map_err(err)?;
            sample.SetSampleTime(t as i64 * 10).map_err(err)?;
            sample.SetSampleDuration(10_000_000 / self.fps as i64).map_err(err)?;
            self.writer.WriteSample(self.stream, &sample).map_err(err)?;
        }
        Ok(())
    }

    fn finish(self) -> Result<(), String> {
        unsafe { self.writer.Finalize().map_err(err) }
    }
}
