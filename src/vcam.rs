//! Виртуальная камера: пишем кадры в общую память драйвера «OBS Virtual Camera»
//! (ставится вместе с OBS Studio). Формат очереди — из исходников OBS
//! (shared/obs-shared-memory-queue).

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS, FILE_MAP_READ,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CLASSES_ROOT, KEY_READ};

const VIDEO_NAME: PCWSTR = w!("OBSVirtualCamVideo");
const HEADER_SIZE: u32 = 96; // sizeof(queue_header) = 80, выровнено на 32
const FRAME_HEADER_SIZE: u32 = 32;
const STATE_STARTING: u32 = 1;
const STATE_READY: u32 = 2;
const STATE_STOPPING: u32 = 3;

pub const DEVICE_NAME: &str = "OBS Virtual Camera";

/// Установлен ли драйвер виртуальной камеры OBS.
pub fn installed() -> bool {
    unsafe {
        let mut key = HKEY::default();
        let ok = RegOpenKeyExW(
            HKEY_CLASSES_ROOT,
            w!("CLSID\\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}"),
            0,
            KEY_READ,
            &mut key,
        )
        .is_ok();
        if ok {
            let _ = RegCloseKey(key);
        }
        ok
    }
}

pub struct VCam {
    handle: HANDLE,
    view: *mut u8,
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    offsets: [u32; 3],
}

unsafe impl Send for VCam {}

fn align32(v: u32) -> u32 {
    (v + 31) & !31
}

impl VCam {
    /// `fps` — частота кадров на выходе. Драйверу заявляется удвоенная: его поток читает
    /// «последний кадр» по своему таймеру, и при равных частотах из-за биений фаз
    /// теряется 1–4 % кадров (замер), при удвоенной — ноль.
    pub fn open(w: u32, h: u32, fps: u32) -> Result<Self, String> {
        if !installed() {
            return Err("Не найдена «OBS Virtual Camera» — установите OBS Studio, вместе с ним ставится драйвер камеры".into());
        }
        let declared = (fps * 2).clamp(30, 120);
        let frame = w * h * 3 / 2;
        let mut size = HEADER_SIZE;
        let mut offsets = [0u32; 3];
        for o in &mut offsets {
            *o = size;
            size = align32(size + frame + FRAME_HEADER_SIZE);
        }
        unsafe {
            // если память уже есть — камеру держит другая программа (сам OBS или вторая копия)
            if let Ok(h) = OpenFileMappingW(FILE_MAP_READ.0, false, VIDEO_NAME) {
                let _ = CloseHandle(h);
                return Err("Виртуальную камеру уже использует другая программа (в OBS включена «Виртуальная камера» или открыта вторая копия LumaCam)".into());
            }
            let handle = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size, VIDEO_NAME)
                .map_err(|e| format!("Не удалось открыть виртуальную камеру: {}", e.message()))?;
            let view = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, 0);
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                return Err("Не удалось открыть память виртуальной камеры".into());
            }
            let p = view.Value as *mut u8;
            std::ptr::write_bytes(p, 0, HEADER_SIZE as usize);
            let u32p = p as *mut u32;
            u32p.add(2).write_volatile(STATE_STARTING);
            for (i, o) in offsets.iter().enumerate() {
                u32p.add(3 + i).write(*o);
            }
            u32p.add(6).write(0); // type = video
            u32p.add(7).write(w);
            u32p.add(8).write(h);
            (p.add(40) as *mut u64).write(10_000_000 / declared as u64);
            Ok(Self { handle, view: p, w, h, fps, offsets })
        }
    }

    /// Положить кадр NV12 (w*h*3/2 байт).
    pub fn write(&mut self, nv12: &[u8], ts_ns: u64) {
        let frame = (self.w * self.h * 3 / 2) as usize;
        if nv12.len() < frame {
            return;
        }
        unsafe {
            let u32p = self.view as *mut u32;
            let inc = u32p.read_volatile().wrapping_add(1);
            u32p.write_volatile(inc);
            let off = self.offsets[(inc % 3) as usize] as usize;
            (self.view.add(off) as *mut u64).write_volatile(ts_ns);
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), self.view.add(off + FRAME_HEADER_SIZE as usize), frame);
            u32p.add(1).write_volatile(inc);
            u32p.add(2).write_volatile(STATE_READY);
        }
    }
}

impl Drop for VCam {
    fn drop(&mut self) {
        unsafe {
            (self.view as *mut u32).add(2).write_volatile(STATE_STOPPING);
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view as *mut _ });
            let _ = CloseHandle(self.handle);
        }
    }
}
