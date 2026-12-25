// Все проходы — один полноэкранный треугольник. Параметры прохода лежат в восьми vec4.

struct U {
    a: vec4f,
    b: vec4f,
    c: vec4f,
    d: vec4f,
    e: vec4f,
    f: vec4f,
    g: vec4f,
    h: vec4f,
};

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var t0: texture_2d<f32>;
@group(0) @binding(2) var t1: texture_2d<f32>;
@group(0) @binding(3) var t2: texture_2d<f32>;
@group(0) @binding(4) var t3: texture_2d<f32>;
@group(0) @binding(5) var samp: sampler;
@group(0) @binding(6) var t4: texture_2d<f32>;

// Эффекты лица. Координаты внутри лица — доли выпрямленного квадрата вокруг него.
struct Face {
    m: vec4f,      // доли кадра → доли квадрата: матрица
    o: vec4f,      // сдвиг (x, y), сила 0..1, анфас 0..1
    inv: vec4f,    // обратная матрица
    skin: vec4f,   // средний цвет кожи до цветокоррекции; w — сторона квадрата в пикселях
    eye1: vec4f,   // центр, радиус
    eye2: vec4f,
    under1: vec4f, // центр, полуоси
    under2: vec4f,
    blush1: vec4f,
    blush2: vec4f,
    nose: vec4f,   // центр, радиус
    jaw1: vec4f,   // точки челюсти попарно
    jaw2: vec4f,
    jaw3: vec4f,
};
struct Beauty {
    a: vec4f,     // гладкость, ровный тон, сияние, круги под глазами
    b: vec4f,     // ярче глаза, белее зубы, помада, румяна
    c: vec4f,     // овал, больше глаза, тоньше нос, сколько лиц
    lips: vec4f,
    blush: vec4f,
    face: array<Face, 2>,
};
@group(0) @binding(7) var<uniform> fx: Beauty;
@group(0) @binding(8) var tmask: texture_2d<f32>; // маски двух лиц рядом: кожа, губы, глаза, рот

struct VOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut {
    var o: VOut;
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    o.pos = vec4f(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2f(p.x, 1.0 - p.y);
    return o;
}

const LUMA = vec3f(0.299, 0.587, 0.114);

// ───────────────────────────── 1. база: геометрия + YUV→RGB + шумоподавление ────
// a = обрезка в повёрнутом кадре (x0, y0, w, h), b = матрица поворота/зеркала,
// c = куда кладём картинку в выходном кадре (x0, y0, w, h),
// d = (источник RGBA?, полный диапазон?, BT.709?, сила шумоподавления),
// e = (out_w, out_h, src_w, src_h), f = (есть прошлый кадр?, шаг сглаживания при уменьшении)

fn src_rgb(uv: vec2f) -> vec3f {
    if (u.d.x > 0.5) {
        return textureSampleLevel(t0, samp, uv, 0.0).rgb;
    }
    let y = textureSampleLevel(t0, samp, uv, 0.0).r;
    let c = textureSampleLevel(t1, samp, uv, 0.0).rg;
    var yy = y;
    var cb = c.x - 0.5;
    var cr = c.y - 0.5;
    if (u.d.y < 0.5) {
        yy = (y - 16.0 / 255.0) * (255.0 / 219.0);
        cb = cb * (255.0 / 224.0);
        cr = cr * (255.0 / 224.0);
    }
    if (u.d.z > 0.5) {
        return vec3f(yy + 1.5748 * cr, yy - 0.187324 * cb - 0.468124 * cr, yy + 1.8556 * cb);
    }
    return vec3f(yy + 1.402 * cr, yy - 0.344136 * cb - 0.714136 * cr, yy + 1.772 * cb);
}

fn map_uv(o: vec2f) -> vec2f {
    let t = (o - u.c.xy) / u.c.zw;
    let p = u.a.xy + t * u.a.zw - vec2f(0.5);
    return vec2f(u.b.x * p.x + u.b.y * p.y, u.b.z * p.x + u.b.w * p.y) + vec2f(0.5);
}

fn base_at(o: vec2f) -> vec3f {
    let px = u.f.y / u.e.xy;
    var col = src_rgb(map_uv(o + px * vec2f(-0.25, -0.25)));
    col += src_rgb(map_uv(o + px * vec2f(0.25, -0.25)));
    col += src_rgb(map_uv(o + px * vec2f(-0.25, 0.25)));
    col += src_rgb(map_uv(o + px * vec2f(0.25, 0.25)));
    return clamp(col * 0.25, vec3f(0.0), vec3f(1.0));
}

@fragment
fn fs_base(in: VOut) -> @location(0) vec4f {
    let t = (in.uv - u.c.xy) / u.c.zw;
    if (t.x < 0.0 || t.y < 0.0 || t.x > 1.0 || t.y > 1.0) {
        return vec4f(0.0, 0.0, 0.0, 1.0);
    }
    var col = base_at(in.uv);
    let s = u.d.w;
    if (u.f.x > 0.5 && s > 0.01) {
        // временное шумоподавление: где картинка не двигалась — подмешиваем прошлый кадр
        let prev = textureSampleLevel(t2, samp, in.uv, 0.0).rgb;
        let px = 1.0 / u.e.xy;
        var d = abs(dot(col - prev, LUMA));
        let o1 = vec2f(5.0, 2.0) * px;
        let o2 = vec2f(-2.0, 5.0) * px;
        d += abs(dot(src_rgb(map_uv(in.uv + o1)) - textureSampleLevel(t2, samp, in.uv + o1, 0.0).rgb, LUMA));
        d += abs(dot(src_rgb(map_uv(in.uv - o1)) - textureSampleLevel(t2, samp, in.uv - o1, 0.0).rgb, LUMA));
        d += abs(dot(src_rgb(map_uv(in.uv + o2)) - textureSampleLevel(t2, samp, in.uv + o2, 0.0).rgb, LUMA));
        d += abs(dot(src_rgb(map_uv(in.uv - o2)) - textureSampleLevel(t2, samp, in.uv - o2, 0.0).rgb, LUMA));
        d = d * 0.2;
        let thr = (5.0 + 13.0 * s) / 255.0;
        let w = clamp((thr - d) / thr, 0.0, 1.0) * min(0.88, 0.45 + 0.5 * s);
        col = mix(col, prev, w);
    }
    return vec4f(col, 1.0);
}

// Маленькая копия всего кадра телефона (без обрезки) — на ней ищем лица.
// a, b, c, d — как у базы; e = (ширина, высота цели)
@fragment
fn fs_det(in: VOut) -> @location(0) vec4f {
    let px = 0.25 / u.e.xy;
    var col = vec3f(0.0);
    for (var j = -1.5; j < 2.0; j += 1.0) {
        for (var i = -1.5; i < 2.0; i += 1.0) {
            col += src_rgb(map_uv(in.uv + vec2f(i, j) * px));
        }
    }
    return vec4f(clamp(col / 16.0, vec3f(0.0), vec3f(1.0)), 1.0);
}

// Вырезка лица для поиска точек: a = центр квадрата (доли повёрнутого кадра),
// g и h = его стороны, b = поворот кадра, d — как у базы, e = (ширина, высота цели)
@fragment
fn fs_mesh(in: VOut) -> @location(0) vec4f {
    let px = 0.25 / u.e.xy;
    var col = vec3f(0.0);
    for (var j = -1.0; j < 1.5; j += 2.0) {
        for (var i = -1.0; i < 1.5; i += 2.0) {
            let t = in.uv + vec2f(i, j) * px - vec2f(0.5);
            let p = u.a.xy + t.x * u.g.xy + t.y * u.h.xy - vec2f(0.5);
            col += src_rgb(vec2f(u.b.x * p.x + u.b.y * p.y, u.b.z * p.x + u.b.w * p.y) + vec2f(0.5));
        }
    }
    return vec4f(clamp(col * 0.25, vec3f(0.0), vec3f(1.0)), 1.0);
}

// ───────────────────────────── 2. размытая копия для «чёткости» ────────────────
// e = (ширина, высота цели), a.x = шаг выборки в текселях источника

@fragment
fn fs_down(in: VOut) -> @location(0) vec4f {
    let px = u.a.x / vec2f(textureDimensions(t0, 0));
    var col = vec3f(0.0);
    for (var j = -1.5; j < 2.0; j += 1.0) {
        for (var i = -1.5; i < 2.0; i += 1.0) {
            col += textureSampleLevel(t0, samp, in.uv + vec2f(i, j) * px, 0.0).rgb;
        }
    }
    return vec4f(col / 16.0, 1.0);
}

// a.x = шаг между выборками в текселях (1.5 — мягкое размытие для «чёткости»)
@fragment
fn fs_blur(in: VOut) -> @location(0) vec4f {
    let px = max(u.a.x, 0.1) / vec2f(textureDimensions(t0, 0));
    var col = vec3f(0.0);
    var wsum = 0.0;
    for (var j = -2.0; j < 2.5; j += 1.0) {
        for (var i = -2.0; i < 2.5; i += 1.0) {
            let w = exp(-(i * i + j * j) / 3.2);
            col += textureSampleLevel(t0, samp, in.uv + vec2f(i, j) * px, 0.0).rgb * w;
            wsum += w;
        }
    }
    return vec4f(col / wsum, 1.0);
}

// ───────────────────────────── 3. цвет: таблица, насыщенность, чёткость, резкость ─
// t0 = база, t1 = таблица 256×1, t2 = размытая копия, t3 = силуэт человека, t4 = размытый фон
// a = (насыщенность, сочность, резкость, виньетка),
// b = (чёткость, фон: 0 нет / 1 размытие / 2 цвет, сглаживание кожи, —), c = цвет фона,
// e = (out_w, out_h), f и g = лица (x, y, w, h в долях кадра), h.x = силуэт готов

fn lut3(c: vec3f) -> vec3f {
    let s = clamp(c, vec3f(0.0), vec3f(1.0)) * (255.0 / 256.0) + vec3f(0.5 / 256.0);
    return vec3f(
        textureSampleLevel(t1, samp, vec2f(s.r, 0.5), 0.0).r,
        textureSampleLevel(t1, samp, vec2f(s.g, 0.5), 0.0).g,
        textureSampleLevel(t1, samp, vec2f(s.b, 0.5), 0.0).b);
}

fn satur(c: vec3f) -> vec3f {
    var o = c;
    let vib = u.a.y;
    if (abs(vib) > 0.01) {
        let mx = max(o.r, max(o.g, o.b));
        let mn = min(o.r, min(o.g, o.b));
        if (mx > 0.0001) {
            let s = (mx - mn) / mx;
            var ns = s * (1.0 + vib * (1.0 - s * 0.5));
            if (vib > 0.0) {
                ns = s * (1.0 + vib * 1.1 * (1.0 - s));
            }
            if (s > 0.0001) {
                o = vec3f(mx) - (vec3f(mx) - o) * (clamp(ns, 0.0, 1.0) / s);
            }
        }
    }
    let l = dot(o, LUMA);
    o = vec3f(l) + (o - vec3f(l)) * u.a.x;
    return clamp(o, vec3f(0.0), vec3f(1.0));
}

fn graded(uv: vec2f) -> vec3f {
    return satur(lut3(textureSampleLevel(t0, samp, uv, 0.0).rgb));
}

// Силуэт: маска маленькая (192×192), поэтому усредняем соседей и подтягиваем границу.
fn person(uv: vec2f) -> f32 {
    let px = 1.2 / vec2f(textureDimensions(t3, 0));
    var m = textureSampleLevel(t3, samp, uv, 0.0).r * 0.4;
    m += textureSampleLevel(t3, samp, uv + vec2f(px.x, 0.0), 0.0).r * 0.15;
    m += textureSampleLevel(t3, samp, uv - vec2f(px.x, 0.0), 0.0).r * 0.15;
    m += textureSampleLevel(t3, samp, uv + vec2f(0.0, px.y), 0.0).r * 0.15;
    m += textureSampleLevel(t3, samp, uv - vec2f(0.0, px.y), 0.0).r * 0.15;
    return clamp((m - 0.35) / 0.3, 0.0, 1.0);
}

// Насколько точка внутри овала лица (с запасом на лоб и подбородок).
fn in_face(uv: vec2f, rect: vec4f) -> f32 {
    if (rect.z <= 0.0) {
        return 0.0;
    }
    let center = rect.xy + rect.zw * 0.5;
    let radius = rect.zw * vec2f(0.60, 0.69);
    return 1.0 - smoothstep(0.7, 1.0, length((uv - center) / radius));
}

fn is_skin(c: vec3f) -> f32 {
    let y = dot(c, LUMA);
    let cr = (c.r - y) * 0.713 + 0.5;
    let cb = (c.b - y) * 0.564 + 0.5;
    let k = smoothstep(0.50, 0.53, cr) * (1.0 - smoothstep(0.68, 0.71, cr))
          * smoothstep(0.29, 0.31, cb) * (1.0 - smoothstep(0.51, 0.53, cb));
    return k * step(0.157, y);
}

// Сглаживание кожи: усредняем только с похожими по цвету соседями — края (глаза, губы,
// волосы) остаются резкими.
fn smooth_skin(uv: vec2f, c0: vec3f) -> vec3f {
    let px = (u.e.y / 720.0) / u.e.xy;
    let sigma = (22.0 + 38.0 * u.b.z) / 255.0;
    var acc = c0;
    var wsum = 1.0;
    for (var k = 0; k < 12; k += 1) {
        let ang = f32(k) * 0.5236;
        var r = 3.0;
        if (k % 2 == 1) {
            r = 6.5;
        }
        let s = graded(uv + vec2f(cos(ang), sin(ang)) * r * px);
        let d = s - c0;
        let w = exp(-dot(d, d) / (6.0 * sigma * sigma));
        acc += s * w;
        wsum += w;
    }
    return acc / wsum;
}

// ── лицо ──
fn face_t(f: Face, uv: vec2f) -> vec2f {
    return vec2f(f.m.x * uv.x + f.m.y * uv.y, f.m.z * uv.x + f.m.w * uv.y) + f.o.xy;
}

fn bump(d: f32) -> f32 {
    let q = clamp(1.0 - d * d, 0.0, 1.0);
    return q * q;
}

fn spot(t: vec2f, e: vec4f) -> f32 {
    return 1.0 - smoothstep(0.25, 1.0, length((t - e.xy) / max(e.zw, vec2f(0.004))));
}

// Откуда взять точку кадра, если лицо сделать стройнее, глаза больше, а нос тоньше.
fn face_warp(f: Face, uv: vec2f) -> vec2f {
    let t = face_t(f, uv);
    if (t.x < 0.0 || t.y < 0.0 || t.x > 1.0 || t.y > 1.0) {
        return uv;
    }
    let k = f.o.z * f.o.w;
    var d = vec2f(0.0);
    if (fx.c.x > 0.005) {
        let mid = vec2f(f.nose.x, f.nose.y);
        var pts = array<vec2f, 6>(f.jaw1.xy, f.jaw1.zw, f.jaw2.xy, f.jaw2.zw, f.jaw3.xy, f.jaw3.zw);
        for (var i = 0; i < 6; i += 1) {
            let w = bump(length(t - pts[i]) / 0.21);
            d += normalize(pts[i] - mid + vec2f(0.0001)) * w * 0.021 * fx.c.x;
        }
    }
    if (fx.c.y > 0.005) {
        d -= (t - f.eye1.xy) * bump(length(t - f.eye1.xy) / f.eye1.z) * 0.20 * fx.c.y;
        d -= (t - f.eye2.xy) * bump(length(t - f.eye2.xy) / f.eye2.z) * 0.20 * fx.c.y;
    }
    if (fx.c.z > 0.005) {
        let v = t - f.nose.xy;
        d.x += v.x * bump(length(v * vec2f(1.0, 0.8)) / f.nose.z) * 0.30 * fx.c.z;
    }
    d *= k;
    return uv + vec2f(f.inv.x * d.x + f.inv.y * d.y, f.inv.z * d.x + f.inv.w * d.y);
}

// Кожа без мелких неровностей: усредняем похожие по цвету точки на трёх кольцах.
fn even_skin(uv: vec2f, c0: vec3f, side: f32) -> vec3f {
    let px = 1.0 / u.e.xy;
    let sigma = 0.045 + 0.05 * fx.a.x;
    var acc = c0;
    var wsum = 1.0;
    for (var k = 0; k < 24; k += 1) {
        let ring = k / 8;
        let ang = f32(k) * 0.7854 + f32(ring) * 0.31;
        let r = side * (0.004 + 0.0075 * f32(ring));
        let s = textureSampleLevel(t0, samp, uv + vec2f(cos(ang), sin(ang)) * r * px, 0.0).rgb;
        let d = s - c0;
        let w = exp(-dot(d, d) / (2.0 * sigma * sigma));
        acc += s * w;
        wsum += w;
    }
    return acc / wsum;
}

// Перекрасить в цвет `tint`, сохранив свет и тени.
fn recolor(c: vec3f, tint: vec3f, dark: f32) -> vec3f {
    let y = dot(c, LUMA);
    let ty = max(dot(tint, LUMA), 0.04);
    let ny = y * mix(1.0, clamp(ty / 0.42, 0.45, 1.15), dark);
    return clamp(tint * (ny / ty), vec3f(0.0), vec3f(1.0));
}

struct Skinned {
    c: vec3f,
    skin: f32,
};

fn beautify(i: i32, uv: vec2f, cin: vec3f, c0: vec3f) -> Skinned {
    var f = fx.face[0];
    if (i == 1) {
        f = fx.face[1];
    }
    var r: Skinned;
    r.c = cin;
    r.skin = 0.0;
    let t = face_t(f, uv);
    if (f.o.z < 0.01 || t.x < 0.0 || t.y < 0.0 || t.x > 1.0 || t.y > 1.0) {
        return r;
    }
    // маска соседнего лица начинается сразу за краем — отступаем на полточки
    let mx = (clamp(t.x, 0.003, 0.997) + f32(i)) * 0.5;
    let m = textureSampleLevel(tmask, samp, vec2f(mx, t.y), 0.0) * f.o.z;
    let tone = satur(lut3(f.skin.rgb));
    let ty = max(dot(tone, LUMA), 0.03);
    let y0 = dot(c0, LUMA);
    // волосы, оправа, рука другого цвета — не кожа
    let dc = (c0 - vec3f(y0)) / max(y0, 0.05) - (tone - vec3f(ty)) / ty;
    let like = (1.0 - smoothstep(0.22, 0.50, length(dc))) * smoothstep(0.30, 0.52, y0 / ty);
    let skin = m.r * like;
    var c = r.c;
    if (skin > 0.01) {
        if (fx.a.x > 0.01) {
            let s = satur(lut3(even_skin(uv, textureSampleLevel(t0, samp, uv, 0.0).rgb, f.skin.w)));
            r.skin = skin * min(0.92, 0.35 + 0.6 * fx.a.x);
            c = mix(c, s, r.skin);
        }
        if (fx.a.y > 0.01) {
            // ровный тон: оттенок тянем к среднему, свет и тени оставляем
            let y = dot(c, LUMA);
            c = mix(c, tone * (y / ty), skin * fx.a.y * 0.6);
        }
        if (fx.a.w > 0.01) {
            let w = max(spot(t, f.under1), spot(t, f.under2)) * m.r * fx.a.w;
            let y = dot(c, LUMA);
            let lift = clamp((ty * 1.04 - y) / ty, 0.0, 0.5);
            c = mix(c, mix(c, tone * (y / ty), 0.5) * (1.0 + lift * 0.9 + 0.05), w);
        }
        if (fx.a.z > 0.01) {
            let g = skin * fx.a.z;
            let y = dot(c, LUMA);
            c = mix(c, vec3f(1.0) - (vec3f(1.0) - c) * (vec3f(1.0) - c * (0.25 + 0.35 * y)), g);
        }
        if (fx.b.w > 0.01) {
            let w = max(spot(t, f.blush1), spot(t, f.blush2)) * skin * fx.b.w;
            c = mix(c, recolor(c, fx.blush.rgb, 0.25), w * 0.42);
        }
    }
    if (m.g > 0.01 && fx.b.z > 0.01) {
        c = mix(c, recolor(c, fx.lips.rgb, 0.7), m.g * fx.b.z * 0.75);
    }
    if (m.b > 0.01 && fx.b.x > 0.01) {
        let y = dot(c, LUMA);
        let g = fx.b.x * m.b;
        c = mix(c, vec3f(y), g * 0.30 * smoothstep(0.25, 0.55, y)) * (1.0 + g * 0.45 * smoothstep(0.08, 0.45, y));
    }
    if (m.a > 0.01 && fx.b.y > 0.01) {
        let hi = max(c.r, max(c.g, c.b));
        let sat = (hi - min(c.r, min(c.g, c.b))) / max(hi, 0.01);
        let y = dot(c, LUMA);
        // зубы светлее и бледнее языка и дёсен
        let w = m.a * fx.b.y * smoothstep(0.35, 0.65, y / ty) * (1.0 - smoothstep(0.38, 0.58, sat));
        c = mix(c, vec3f(y) * vec3f(1.0, 1.0, 1.01) * 1.16, w * 0.75);
    }
    r.c = clamp(c, vec3f(0.0), vec3f(1.0));
    return r;
}

@fragment
fn fs_grade(in: VOut) -> @location(0) vec4f {
    let faces = i32(fx.c.w + 0.5);
    var uv = in.uv;
    if (fx.c.x + fx.c.y + fx.c.z > 0.005) {
        for (var i = 0; i < faces; i += 1) {
            uv = face_warp(fx.face[i], uv);
        }
    }
    let c0 = graded(uv);
    var c = c0;
    if (u.b.x > 0.005) {
        let b = satur(lut3(textureSampleLevel(t2, samp, uv, 0.0).rgb));
        c = c + (c - b) * (u.b.x * 0.7);
    }
    var skin = 0.0;
    if (u.b.z > 0.01) {
        let face = max(in_face(uv, u.f), in_face(uv, u.g));
        if (face > 0.01) {
            skin = face * is_skin(c0) * min(0.85, 0.35 + 0.6 * u.b.z);
            if (skin > 0.01) {
                c = mix(c, smooth_skin(uv, c0), skin);
            }
        }
    }
    for (var i = 0; i < faces; i += 1) {
        let r = beautify(i, uv, c, c0);
        c = r.c;
        skin = max(skin, r.skin);
    }
    if (u.a.z > 0.02) {
        let px = 1.0 / u.e.xy;
        let n = graded(uv + vec2f(px.x, 0.0)) + graded(uv - vec2f(px.x, 0.0))
              + graded(uv + vec2f(0.0, px.y)) + graded(uv - vec2f(0.0, px.y));
        let dg = graded(uv + px) + graded(uv - px)
               + graded(uv + vec2f(px.x, -px.y)) + graded(uv + vec2f(-px.x, px.y));
        let blur = (c0 * 4.0 + n * 2.0 + dg) / 16.0;
        c = c + (c0 - blur) * (u.a.z * 1.5) * (1.0 - skin);
    }
    if (u.b.y > 0.5 && u.h.x > 0.5) {
        var bg = u.c.rgb;
        if (u.b.y < 1.5) {
            bg = satur(lut3(textureSampleLevel(t4, samp, uv, 0.0).rgb));
        }
        c = mix(bg, c, person(uv));
    }
    if (u.a.w > 0.01) {
        let q = in.uv * 2.0 - vec2f(1.0);
        let r = length(q) / 1.41421;
        let t = smoothstep(0.35, 1.0, r);
        c = c * (1.0 - u.a.w * 0.75 * t);
    }
    return vec4f(clamp(c, vec3f(0.0), vec3f(1.0)), 1.0);
}

// ───────────────────────────── 4. RGB → NV12 одним проходом ────────────────────
// Цель R8, высота = 1.5 × высоты кадра: сверху яркость, снизу UVUV…
// a = (W, H, полный диапазон?), c = куда кладём картинку (x0, y0, w, h)

fn fit_rgb(uv: vec2f) -> vec3f {
    let t = (uv - u.c.xy) / u.c.zw;
    if (t.x < 0.0 || t.y < 0.0 || t.x > 1.0 || t.y > 1.0) {
        return vec3f(0.0);
    }
    return textureSampleLevel(t0, samp, t, 0.0).rgb;
}

@fragment
fn fs_nv12(in: VOut) -> @location(0) vec4f {
    let size = u.a.xy;
    let px = floor(in.pos.xy);
    let full = u.a.z > 0.5;
    if (px.y < size.y) {
        var y = dot(fit_rgb((px + vec2f(0.5)) / size), LUMA);
        if (!full) {
            y = y * (219.0 / 255.0) + 16.0 / 255.0;
        }
        return vec4f(y, 0.0, 0.0, 1.0);
    }
    let row = px.y - size.y;
    let cx = floor(px.x * 0.5);
    let rgb = fit_rgb(vec2f(cx * 2.0 + 1.0, row * 2.0 + 1.0) / size);
    var cb = dot(rgb, vec3f(-0.168736, -0.331264, 0.5));
    var cr = dot(rgb, vec3f(0.5, -0.418688, -0.081312));
    if (!full) {
        cb = cb * (224.0 / 255.0);
        cr = cr * (224.0 / 255.0);
    }
    var v = cb;
    if (px.x - cx * 2.0 > 0.5) {
        v = cr;
    }
    return vec4f(v + 0.5, 0.0, 0.0, 1.0);
}

// ───────────────────────────── 5. замеры ────────────────────────────────────────
// Маленькая усреднённая копия базы для автоэкспозиции и баланса белого.

@fragment
fn fs_stat(in: VOut) -> @location(0) vec4f {
    let src = vec2f(textureDimensions(t0, 0));
    let step = (src / u.e.xy) * 0.25;
    var col = vec3f(0.0);
    for (var j = -1.5; j < 2.0; j += 1.0) {
        for (var i = -1.5; i < 2.0; i += 1.0) {
            col += textureSampleLevel(t0, samp, in.uv + vec2f(i, j) * step / src, 0.0).rgb;
        }
    }
    return vec4f(col / 16.0, 1.0);
}

// Яркость участка кадра пиксель-в-пиксель — по ней считается резкость.
// a = (x0, y0, шаг) в пикселях базы

@fragment
fn fs_focus(in: VOut) -> @location(0) vec4f {
    let dim = vec2i(textureDimensions(t0, 0));
    let p = vec2i(u.a.xy + floor(in.pos.xy) * u.a.z);
    let q = clamp(p, vec2i(0), dim - vec2i(1));
    return vec4f(dot(textureLoad(t0, q, 0).rgb, LUMA), 0.0, 0.0, 1.0);
}

// ───────────────────────────── 6. предпросмотр с помощниками ────────────────────
// t0 = готовый кадр, t1 = база («до»). a = (сравнение, пикинг, зебра, время)

@fragment
fn fs_preview(in: VOut) -> @location(0) vec4f {
    var c = textureSampleLevel(t0, samp, in.uv, 0.0).rgb;
    let px = 1.0 / vec2f(textureDimensions(t0, 0));
    if (u.a.y > 0.5) {
        let l = dot(c, LUMA);
        let n = dot(textureSampleLevel(t0, samp, in.uv + vec2f(px.x, 0.0), 0.0).rgb
                  + textureSampleLevel(t0, samp, in.uv - vec2f(px.x, 0.0), 0.0).rgb
                  + textureSampleLevel(t0, samp, in.uv + vec2f(0.0, px.y), 0.0).rgb
                  + textureSampleLevel(t0, samp, in.uv - vec2f(0.0, px.y), 0.0).rgb, LUMA);
        if (abs(n - 4.0 * l) > 0.22) {
            c = vec3f(0.25, 1.0, 0.25);
        }
    }
    if (u.a.z > 0.5) {
        let l = dot(c, LUMA);
        let stripe = floor((in.pos.x + in.pos.y + u.a.w * 40.0) / 6.0);
        if (l >= 0.975 && (stripe - 2.0 * floor(stripe * 0.5)) < 0.5) {
            c = vec3f(1.0, 0.16, 0.16);
        }
    }
    if (u.a.x > 0.5 && in.uv.x < 0.5) {
        c = textureSampleLevel(t1, samp, in.uv, 0.0).rgb;
    }
    return vec4f(c, 1.0);
}
