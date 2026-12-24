//! Заголовок H.264 (SPS → VUI).
//!
//! 1. Читаем, в каком диапазоне и с какой цветовой матрицей телефон кодирует видео:
//!    от этого зависит, не уедут ли цвета и контраст при декодировании.
//! 2. Дописываем в заголовок «кадры идут по порядку, держать их не нужно»
//!    (bitstream_restriction, max_num_reorder_frames = 0). Айфон этого не сообщает, и
//!    декодер Windows на всякий случай держит у себя пять кадров — замер: кадр выходил
//!    через 83 мс после своего пакета. С поправкой — сразу.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vui {
    pub full_range: bool,
    /// matrix_coefficients: 1 — BT.709, 5/6 — BT.601; None — не указано
    pub matrix: Option<u8>,
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 8)?;
        let b = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(b as u32)
    }
    fn u(&mut self, n: u32) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.u(zeros)?)
    }
    fn se(&mut self) -> Option<i32> {
        let k = self.ue()?;
        Some(if k % 2 == 1 { (k / 2 + 1) as i32 } else { -((k / 2) as i32) })
    }
}

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    cur: u32,
    n: u32,
}

impl Writer {
    fn u(&mut self, bits: u32, v: u32) {
        for i in (0..bits).rev() {
            self.cur = (self.cur << 1) | ((v >> i) & 1);
            self.n += 1;
            if self.n == 8 {
                self.out.push(self.cur as u8);
                self.cur = 0;
                self.n = 0;
            }
        }
    }
    fn ue(&mut self, v: u32) {
        let x = v + 1;
        let bits = 32 - x.leading_zeros();
        self.u(bits - 1, 0);
        self.u(bits, x);
    }
    /// завершающий бит RBSP и выравнивание до байта
    fn finish(mut self) -> Vec<u8> {
        self.u(1, 1);
        while self.n != 0 {
            self.u(1, 0);
        }
        self.out
    }
}

struct Parsed {
    vui: Vui,
    max_ref: u32,
    /// позиция бита vui_parameters_present_flag
    vui_flag_pos: usize,
    /// позиция бита bitstream_restriction_flag (если VUI есть)
    restriction_pos: Option<usize>,
    /// max_num_reorder_frames, если уже указано
    reorder: Option<u32>,
}

/// Границы SPS внутри потока Annex-B: (начало заголовка NAL, конец).
fn locate(annexb: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 4 < annexb.len() {
        if annexb[i] == 0 && annexb[i + 1] == 0 && annexb[i + 2] == 1 {
            let start = i + 3;
            if annexb[start] & 0x1F == 7 {
                let mut end = annexb.len();
                let mut j = start + 1;
                while j + 2 < annexb.len() {
                    if annexb[j] == 0 && annexb[j + 1] == 0 && (annexb[j + 2] == 1 || annexb[j + 2] == 0) {
                        end = j;
                        break;
                    }
                    j += 1;
                }
                return Some((start, end));
            }
            i = start;
        } else {
            i += 1;
        }
    }
    None
}

/// Убрать байты защиты от ложных стартовых кодов: 00 00 03 → 00 00.
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    rbsp
}

fn escape(rbsp: &[u8], out: &mut Vec<u8>) {
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
}

fn hrd(r: &mut Bits) -> Option<()> {
    let cpb = r.ue()?.min(31);
    r.u(8)?; // bit_rate_scale, cpb_size_scale
    for _ in 0..=cpb {
        r.ue()?;
        r.ue()?;
        r.u(1)?;
    }
    r.u(20)?; // четыре поля длины по 5 бит
    Some(())
}

fn parse(rbsp: &[u8]) -> Option<Parsed> {
    let mut r = Bits { data: rbsp, pos: 0 };
    let profile = r.u(8)?;
    r.u(16)?; // флаги ограничений и уровень
    r.ue()?; // seq_parameter_set_id
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let chroma = r.ue()?;
        if chroma == 3 {
            r.u(1)?;
        }
        r.ue()?; // bit_depth_luma_minus8
        r.ue()?; // bit_depth_chroma_minus8
        r.u(1)?; // qpprime_y_zero_transform_bypass_flag
        if r.u(1)? == 1 {
            for i in 0..if chroma != 3 { 8 } else { 12 } {
                if r.u(1)? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + r.se()? + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => {
            r.u(1)?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()?.min(255) {
                r.se()?;
            }
        }
        _ => {}
    }
    let max_ref = r.ue()?;
    r.u(1)?; // gaps_in_frame_num_value_allowed_flag
    r.ue()?; // pic_width_in_mbs_minus1
    r.ue()?; // pic_height_in_map_units_minus1
    if r.u(1)? == 0 {
        r.u(1)?; // mb_adaptive_frame_field_flag
    }
    r.u(1)?; // direct_8x8_inference_flag
    if r.u(1)? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let vui_flag_pos = r.pos;
    let mut p = Parsed { vui: Vui { full_range: false, matrix: None }, max_ref, vui_flag_pos, restriction_pos: None, reorder: None };
    if r.u(1)? == 0 {
        return Some(p); // VUI нет — значения по умолчанию
    }
    if r.u(1)? == 1 && r.u(8)? == 255 {
        r.u(32)?; // sar_width, sar_height
    }
    if r.u(1)? == 1 {
        r.u(1)?; // overscan_appropriate_flag
    }
    if r.u(1)? == 1 {
        r.u(3)?; // video_format
        p.vui.full_range = r.u(1)? == 1;
        if r.u(1)? == 1 {
            r.u(16)?; // colour_primaries, transfer_characteristics
            p.vui.matrix = Some(r.u(8)? as u8);
        }
    }
    // дальше — только чтобы дойти до bitstream_restriction; если не получилось, цвет уже прочитан
    let rest = (|| -> Option<(usize, Option<u32>)> {
        if r.u(1)? == 1 {
            r.ue()?;
            r.ue()?; // chroma_sample_loc_type
        }
        if r.u(1)? == 1 {
            r.u(32)?;
            r.u(32)?;
            r.u(1)?; // timing_info
        }
        let nal = r.u(1)? == 1;
        if nal {
            hrd(&mut r)?;
        }
        let vcl = r.u(1)? == 1;
        if vcl {
            hrd(&mut r)?;
        }
        if nal || vcl {
            r.u(1)?; // low_delay_hrd_flag
        }
        r.u(1)?; // pic_struct_present_flag
        let pos = r.pos;
        let mut reorder = None;
        if r.u(1)? == 1 {
            r.u(1)?;
            for _ in 0..4 {
                r.ue()?;
            }
            reorder = Some(r.ue()?);
        }
        Some((pos, reorder))
    })();
    if let Some((pos, reorder)) = rest {
        p.restriction_pos = Some(pos);
        p.reorder = reorder;
    }
    Some(p)
}

/// Найти SPS в потоке Annex-B и прочитать из него VUI.
pub fn find(annexb: &[u8]) -> Option<Vui> {
    let (start, end) = locate(annexb)?;
    parse(&unescape(&annexb[start + 1..end])).map(|p| p.vui)
}

/// Вернуть поток, в SPS которого сказано «кадры по порядку, задержка вывода не нужна».
/// None — SPS нет, он уже такой или его не удалось разобрать (тогда поток не трогаем).
pub fn low_delay(annexb: &[u8]) -> Option<Vec<u8>> {
    let (start, end) = locate(annexb)?;
    let rbsp = unescape(&annexb[start + 1..end]);
    let p = parse(&rbsp)?;
    if p.reorder == Some(0) {
        return None;
    }
    let mut src = Bits { data: &rbsp, pos: 0 };
    let mut w = Writer::default();
    match p.restriction_pos {
        Some(pos) => {
            for _ in 0..pos {
                w.u(1, src.bit()?);
            }
        }
        None => {
            // VUI нет (или он необычный и до конца не разобран — тогда не рискуем)
            if rbsp.get(p.vui_flag_pos / 8).map(|b| (b >> (7 - p.vui_flag_pos % 8)) & 1) != Some(0) {
                return None;
            }
            for _ in 0..p.vui_flag_pos {
                w.u(1, src.bit()?);
            }
            w.u(1, 1); // vui_parameters_present_flag
            w.u(8, 0); // aspect, overscan, video_signal, chroma_loc, timing, nal_hrd, vcl_hrd, pic_struct — нет
        }
    }
    w.u(1, 1); // bitstream_restriction_flag
    w.u(1, 1); // motion_vectors_over_pic_boundaries_flag
    w.ue(2); // max_bytes_per_pic_denom (значение по умолчанию)
    w.ue(1); // max_bits_per_mb_denom
    w.ue(16); // log2_max_mv_length_horizontal
    w.ue(16); // log2_max_mv_length_vertical
    w.ue(0); // max_num_reorder_frames — кадры выходят в порядке декодирования
    w.ue(p.max_ref.clamp(1, 16)); // max_dec_frame_buffering
    let body = w.finish();
    let mut out = Vec::with_capacity(annexb.len() + 16);
    out.extend_from_slice(&annexb[..=start]);
    escape(&body, &mut out);
    out.extend_from_slice(&annexb[end..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SPS профиля High 1280×720; `vui` — добавить ли сведения о цвете.
    fn sps(vui: Option<(bool, u8)>, timing: bool) -> Vec<u8> {
        let mut w = Writer::default();
        w.u(8, 100); // profile_idc = High
        w.u(8, 0);
        w.u(8, 31);
        w.ue(0); // sps id
        w.ue(1); // chroma 4:2:0
        w.ue(0);
        w.ue(0);
        w.u(1, 0);
        w.u(1, 0); // без матриц квантования
        w.ue(0); // log2_max_frame_num
        w.ue(0); // pic_order_cnt_type
        w.ue(2);
        w.ue(2); // max_num_ref_frames
        w.u(1, 0);
        w.ue(79); // ширина в макроблоках − 1
        w.ue(44);
        w.u(1, 1); // frame_mbs_only
        w.u(1, 1);
        w.u(1, 0); // без обрезки
        match vui {
            None => w.u(1, 0),
            Some((full, matrix)) => {
                w.u(1, 1); // VUI есть
                w.u(1, 0); // aspect ratio нет
                w.u(1, 0); // overscan нет
                w.u(1, 1); // video_signal_type есть
                w.u(3, 5);
                w.u(1, full as u32);
                w.u(1, 1);
                w.u(8, 1);
                w.u(8, 1);
                w.u(8, matrix as u32);
                w.u(1, 0); // chroma_loc нет
                w.u(1, timing as u32);
                if timing {
                    w.u(32, 1);
                    w.u(32, 120);
                    w.u(1, 0);
                }
                w.u(1, 0); // nal_hrd
                w.u(1, 0); // vcl_hrd
                w.u(1, 0); // pic_struct
                w.u(1, 0); // bitstream_restriction нет
            }
        }
        let mut out = vec![0, 0, 0, 1, 0x67];
        escape(&w.finish(), &mut out);
        out.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x84]);
        out
    }

    fn parsed(annexb: &[u8]) -> Parsed {
        let (s, e) = locate(annexb).unwrap();
        parse(&unescape(&annexb[s + 1..e])).unwrap()
    }

    #[test]
    fn reads_range_and_matrix() {
        assert_eq!(find(&sps(Some((true, 6)), false)), Some(Vui { full_range: true, matrix: Some(6) }));
        assert_eq!(find(&sps(Some((false, 1)), true)), Some(Vui { full_range: false, matrix: Some(1) }));
        assert_eq!(find(&sps(None, false)), Some(Vui { full_range: false, matrix: None }));
        assert_eq!(find(&[0, 0, 0, 1, 0x65, 1, 2, 3, 4]), None);
        assert_eq!(find(&[]), None);
    }

    #[test]
    fn adds_low_delay_hint() {
        for src in [sps(Some((true, 6)), true), sps(Some((false, 1)), false), sps(None, false)] {
            let before = parsed(&src);
            assert_eq!(before.reorder, None);
            let out = low_delay(&src).expect("поправка");
            let after = parsed(&out);
            assert_eq!(after.reorder, Some(0), "кадры должны выходить по порядку");
            assert_eq!(after.vui, before.vui, "сведения о цвете не должны измениться");
            assert_eq!(after.max_ref, 2);
            // остальные NAL (PPS, сам кадр) остались на месте
            assert!(out.ends_with(&[0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x84]));
            // повторная поправка не нужна
            assert!(low_delay(&out).is_none());
        }
        assert!(low_delay(&[0, 0, 0, 1, 0x65, 1, 2, 3, 4]).is_none());
    }
}
