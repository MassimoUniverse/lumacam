//! Декодеры: H.264 через Media Foundation (встроен в Windows) и JPEG (zune-jpeg).

use std::mem::ManuallyDrop;
use std::sync::OnceLock;

use windows::core::{Interface, GUID, VARIANT};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

const CLSID_H264_DECODER: GUID = GUID::from_u128(0x62CE7E72_4C71_4d20_B15D_452831A87D9D);
const AV_LOW_LATENCY_MODE: GUID = GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);

/// Кадр NV12 без полей: w*h байт яркости, затем w*h/2 байт цветности (UVUV…).
pub struct Nv12 {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
    pub pts: u64,
    pub full_range: bool,
    pub bt709: bool,
}

pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    static MF: OnceLock<bool> = OnceLock::new();
    MF.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() });
}

/// Как кадр NV12 лежит в памяти: шаг строки, поля по краям, диапазон и цветовая матрица.
#[derive(Clone, Debug)]
pub struct Layout {
    coded: (u32, u32),
    stride: u32,
    crop: (u32, u32, u32, u32), // x, y, w, h
    full_range: bool,
    bt709: bool,
}

impl Layout {
    pub fn of(ty: &IMFMediaType) -> Self {
        unsafe {
            let size = ty.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            let coded = ((size >> 32) as u32, size as u32);
            let stride = ty
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .ok()
                .map(|s| (s as i32).unsigned_abs())
                .filter(|s| *s >= coded.0)
                .unwrap_or(coded.0);
            let mut crop = (0, 0, coded.0, coded.1);
            let mut blob = [0u8; 16]; // MFVideoArea: OffsetX{fract u16, value i16}, OffsetY, SIZE{cx, cy}
            if ty.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut blob, None).is_ok() {
                let ox = i16::from_le_bytes([blob[2], blob[3]]).max(0) as u32;
                let oy = i16::from_le_bytes([blob[6], blob[7]]).max(0) as u32;
                let cx = i32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]).max(0) as u32;
                let cy = i32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]).max(0) as u32;
                if cx >= 16 && cy >= 16 && ox + cx <= coded.0 && oy + cy <= coded.1 {
                    crop = (ox & !1, oy & !1, cx & !1, cy & !1);
                }
            }
            let full_range = ty.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).map(|r| r == MFNominalRange_0_255.0 as u32).unwrap_or(false);
            let bt709 = match ty.GetUINT32(&MF_MT_YUV_MATRIX) {
                Ok(m) if m == MFVideoTransferMatrix_BT709.0 as u32 => true,
                Ok(m) if m == MFVideoTransferMatrix_BT601.0 as u32 => false,
                _ => crop.3 >= 720,
            };
            Self { coded, stride, crop, full_range, bt709 }
        }
    }

    pub unsafe fn extract(&self, sample: &IMFSample) -> Option<Nv12> {
        let pts = sample.GetSampleTime().unwrap_or(0).max(0) as u64 / 10;
        let buf = sample.ConvertToContiguousBuffer().ok()?;
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len)).ok()?;
        let src = std::slice::from_raw_parts(p, len as usize);
        let stride = self.stride as usize;
        let mut coded_h = self.coded.1 as usize;
        if stride * coded_h * 3 / 2 > src.len() {
            coded_h = src.len() * 2 / 3 / stride; // буфер короче заявленного — считаем по факту
        }
        let (cx, cy, cw, ch) = (self.crop.0 as usize, self.crop.1 as usize, self.crop.2 as usize, self.crop.3 as usize);
        let res = if cw + cx <= stride && cy + ch <= coded_h && ch >= 2 {
            let mut data = Vec::with_capacity(cw * ch * 3 / 2);
            if cw == stride && cx == 0 {
                data.extend_from_slice(&src[cy * stride..(cy + ch) * stride]);
                let uv0 = stride * coded_h + (cy / 2) * stride;
                data.extend_from_slice(&src[uv0..uv0 + (ch / 2) * stride]);
            } else {
                for row in 0..ch {
                    let o = (cy + row) * stride + cx;
                    data.extend_from_slice(&src[o..o + cw]);
                }
                for row in 0..ch / 2 {
                    let o = stride * coded_h + (cy / 2 + row) * stride + cx;
                    data.extend_from_slice(&src[o..o + cw]);
                }
            }
            Some(Nv12 { w: cw as u32, h: ch as u32, data, pts, full_range: self.full_range, bt709: self.bt709 })
        } else {
            None
        };
        let _ = buf.Unlock();
        res
    }
}

pub struct H264Decoder {
    mft: IMFTransform,
    provides_samples: bool,
    out_size: u32,
    layout: Layout,
    pub errors: u32,
    /// сколько пакетов скормлено и сколько кадров получено — разница показывает, держит ли декодер кадры
    pub fed: u64,
    pub got: u64,
    pub low_latency: bool,
}

fn err(e: windows::core::Error) -> String {
    format!("Media Foundation: {}", e.message())
}

impl H264Decoder {
    pub fn new(w: u32, h: u32) -> Result<Self, String> {
        com_init();
        unsafe {
            let mft: IMFTransform =
                CoCreateInstance(&CLSID_H264_DECODER, None, CLSCTX_INPROC_SERVER).map_err(err)?;
            // Без режима малой задержки декодер держит у себя несколько кадров (на потоке
            // айфона — около трёх, +55 мс) и выдаёт их пачкой на каждом ключевом кадре.
            let mut low_latency = false;
            if let Ok(api) = mft.cast::<ICodecAPI>() {
                low_latency = api.SetValue(&AV_LOW_LATENCY_MODE, &VARIANT::from(true)).is_ok()
                    || api.SetValue(&AV_LOW_LATENCY_MODE, &VARIANT::from(1u32)).is_ok();
            }
            if let Ok(attrs) = mft.GetAttributes() {
                let _ = attrs.SetUINT32(&AV_LOW_LATENCY_MODE, 1);
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let it = MFCreateMediaType().map_err(err)?;
            it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(err)?;
            it.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(err)?;
            it.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64).map_err(err)?;
            it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(err)?;
            mft.SetInputType(0, &it, 0).map_err(err)?;
            let mut d = Self {
                mft,
                provides_samples: false,
                out_size: 0,
                layout: Layout { coded: (w, h), stride: w, crop: (0, 0, w, h), full_range: false, bt709: h >= 720 },
                errors: 0,
                fed: 0,
                got: 0,
                low_latency,
            };
            d.negotiate_output()?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(err)?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(err)?;
            Ok(d)
        }
    }

    unsafe fn negotiate_output(&mut self) -> Result<(), String> {
        let mut i = 0;
        let ty = loop {
            let t = self
                .mft
                .GetOutputAvailableType(0, i)
                .map_err(|_| "декодер H.264 не умеет отдавать NV12".to_string())?;
            if t.GetGUID(&MF_MT_SUBTYPE).map(|g| g == MFVideoFormat_NV12).unwrap_or(false) {
                break t;
            }
            i += 1;
        };
        self.mft.SetOutputType(0, &ty, 0).map_err(err)?;
        self.layout = Layout::of(&ty);
        let info = self.mft.GetOutputStreamInfo(0).map_err(err)?;
        self.provides_samples = info.dwFlags & 0x300 != 0;
        self.out_size = info.cbSize;
        Ok(())
    }

    /// Скормить один пакет (Annex-B) и забрать готовые кадры.
    pub fn decode(&mut self, data: &[u8], pts_us: u64, out: &mut Vec<Nv12>) -> Result<(), String> {
        unsafe {
            let sample = MFCreateSample().map_err(err)?;
            let buf = MFCreateMemoryBuffer(data.len() as u32).map_err(err)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).map_err(err)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buf.Unlock().map_err(err)?;
            buf.SetCurrentLength(data.len() as u32).map_err(err)?;
            sample.AddBuffer(&buf).map_err(err)?;
            let _ = sample.SetSampleTime(pts_us as i64 * 10);
            let before = out.len();
            self.fed += 1;
            match self.mft.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    self.drain(out)?;
                    self.mft.ProcessInput(0, &sample, 0).map_err(err)?;
                }
                Err(e) => {
                    self.errors += 1;
                    if self.errors > 90 {
                        return Err(format!("не удаётся декодировать видеопоток ({})", e.message()));
                    }
                    return Ok(());
                }
            }
            self.drain(out)?;
            self.got += (out.len() - before) as u64;
            if !out.is_empty() {
                self.errors = 0;
            }
            Ok(())
        }
    }

    unsafe fn drain(&mut self, out: &mut Vec<Nv12>) -> Result<(), String> {
        for _ in 0..16 {
            let own = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample().map_err(err)?;
                let need = self.out_size.max(self.layout.stride * self.layout.coded.1 * 3 / 2);
                let b = MFCreateMemoryBuffer(need).map_err(err)?;
                s.AddBuffer(&b).map_err(err)?;
                Some(s)
            };
            let mut bufs = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(own),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, &mut bufs, &mut status);
            let sample = ManuallyDrop::take(&mut bufs[0].pSample);
            let _events = ManuallyDrop::take(&mut bufs[0].pEvents);
            match r {
                Ok(()) => {
                    if let Some(s) = sample {
                        if let Some(f) = self.layout.extract(&s) {
                            out.push(f);
                        }
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.negotiate_output()?,
                Err(e) => {
                    self.errors += 1;
                    if self.errors > 90 {
                        return Err(format!("не удаётся декодировать видеопоток ({})", e.message()));
                    }
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// AVCC (длина + NAL) → Annex-B, если поток пришёл без стартовых кодов.
pub fn to_annexb(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1]) {
        return std::borrow::Cow::Borrowed(data);
    }
    let mut out = Vec::with_capacity(data.len() + 16);
    let mut pos = 0;
    while pos + 4 <= data.len() {
        let size = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if size == 0 || pos + size > data.len() {
            return std::borrow::Cow::Borrowed(data);
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&data[pos..pos + size]);
        pos += size;
    }
    std::borrow::Cow::Owned(out)
}

/// JPEG → RGBA.
pub fn decode_jpeg(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(data, opts);
    let px = d.decode().ok()?;
    let info = d.info()?;
    let (w, h) = (info.width as u32, info.height as u32);
    if px.len() == (w * h * 4) as usize && w >= 16 && h >= 16 {
        Some((w, h, px))
    } else {
        None
    }
}

pub fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    let mut d = zune_jpeg::JpegDecoder::new(data);
    d.decode_headers().ok()?;
    let info = d.info()?;
    Some((info.width as u32, info.height as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annexb() {
        let avcc = [0, 0, 0, 2, 0x67, 1, 0, 0, 0, 1, 0x68];
        assert_eq!(&*to_annexb(&avcc), &[0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68]);
        let ab = [0, 0, 0, 1, 0x67];
        assert_eq!(&*to_annexb(&ab), &ab);
        let junk = [9, 9, 9, 9, 1];
        assert_eq!(&*to_annexb(&junk), &junk);
    }
}
