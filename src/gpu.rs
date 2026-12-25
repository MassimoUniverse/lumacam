//! Обработка кадра на видеокарте (wgpu): геометрия, шумоподавление, цвет, резкость,
//! перевод в NV12 для виртуальной камеры и «режима телефона», замеры для автоматики.

use eframe::wgpu;
use std::time::Instant;

pub const STAT_W: u32 = 192;
pub const STAT_H: u32 = 108;
pub const FOCUS_W: u32 = 512;
pub const FOCUS_H: u32 = 256;
pub const SEG_SIZE: u32 = 192;
pub const MESH: u32 = crate::mesh::SIDE as u32;

const RGBA: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const R8: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;
const RG8: wgpu::TextureFormat = wgpu::TextureFormat::Rg8Unorm;

pub struct GpuDevice {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub name: String,
}

/// Попросить у Windows повышенный приоритет на видеокарте для нашего процесса.
/// Без этого игра на переднем плане забирает видеокарту целиком, а фоновой программе
/// достаётся окно раз в ~33 мс (замер под CS2: кадр ждал 33 мс, выход падал до 30 к/с).
/// Возвращает уровень, который удалось получить: 5 — реального времени, 4 — высокий,
/// 3 — выше обычного, 0 — отказано.
pub fn raise_gpu_priority(want: i32) -> i32 {
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let Ok(gdi) = LoadLibraryW(w!("gdi32.dll")) else { return 0 };
        let Some(f) = GetProcAddress(gdi, s!("D3DKMTSetProcessSchedulingPriorityClass")) else { return 0 };
        let set: unsafe extern "system" fn(windows::Win32::Foundation::HANDLE, i32) -> i32 = std::mem::transmute(f);
        for class in [5, 4, 3] {
            if class <= want && set(GetCurrentProcess(), class) == 0 {
                return class;
            }
        }
        0
    }
}

pub fn create_device() -> Result<GpuDevice, String> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12 | wgpu::Backends::VULKAN,
        ..Default::default()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))
    .ok_or_else(|| "не найдена видеокарта с поддержкой DirectX 12 / Vulkan".to_string())?;
    let info = adapter.get_info();
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("lumacam"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
        },
        None,
    ))
    .map_err(|e| format!("видеокарта не открылась: {e}"))?;
    Ok(GpuDevice { instance, adapter, device, queue, name: format!("{} ({:?})", info.name, info.backend) })
}

pub enum SrcImage<'a> {
    Nv12 { w: u32, h: u32, data: &'a [u8], full_range: bool, bt709: bool },
    Rgba { w: u32, h: u32, data: &'a [u8] },
}

impl SrcImage<'_> {
    pub fn size(&self) -> (u32, u32) {
        match self {
            SrcImage::Nv12 { w, h, .. } | SrcImage::Rgba { w, h, .. } => (*w, *h),
        }
    }
}

#[derive(Clone, Debug)]
pub struct FrameParams {
    pub out: (u32, u32),
    pub crop: [f32; 4],
    pub rot: [f32; 4],
    pub dst: [f32; 4],
    pub minify: f32,
    pub denoise: f32,
    pub saturation: f32,
    pub vibrance: f32,
    pub sharpen: f32,
    pub vignette: f32,
    pub clarity: f32,
    pub want_stats: bool,
    pub focus_origin: (f32, f32),
    pub focus_step: f32,
    pub vcam: bool,
    pub relay: Option<(u32, u32)>,
    /// размер уменьшенной копии для окна программы (None — окно не смотрит)
    pub preview: Option<(u32, u32)>,
    /// размер маленькой копии всего кадра телефона для поиска лиц
    pub det: Option<(u32, u32)>,
    /// нужна копия 192×192 готового кадра для поиска силуэта
    pub seg: bool,
    /// фон: 0 — не трогать, 1 — размыть, 2 — залить цветом
    pub bg_mode: u32,
    pub bg_blur: f32,
    pub bg_color: [f32; 3],
    pub skin: f32,
    /// до двух лиц в долях выходного кадра (x, y, w, h); w = 0 — лица нет
    pub faces: [[f32; 4]; 2],
    /// эффекты лица; None — выключены или лица нет
    pub beauty: Option<Beauty>,
    /// вырезка лица для поиска точек
    pub mesh: Option<MeshCrop>,
    pub compare: bool,
    pub peaking: bool,
    pub zebra: bool,
    pub time: f32,
}

/// Вырезка MESH×MESH: центр и стороны квадрата в долях повёрнутого кадра телефона.
#[derive(Clone, Copy, Debug)]
pub struct MeshCrop {
    pub c: [f32; 2],
    pub ax: [f32; 2],
    pub ay: [f32; 2],
}

/// Как структура Face в шейдере.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct FaceUniform {
    pub m: [f32; 4],
    pub o: [f32; 4],
    pub inv: [f32; 4],
    pub skin: [f32; 4],
    pub eyes: [[f32; 4]; 2],
    pub under: [[f32; 4]; 2],
    pub blush: [[f32; 4]; 2],
    pub nose: [f32; 4],
    pub jaw: [[f32; 4]; 3],
}

/// Как структура Beauty в шейдере.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct BeautyUniform {
    pub a: [f32; 4],
    pub b: [f32; 4],
    pub c: [f32; 4],
    pub lips: [f32; 4],
    pub blush: [f32; 4],
    pub face: [FaceUniform; 2],
}

#[derive(Clone, Debug)]
pub struct Beauty {
    pub u: BeautyUniform,
    /// маски лиц MESH×MESH RGBA и их номера: одинаковый номер — маска уже на видеокарте
    pub masks: [Option<(u64, std::sync::Arc<Vec<u8>>)>; 2],
}

pub struct Stats {
    /// STAT_W × STAT_H, RGBA
    pub rgba: Vec<u8>,
    /// FOCUS_W × FOCUS_H, яркость
    pub focus: Vec<u8>,
}

#[derive(Default)]
pub struct FrameOut {
    /// NV12 (BT.601, ограниченный диапазон) в размере выхода — для виртуальной камеры
    pub vcam: Option<Vec<u8>>,
    /// NV12 (полный диапазон, как в JPEG) в размере, который просил клиент
    pub relay: Option<(u32, u32, Vec<u8>)>,
    pub stats: Option<Stats>,
    /// уменьшенный кадр RGBA с помощниками — для окна программы
    pub preview: Option<(u32, u32, Vec<u8>)>,
    /// маленькая копия всего кадра телефона (RGBA) — для поиска лиц
    pub det: Option<(u32, u32, Vec<u8>)>,
    /// копия готового кадра 192×192 (RGBA) — для поиска силуэта
    pub seg: Option<Vec<u8>>,
    /// вырезка лица (RGBA) — для поиска точек
    pub mesh: Option<Vec<u8>>,
    pub gpu_ms: f32,
}

struct Tex {
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    w: u32,
    h: u32,
}

struct Pass {
    pipeline: wgpu::RenderPipeline,
    ubuf: wgpu::Buffer,
}

struct Nv12Target {
    tex: Tex,
    buf: wgpu::Buffer,
    w: u32,
    h: u32,
    row: u32,
    ubuf: wgpu::Buffer,
}

struct SrcTex {
    w: u32,
    h: u32,
    rgba: bool,
    a: Tex,
    b: Tex,
}

struct OutSet {
    w: u32,
    h: u32,
    base: [Tex; 2],
    cur: usize,
    have_prev: bool,
    small_a: Tex,
    small_b: Tex,
    bg_a: Tex,
    bg_b: Tex,
    out: Tex,
}

struct PreviewTarget {
    tex: Tex,
    buf: wgpu::Buffer,
}

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    dummy: Tex,
    lut: Tex,
    p_base: Pass,
    p_down: Pass,
    p_blur: Pass,
    p_grade: Pass,
    p_nv12: wgpu::RenderPipeline,
    p_stat: Pass,
    p_focus: Pass,
    p_preview: Pass,
    stat: Tex,
    focus: Tex,
    stat_buf: wgpu::Buffer,
    focus_buf: wgpu::Buffer,
    src: Option<SrcTex>,
    outs: Option<OutSet>,
    nv12: [Option<Nv12Target>; 2],
    pv: Option<PreviewTarget>,
    p_mesh: Pass,
    mesh: Tex,
    mesh_buf: wgpu::Buffer,
    fx_buf: wgpu::Buffer,
    fx_mask: Tex,
    fx_seq: [u64; 2],
    fx_on: bool,
    p_det: Pass,
    det: Option<PreviewTarget>,
    seg: Tex,
    seg_buf: wgpu::Buffer,
    seg_ubuf: wgpu::Buffer,
    bg_ubufs: [wgpu::Buffer; 2],
    mask: Tex,
    mask_valid: bool,
}

fn align256(v: u32) -> u32 {
    (v + 255) & !255
}

impl Gpu {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lumacam"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pass"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex_entry(1),
                tex_entry(2),
                tex_entry(3),
                tex_entry(4),
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex_entry(6),
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex_entry(8),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pass"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = |entry: &'static str, format| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            })
        };
        let ubuf = |d: &wgpu::Device| {
            d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("u"),
                size: 128,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let pass = |entry: &'static str, format| Pass { pipeline: pipeline(entry, format), ubuf: ubuf(&device) };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let rb = |size: u64| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        };
        let dummy = make_tex(&device, 1, 1, RGBA, false);
        let lut = make_tex(&device, 256, 1, RGBA, false);
        let stat = make_tex(&device, STAT_W, STAT_H, RGBA, true);
        let focus = make_tex(&device, FOCUS_W, FOCUS_H, R8, true);
        let seg = make_tex(&device, SEG_SIZE, SEG_SIZE, RGBA, true);
        let mask = make_tex(&device, SEG_SIZE, SEG_SIZE, R8, false);
        let g = Self {
            p_mesh: pass("fs_mesh", RGBA),
            mesh: make_tex(&device, MESH, MESH, RGBA, true),
            mesh_buf: rb((MESH * MESH * 4) as u64),
            fx_buf: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("beauty"),
                size: std::mem::size_of::<BeautyUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            fx_mask: make_tex(&device, MESH * 2, MESH, RGBA, false),
            fx_seq: [0; 2],
            fx_on: false,
            p_det: pass("fs_det", RGBA),
            det: None,
            seg_buf: rb((SEG_SIZE * SEG_SIZE * 4) as u64),
            seg_ubuf: ubuf(&device),
            bg_ubufs: [ubuf(&device), ubuf(&device)],
            seg,
            mask,
            mask_valid: false,
            p_base: pass("fs_base", RGBA),
            p_down: pass("fs_down", RGBA),
            p_blur: pass("fs_blur", RGBA),
            p_grade: pass("fs_grade", RGBA),
            p_nv12: pipeline("fs_nv12", R8),
            p_stat: pass("fs_stat", RGBA),
            p_focus: pass("fs_focus", R8),
            p_preview: pass("fs_preview", RGBA),
            stat_buf: rb((STAT_W * STAT_H * 4) as u64),
            focus_buf: rb((FOCUS_W * FOCUS_H) as u64),
            layout,
            sampler,
            dummy,
            lut,
            stat,
            focus,
            src: None,
            outs: None,
            nv12: [None, None],
            pv: None,
            device,
            queue,
        };
        let mut ident = [0u8; 1024];
        for i in 0..256 {
            ident[i * 4] = i as u8;
            ident[i * 4 + 1] = i as u8;
            ident[i * 4 + 2] = i as u8;
            ident[i * 4 + 3] = 255;
        }
        g.set_lut(&ident);
        g
    }

    pub fn set_lut(&self, rgba: &[u8; 1024]) {
        self.write(&self.lut, rgba, 256 * 4);
    }

    fn write(&self, t: &Tex, data: &[u8], bytes_per_row: u32) {
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &t.tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: Some(t.h) },
            wgpu::Extent3d { width: t.w, height: t.h, depth_or_array_layers: 1 },
        );
    }

    /// Силуэт человека от нейросети: SEG_SIZE × SEG_SIZE, 0..255. None — силуэта нет.
    pub fn set_mask(&mut self, mask: Option<&[u8]>) {
        match mask {
            Some(m) if m.len() >= (SEG_SIZE * SEG_SIZE) as usize => {
                self.write(&self.mask, &m[..(SEG_SIZE * SEG_SIZE) as usize], SEG_SIZE);
                self.mask_valid = true;
            }
            _ => self.mask_valid = false,
        }
    }

    fn bind(&self, ubuf: &wgpu::Buffer, t: [&wgpu::TextureView; 5]) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(t[0]) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(t[1]) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(t[2]) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(t[3]) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(t[4]) },
                wgpu::BindGroupEntry { binding: 7, resource: self.fx_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&self.fx_mask.view) },
            ],
        })
    }

    fn upload(&mut self, img: &SrcImage) {
        let (w, h) = img.size();
        let rgba = matches!(img, SrcImage::Rgba { .. });
        let stale = self.src.as_ref().map(|s| s.w != w || s.h != h || s.rgba != rgba).unwrap_or(true);
        if stale {
            self.src = Some(if rgba {
                SrcTex { w, h, rgba, a: make_tex(&self.device, w, h, RGBA, false), b: make_tex(&self.device, 1, 1, RG8, false) }
            } else {
                SrcTex { w, h, rgba, a: make_tex(&self.device, w, h, R8, false), b: make_tex(&self.device, w / 2, h / 2, RG8, false) }
            });
            if let Some(o) = self.outs.as_mut() {
                o.have_prev = false;
            }
        }
        let s = self.src.as_ref().unwrap();
        match img {
            SrcImage::Rgba { data, .. } => self.write(&s.a, data, w * 4),
            SrcImage::Nv12 { data, .. } => {
                let ysize = (w * h) as usize;
                self.write(&s.a, &data[..ysize], w);
                self.write(&s.b, &data[ysize..ysize + ysize / 2], w);
            }
        }
    }

    fn ensure_out(&mut self, w: u32, h: u32) {
        if self.outs.as_ref().map(|o| o.w == w && o.h == h).unwrap_or(false) {
            return;
        }
        let d = &self.device;
        let (sw, sh) = ((w / 8).max(8), (h / 8).max(8));
        let set = OutSet {
            w,
            h,
            base: [make_tex(d, w, h, RGBA, true), make_tex(d, w, h, RGBA, true)],
            cur: 0,
            have_prev: false,
            small_a: make_tex(d, sw, sh, RGBA, true),
            small_b: make_tex(d, sw, sh, RGBA, true),
            bg_a: make_tex(d, sw, sh, RGBA, true),
            bg_b: make_tex(d, sw, sh, RGBA, true),
            out: make_tex(d, w, h, RGBA, true),
        };
        self.outs = Some(set);
    }

    fn ensure_nv12(&mut self, slot: usize, w: u32, h: u32) {
        if self.nv12[slot].as_ref().map(|t| t.w == w && t.h == h).unwrap_or(false) {
            return;
        }
        let rows = h * 3 / 2;
        let row = align256(w);
        self.nv12[slot] = Some(Nv12Target {
            tex: make_tex(&self.device, w, rows, R8, true),
            buf: self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("nv12"),
                size: (row * rows) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
            w,
            h,
            row,
            ubuf: self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("u-nv12"),
                size: 128,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        });
    }

    fn ensure_preview(&mut self, w: u32, h: u32) {
        if self.pv.as_ref().map(|p| p.tex.w == w && p.tex.h == h).unwrap_or(false) {
            return;
        }
        self.pv = Some(PreviewTarget {
            tex: make_tex(&self.device, w, h, RGBA, true),
            buf: self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("preview"),
                size: (align256(w * 4) * h) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
        });
    }

    fn ensure_det(&mut self, w: u32, h: u32) {
        if self.det.as_ref().map(|p| p.tex.w == w && p.tex.h == h).unwrap_or(false) {
            return;
        }
        self.det = Some(PreviewTarget {
            tex: make_tex(&self.device, w, h, RGBA, true),
            buf: self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("det"),
                size: (align256(w * 4) * h) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
        });
    }

    fn uniform(&self, buf: &wgpu::Buffer, v: [[f32; 4]; 8]) {
        self.queue.write_buffer(buf, 0, bytemuck::cast_slice(&v));
    }

    /// Обработать один кадр. Блокирует, пока видеокарта не отдаст результат (1–3 мс).
    pub fn process(&mut self, img: &SrcImage, p: &FrameParams) -> FrameOut {
        let t0 = Instant::now();
        self.upload(img);
        let (ow, oh) = p.out;
        self.ensure_out(ow, oh);
        if p.vcam {
            self.ensure_nv12(0, ow, oh);
        }
        if let Some((rw, rh)) = p.relay {
            self.ensure_nv12(1, rw, rh);
        }
        if let Some((pw, ph)) = p.preview {
            self.ensure_preview(pw, ph);
        }
        if let Some((dw, dh)) = p.det {
            self.ensure_det(dw, dh);
        }
        match &p.beauty {
            Some(b) => {
                for (i, m) in b.masks.iter().enumerate() {
                    if let Some((seq, px)) = m {
                        if self.fx_seq[i] != *seq && px.len() == (MESH * MESH * 4) as usize {
                            self.fx_seq[i] = *seq;
                            self.queue.write_texture(
                                wgpu::TexelCopyTextureInfo {
                                    texture: &self.fx_mask.tex,
                                    mip_level: 0,
                                    origin: wgpu::Origin3d { x: MESH * i as u32, y: 0, z: 0 },
                                    aspect: wgpu::TextureAspect::All,
                                },
                                px,
                                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(MESH * 4), rows_per_image: Some(MESH) },
                                wgpu::Extent3d { width: MESH, height: MESH, depth_or_array_layers: 1 },
                            );
                        }
                    }
                }
                self.queue.write_buffer(&self.fx_buf, 0, bytemuck::bytes_of(&b.u));
                self.fx_on = true;
            }
            None if self.fx_on => {
                self.queue.write_buffer(&self.fx_buf, 0, bytemuck::bytes_of(&BeautyUniform::default()));
                self.fx_on = false;
            }
            None => {}
        }
        let z = [0.0f32; 4];
        let (cur, prev, have_prev) = {
            let o = self.outs.as_mut().unwrap();
            o.cur ^= 1;
            let hp = o.have_prev;
            o.have_prev = true;
            (o.cur, o.cur ^ 1, hp)
        };
        let src = self.src.as_ref().unwrap();
        let o = self.outs.as_ref().unwrap();
        let e = [ow as f32, oh as f32, src.w as f32, src.h as f32];
        let (full, bt709) = match img {
            SrcImage::Nv12 { full_range, bt709, .. } => (*full_range, *bt709),
            _ => (true, false),
        };
        let f = |b: bool| if b { 1.0 } else { 0.0 };

        self.uniform(
            &self.p_base.ubuf,
            [p.crop, p.rot, p.dst, [f(src.rgba), f(full), f(bt709), p.denoise], e, [f(have_prev), p.minify, 0.0, 0.0], z, z],
        );
        let clarity = p.clarity > 0.005;
        if clarity {
            self.uniform(&self.p_down.ubuf, [[2.0, 0.0, 0.0, 0.0], z, z, z, z, z, z, z]);
            self.uniform(&self.p_blur.ubuf, [[1.5, 0.0, 0.0, 0.0], z, z, z, z, z, z, z]);
        }
        let bg_on = p.bg_mode > 0 && self.mask_valid;
        let bg_blur = bg_on && p.bg_mode == 1;
        if bg_blur {
            self.uniform(&self.bg_ubufs[0], [[2.0, 0.0, 0.0, 0.0], z, z, z, z, z, z, z]);
            self.uniform(&self.bg_ubufs[1], [[0.5 + p.bg_blur * 2.6, 0.0, 0.0, 0.0], z, z, z, z, z, z, z]);
        }
        self.uniform(
            &self.p_grade.ubuf,
            [
                [p.saturation, p.vibrance, p.sharpen, p.vignette],
                [if clarity { p.clarity } else { 0.0 }, if bg_on { p.bg_mode as f32 } else { 0.0 }, p.skin, 0.0],
                [p.bg_color[0], p.bg_color[1], p.bg_color[2], 0.0],
                z,
                e,
                p.faces[0],
                p.faces[1],
                [f(self.mask_valid), 0.0, 0.0, 0.0],
            ],
        );
        if let Some((dw, dh)) = p.det {
            self.uniform(
                &self.p_det.ubuf,
                [[0.0, 0.0, 1.0, 1.0], p.rot, [0.0, 0.0, 1.0, 1.0], [f(src.rgba), f(full), f(bt709), 0.0], [dw as f32, dh as f32, src.w as f32, src.h as f32], z, z, z],
            );
        }
        if let Some(m) = &p.mesh {
            self.uniform(
                &self.p_mesh.ubuf,
                [
                    [m.c[0], m.c[1], 0.0, 0.0],
                    p.rot,
                    z,
                    [f(src.rgba), f(full), f(bt709), 0.0],
                    [MESH as f32, MESH as f32, 0.0, 0.0],
                    z,
                    [m.ax[0], m.ax[1], 0.0, 0.0],
                    [m.ay[0], m.ay[1], 0.0, 0.0],
                ],
            );
        }
        if p.seg {
            self.uniform(&self.seg_ubuf, [z, z, z, z, [SEG_SIZE as f32, SEG_SIZE as f32, 0.0, 0.0], z, z, z]);
        }
        if p.preview.is_some() {
            self.uniform(&self.p_preview.ubuf, [[f(p.compare), f(p.peaking), f(p.zebra), p.time], z, z, z, e, z, z, z]);
        }
        if p.want_stats {
            self.uniform(&self.p_stat.ubuf, [z, z, z, z, [STAT_W as f32, STAT_H as f32, 0.0, 0.0], z, z, z]);
            self.uniform(&self.p_focus.ubuf, [[p.focus_origin.0, p.focus_origin.1, p.focus_step, 0.0], z, z, z, z, z, z, z]);
        }
        let full_rect = [0.0, 0.0, 1.0, 1.0];
        if p.vcam {
            let t = self.nv12[0].as_ref().unwrap();
            self.uniform(&t.ubuf, [[t.w as f32, t.h as f32, 0.0, 0.0], z, full_rect, z, z, z, z, z]);
        }
        if p.relay.is_some() {
            let t = self.nv12[1].as_ref().unwrap();
            // вписать кадр в размер, который просил клиент (с полями, если формат другой)
            let k = (t.w as f32 / ow as f32).min(t.h as f32 / oh as f32);
            let (cw, ch) = (ow as f32 * k / t.w as f32, oh as f32 * k / t.h as f32);
            self.uniform(
                &t.ubuf,
                [[t.w as f32, t.h as f32, 1.0, 0.0], z, [(1.0 - cw) * 0.5, (1.0 - ch) * 0.5, cw, ch], z, z, z, z, z],
            );
        }

        let d = &self.dummy.view;
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        let run = |enc: &mut wgpu::CommandEncoder, pipe: &wgpu::RenderPipeline, bind: &wgpu::BindGroup, target: &wgpu::TextureView| {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rp.set_pipeline(pipe);
            rp.set_bind_group(0, bind, &[]);
            rp.draw(0..3, 0..1);
        };

        let base = &o.base[cur].view;
        let bg = self.bind(&self.p_base.ubuf, [&src.a.view, if src.rgba { d } else { &src.b.view }, &o.base[prev].view, d, d]);
        run(&mut enc, &self.p_base.pipeline, &bg, base);
        if clarity {
            let bg = self.bind(&self.p_down.ubuf, [base, d, d, d, d]);
            run(&mut enc, &self.p_down.pipeline, &bg, &o.small_a.view);
            let bg = self.bind(&self.p_blur.ubuf, [&o.small_a.view, d, d, d, d]);
            run(&mut enc, &self.p_blur.pipeline, &bg, &o.small_b.view);
        }
        if bg_blur {
            // размытый фон: уменьшить в 8 раз и дважды размыть
            let bg = self.bind(&self.bg_ubufs[0], [base, d, d, d, d]);
            run(&mut enc, &self.p_down.pipeline, &bg, &o.bg_a.view);
            let bg = self.bind(&self.bg_ubufs[1], [&o.bg_a.view, d, d, d, d]);
            run(&mut enc, &self.p_blur.pipeline, &bg, &o.bg_b.view);
            let bg = self.bind(&self.bg_ubufs[1], [&o.bg_b.view, d, d, d, d]);
            run(&mut enc, &self.p_blur.pipeline, &bg, &o.bg_a.view);
        }
        let bg = self.bind(
            &self.p_grade.ubuf,
            [base, &self.lut.view, if clarity { &o.small_b.view } else { d }, &self.mask.view, if bg_blur { &o.bg_a.view } else { d }],
        );
        run(&mut enc, &self.p_grade.pipeline, &bg, &o.out.view);
        if p.det.is_some() {
            let t = self.det.as_ref().unwrap();
            let bg = self.bind(&self.p_det.ubuf, [&src.a.view, if src.rgba { d } else { &src.b.view }, d, d, d]);
            run(&mut enc, &self.p_det.pipeline, &bg, &t.tex.view);
            copy_out(&mut enc, &t.tex, &t.buf, align256(t.tex.w * 4));
        }
        if p.mesh.is_some() {
            let bg = self.bind(&self.p_mesh.ubuf, [&src.a.view, if src.rgba { d } else { &src.b.view }, d, d, d]);
            run(&mut enc, &self.p_mesh.pipeline, &bg, &self.mesh.view);
            copy_out(&mut enc, &self.mesh, &self.mesh_buf, MESH * 4);
        }
        if p.seg {
            let bg = self.bind(&self.seg_ubuf, [base, d, d, d, d]);
            run(&mut enc, &self.p_stat.pipeline, &bg, &self.seg.view);
            copy_out(&mut enc, &self.seg, &self.seg_buf, SEG_SIZE * 4);
        }
        if p.preview.is_some() {
            let pv = self.pv.as_ref().unwrap();
            let bg = self.bind(&self.p_preview.ubuf, [&o.out.view, base, d, d, d]);
            run(&mut enc, &self.p_preview.pipeline, &bg, &pv.tex.view);
            copy_out(&mut enc, &pv.tex, &pv.buf, align256(pv.tex.w * 4));
        }
        if p.want_stats {
            let bg = self.bind(&self.p_stat.ubuf, [base, d, d, d, d]);
            run(&mut enc, &self.p_stat.pipeline, &bg, &self.stat.view);
            let bg = self.bind(&self.p_focus.ubuf, [base, d, d, d, d]);
            run(&mut enc, &self.p_focus.pipeline, &bg, &self.focus.view);
            copy_out(&mut enc, &self.stat, &self.stat_buf, STAT_W * 4);
            copy_out(&mut enc, &self.focus, &self.focus_buf, FOCUS_W);
        }
        let mut pending: Vec<&wgpu::Buffer> = Vec::new();
        for (slot, on) in [(0usize, p.vcam), (1, p.relay.is_some())] {
            if !on {
                continue;
            }
            let t = self.nv12[slot].as_ref().unwrap();
            let bg = self.bind(&t.ubuf, [&o.out.view, d, d, d, d]);
            run(&mut enc, &self.p_nv12, &bg, &t.tex.view);
            copy_out(&mut enc, &t.tex, &t.buf, t.row);
            pending.push(&t.buf);
        }
        if p.want_stats {
            pending.push(&self.stat_buf);
            pending.push(&self.focus_buf);
        }
        if p.preview.is_some() {
            pending.push(&self.pv.as_ref().unwrap().buf);
        }
        if p.det.is_some() {
            pending.push(&self.det.as_ref().unwrap().buf);
        }
        if p.mesh.is_some() {
            pending.push(&self.mesh_buf);
        }
        if p.seg {
            pending.push(&self.seg_buf);
        }
        let idx = self.queue.submit(Some(enc.finish()));
        for b in &pending {
            b.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        }
        let _ = self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(idx));

        let mut res = FrameOut::default();
        let read_nv12 = |t: &Nv12Target| -> Vec<u8> {
            let rows = (t.h * 3 / 2) as usize;
            let view = t.buf.slice(..).get_mapped_range();
            let mut v = Vec::with_capacity(t.w as usize * rows);
            if t.row == t.w {
                v.extend_from_slice(&view[..t.w as usize * rows]);
            } else {
                for r in 0..rows {
                    let o = r * t.row as usize;
                    v.extend_from_slice(&view[o..o + t.w as usize]);
                }
            }
            drop(view);
            t.buf.unmap();
            v
        };
        if p.vcam {
            res.vcam = Some(read_nv12(self.nv12[0].as_ref().unwrap()));
        }
        if p.relay.is_some() {
            let t = self.nv12[1].as_ref().unwrap();
            res.relay = Some((t.w, t.h, read_nv12(t)));
        }
        if p.want_stats {
            let rgba = self.stat_buf.slice(..).get_mapped_range().to_vec();
            self.stat_buf.unmap();
            let focus = self.focus_buf.slice(..).get_mapped_range().to_vec();
            self.focus_buf.unmap();
            res.stats = Some(Stats { rgba, focus });
        }
        if p.preview.is_some() {
            let pv = self.pv.as_ref().unwrap();
            let (w, h) = (pv.tex.w as usize, pv.tex.h as usize);
            let row = align256(pv.tex.w * 4) as usize;
            let view = pv.buf.slice(..).get_mapped_range();
            let mut v = Vec::with_capacity(w * h * 4);
            if row == w * 4 {
                v.extend_from_slice(&view[..w * h * 4]);
            } else {
                for r in 0..h {
                    v.extend_from_slice(&view[r * row..r * row + w * 4]);
                }
            }
            drop(view);
            pv.buf.unmap();
            res.preview = Some((pv.tex.w, pv.tex.h, v));
        }
        if p.det.is_some() {
            let t = self.det.as_ref().unwrap();
            let (w, h) = (t.tex.w as usize, t.tex.h as usize);
            let row = align256(t.tex.w * 4) as usize;
            let view = t.buf.slice(..).get_mapped_range();
            let mut v = Vec::with_capacity(w * h * 4);
            for r in 0..h {
                v.extend_from_slice(&view[r * row..r * row + w * 4]);
            }
            drop(view);
            t.buf.unmap();
            res.det = Some((t.tex.w, t.tex.h, v));
        }
        if p.mesh.is_some() {
            res.mesh = Some(self.mesh_buf.slice(..).get_mapped_range().to_vec());
            self.mesh_buf.unmap();
        }
        if p.seg {
            res.seg = Some(self.seg_buf.slice(..).get_mapped_range().to_vec());
            self.seg_buf.unmap();
        }
        res.gpu_ms = t0.elapsed().as_secs_f32() * 1000.0;
        res
    }

    /// Один тяжёлый проход без чтения результата (для нагрузочного теста).
    fn burn_once(&mut self, p: &FrameParams) {
        let (Some(src), Some(o)) = (self.src.as_ref(), self.outs.as_ref()) else { return };
        let z = [0.0f32; 4];
        let e = [p.out.0 as f32, p.out.1 as f32, src.w as f32, src.h as f32];
        self.uniform(&self.p_grade.ubuf, [[p.saturation, p.vibrance, p.sharpen, p.vignette], z, z, z, e, z, z, z]);
        let d = &self.dummy.view;
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("burn") });
        for _ in 0..6 {
            let bg = self.bind(&self.p_grade.ubuf, [&o.base[0].view, &self.lut.view, d, d, d]);
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &o.out.view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rp.set_pipeline(&self.p_grade.pipeline);
            rp.set_bind_group(0, &bg, &[]);
            rp.draw(0..3, 0..1);
        }
        let idx = self.queue.submit(Some(enc.finish()));
        let _ = self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(idx));
    }

    /// Готовый кадр как RGBA — для снимков и тестов.
    pub fn read_out(&self) -> Option<(u32, u32, Vec<u8>)> {
        self.read_tex(false)
    }

    /// Тот же кадр до коррекции цвета (после геометрии и шумоподавления).
    pub fn read_base(&self) -> Option<(u32, u32, Vec<u8>)> {
        self.read_tex(true)
    }

    fn read_tex(&self, base: bool) -> Option<(u32, u32, Vec<u8>)> {
        let o = self.outs.as_ref()?;
        let row = align256(o.w * 4);
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("snapshot"),
            size: (row * o.h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("snapshot") });
        copy_out(&mut enc, if base { &o.base[o.cur] } else { &o.out }, &buf, row);
        let idx = self.queue.submit(Some(enc.finish()));
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(idx));
        let view = buf.slice(..).get_mapped_range();
        let mut v = Vec::with_capacity((o.w * o.h * 4) as usize);
        for r in 0..o.h as usize {
            let s = r * row as usize;
            v.extend_from_slice(&view[s..s + o.w as usize * 4]);
        }
        Some((o.w, o.h, v))
    }
}

/// Нагрузочный тест: занять видеокарту «чужой» тяжёлой работой (как игра), чтобы измерить,
/// как при этом ведёт себя обработка видео в другом процессе.
pub fn burn(seconds: f64) {
    let Ok(dev) = create_device() else { return };
    let mut gpu = Gpu::new(dev.device, dev.queue);
    let (w, h) = (3840u32, 2160u32);
    let nv = vec![128u8; (w * h * 3 / 2) as usize];
    let img = SrcImage::Nv12 { w, h, data: &nv, full_range: false, bt709: true };
    let p = FrameParams {
        out: (w, h),
        crop: [0.0, 0.0, 1.0, 1.0],
        rot: [1.0, 0.0, 0.0, 1.0],
        dst: [0.0, 0.0, 1.0, 1.0],
        minify: 1.0,
        denoise: 0.5,
        saturation: 1.1,
        vibrance: 0.2,
        sharpen: 0.5,
        vignette: 0.2,
        clarity: 0.3,
        want_stats: false,
        focus_origin: (0.0, 0.0),
        focus_step: 1.0,
        vcam: false,
        relay: None,
        preview: None,
        det: None,
        seg: false,
        bg_mode: 0,
        bg_blur: 0.5,
        bg_color: [0.0; 3],
        skin: 0.0,
        faces: [[0.0; 4]; 2],
        beauty: None,
        mesh: None,
        compare: false,
        peaking: false,
        zebra: false,
        time: 0.0,
    };
    gpu.process(&img, &p);
    let t0 = Instant::now();
    let mut n = 0u64;
    while t0.elapsed().as_secs_f64() < seconds {
        gpu.burn_once(&p);
        n += 1;
    }
    println!("нагрузка: {:.0} проходов 4K в секунду", n as f64 / t0.elapsed().as_secs_f64());
}

fn make_tex(device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat, target: bool) -> Tex {
    make_tex_with(device, w, h, format, target, &[])
}

fn make_tex_with(device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat, target: bool, view_formats: &[wgpu::TextureFormat]) -> Tex {
    let mut usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
    if target {
        usage |= wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    }
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats,
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    Tex { tex, view, w: w.max(1), h: h.max(1) }
}

fn copy_out(enc: &mut wgpu::CommandEncoder, t: &Tex, buf: &wgpu::Buffer, bytes_per_row: u32) {
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: &t.tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo {
            buffer: buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: Some(t.h) },
        },
        wgpu::Extent3d { width: t.w, height: t.h, depth_or_array_layers: 1 },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(out: (u32, u32)) -> FrameParams {
        FrameParams {
            out,
            crop: [0.0, 0.0, 1.0, 1.0],
            rot: [1.0, 0.0, 0.0, 1.0],
            dst: [0.0, 0.0, 1.0, 1.0],
            minify: 0.0,
            denoise: 0.0,
            saturation: 1.0,
            vibrance: 0.0,
            sharpen: 0.0,
            vignette: 0.0,
            clarity: 0.0,
            want_stats: true,
            focus_origin: (0.0, 0.0),
            focus_step: 1.0,
            vcam: true,
            relay: Some((640, 360)),
            preview: Some((192, 108)),
            det: None,
            seg: false,
            bg_mode: 0,
            bg_blur: 0.5,
            bg_color: [0.0; 3],
            skin: 0.0,
            faces: [[0.0; 4]; 2],
        beauty: None,
        mesh: None,
            compare: false,
            peaking: false,
            zebra: false,
            time: 0.0,
        }
    }

    /// Серый кадр проходит весь конвейер без искажений: проверяет матрицы YUV↔RGB,
    /// раскладку NV12 на выходе и чтение результатов с видеокарты.
    #[test]
    fn gray_frame_roundtrip() {
        let Ok(dev) = create_device() else {
            eprintln!("нет видеокарты — тест пропущен");
            return;
        };
        let mut gpu = Gpu::new(dev.device, dev.queue);
        let (w, h) = (320u32, 180u32);
        let n = (w * h) as usize;
        let mut nv = vec![128u8; n + n / 2];
        // левая половина темнее — проверим, что кадр не перевёрнут и не отзеркален
        for y in 0..h as usize {
            for x in 0..w as usize / 2 {
                nv[y * w as usize + x] = 64;
            }
        }
        let img = SrcImage::Nv12 { w, h, data: &nv, full_range: false, bt709: true };
        let mut out = gpu.process(&img, &params((w, h)));
        out = gpu.process(&img, &params((w, h)));
        let (ow, oh, rgba) = gpu.read_out().unwrap();
        assert_eq!((ow, oh), (w, h));
        let px = |x: usize, y: usize| rgba[(y * w as usize + x) * 4] as i32;
        // (128-16)*255/219 = 130, (64-16)*255/219 = 56
        assert!((px(240, 90) - 130).abs() <= 2, "правая половина {}", px(240, 90));
        assert!((px(60, 90) - 56).abs() <= 2, "левая половина {}", px(60, 90));
        let vcam = out.vcam.unwrap();
        assert_eq!(vcam.len(), n + n / 2);
        assert!((vcam[90 * w as usize + 240] as i32 - 128).abs() <= 2, "Y виртуальной камеры {}", vcam[90 * w as usize + 240]);
        assert!((vcam[n + 10] as i32 - 128).abs() <= 2 && (vcam[n + 11] as i32 - 128).abs() <= 2, "цветность серого");
        let (rw, rh, relay) = out.relay.unwrap();
        assert_eq!((rw, rh), (640, 360));
        // «режим телефона»: полный диапазон и вдвое больший кадр
        assert!((relay[180 * 640 + 480] as i32 - 130).abs() <= 2, "Y режима телефона {}", relay[180 * 640 + 480]);
        let stats = out.stats.unwrap();
        assert_eq!(stats.rgba.len(), (STAT_W * STAT_H * 4) as usize);
        let right = stats.rgba[((54 * STAT_W + 150) * 4) as usize] as i32;
        assert!((right - 130).abs() <= 3, "замеры {right}");
        assert_eq!(stats.focus.len(), (FOCUS_W * FOCUS_H) as usize);
        let (pw, ph, pv) = out.preview.unwrap();
        assert_eq!((pw, ph, pv.len()), (192, 108, 192 * 108 * 4));
        assert!((pv[(54 * 192 + 150) * 4] as i32 - 130).abs() <= 3 && (pv[(54 * 192 + 30) * 4] as i32 - 56).abs() <= 3, "предпросмотр");
    }

    /// Источник RGBA (MJPEG с телефона) и поворот на 180°.
    #[test]
    fn rgba_source_and_rotation() {
        let Ok(dev) = create_device() else { return };
        let mut gpu = Gpu::new(dev.device, dev.queue);
        let (w, h) = (64u32, 64u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let o = (y * w as usize + x) * 4;
                px[o] = if y < 32 { 200 } else { 40 }; // верх красный ярче
                px[o + 3] = 255;
            }
        }
        let img = SrcImage::Rgba { w, h, data: &px };
        let mut p = params((w, h));
        p.relay = None;
        p.vcam = false;
        p.preview = None;
        gpu.process(&img, &p);
        let (_, _, a) = gpu.read_out().unwrap();
        assert!(a[(10 * 64 + 32) * 4] > 180 && a[(54 * 64 + 32) * 4] < 60);
        p.rot = [-1.0, 0.0, 0.0, -1.0];
        gpu.process(&img, &p);
        let (_, _, b) = gpu.read_out().unwrap();
        assert!(b[(10 * 64 + 32) * 4] < 60 && b[(54 * 64 + 32) * 4] > 180, "после поворота верх и низ меняются местами");
    }
}
