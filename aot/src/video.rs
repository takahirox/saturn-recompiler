//! A renderer instance has no disc, BIOS or CPU. It consumes one immutable
//! video snapshot per field. Output words have RGBA byte order in Wasm.
use crate::machine::VIDEO_BYTES;
const BG: usize = 0x100000;
const PAL: usize = 0x180000;
const V: usize = 0x181000;
struct View<'a>(&'a [u8]);
#[cfg(all(target_arch = "aarch64", unix))]
fn render_pool() -> Option<rayon::ThreadPool> {
    // Leave a core for the CPU scheduler. Bound contention on phones and
    // keep the worker threads local to the lifetime of the render thread.
    let cpus = std::thread::available_parallelism().ok()?.get();
    if cpus < 3 {
        return None;
    }
    rayon::ThreadPoolBuilder::new()
        .num_threads((cpus - 1).min(3))
        .thread_name(|i| format!("vdp-{i}"))
        .build()
        .ok()
}

#[cfg(all(target_arch = "aarch64", unix))]
thread_local! {
    static POOL: Option<rayon::ThreadPool> = render_pool();
}

// VDP1 rasterization and interlaced framebuffer history finish before
// composition. Each band then reads the same snapshot and sprite plane.
// Keep adjacent even/odd scanlines together for rotation row reuse.
fn compose_rows<T>(
    pixels: &mut [u32],
    w: usize,
    h: usize,
    scratch: fn() -> T,
    draw: impl Fn(usize, &mut [u32], &mut T) + Sync,
) {
    let pixels = &mut pixels[..w * h];
    let band = |start: usize, dst: &mut [u32]| {
        let mut buf = scratch();
        for (i, row) in dst.chunks_exact_mut(w).enumerate() {
            draw(start + i, row, &mut buf);
        }
    };
    #[cfg(all(target_arch = "aarch64", unix))]
    {
        use rayon::prelude::*;
        let done = POOL.with(|pool| {
            let Some(pool) = pool else { return false };
            const LINES: usize = 16;
            pool.install(|| {
                pixels
                    .par_chunks_mut(w * LINES)
                    .enumerate()
                    .for_each(|(i, dst)| band(i * LINES, dst))
            });
            true
        });
        if done {
            return;
        }
    }
    band(0, pixels)
}

#[inline]
fn rgb(c: u16) -> u32 {
    let c = c as u32;
    let p = ((c & 31) << 3) | ((c & 992) << 6) | ((c & 31744) << 9);
    0xff000000 | p | ((p >> 5) & 0x070707)
}
type Point = (i32, i32);
// VDP1 stores the neutral correction as 16 per channel. Interpolate the
// correction on the two polygon edges before interpolating along a span.
#[inline]
fn shade_mix(a: i32, b: i32, (i, n): Point) -> i32 {
    let d = b - a;
    if d == 0 {
        return a;
    }
    a + d.signum()
        * sample_axis(
            i as usize,
            n as usize + 1,
            d.unsigned_abs() as usize + 1,
            d < 0,
        ) as i32
}
// Edge colors are quantized before the horizontal interpolation. All dots
// in a textured line, including diagonal bridges, share its edge pair.
#[inline]
fn shade_edges(shade: [usize; 4], y: Point) -> [Point; 3] {
    [0, 5, 10].map(|shift: usize| {
        let [a, b, c, d] = shade.map(|v| ((v >> shift) & 31) as i32 - 16);
        (shade_mix(a, d, y), shade_mix(b, c, y))
    })
}
#[inline]
fn shade_dot(base: usize, edges: [Point; 3], x: Point) -> usize {
    let mut result = base & 0x8000;
    for ((a, b), shift) in edges.into_iter().zip([0, 5, 10]) {
        let diff = shade_mix(a, b, x);
        result |= ((((base >> shift) & 31usize) as i32 + diff).clamp(0, 31) as usize) << shift;
    }
    result
}
#[cfg(test)]
fn gouraud(base: usize, shade: [usize; 4], x: Point, y: Point) -> usize {
    shade_dot(base, shade_edges(shade, y), x)
}

// A reduction samples the centre of each destination interval. A stretch
// keeps the two endpoints. Resolve exact half steps toward the lower source
// coordinate on a stretch, and the higher coordinate on a reduction.
#[inline]
fn sample_axis(i: usize, len: usize, source: usize, reverse: bool) -> usize {
    if len == source || source == 0 {
        return i;
    }
    if len < source {
        ((2 * i + 1) * source - usize::from(reverse)) / (2 * len)
    } else {
        (2 * i * (source - 1) + len - 2 + usize::from(reverse)) / (2 * (len - 1))
    }
}

#[inline]
fn sample_column(
    i: usize,
    len: usize,
    source: usize,
    reverse: bool,
    hss: bool,
    odd: usize,
) -> usize {
    if hss && len < source {
        // EOS is an index in the original picture, even when X is flipped.
        2 * sample_axis(i, len, source / 2, reverse) + (odd ^ usize::from(reverse))
    } else {
        sample_axis(i, len, source, reverse)
    }
}
// The same sampling rule as sample_column, expressed as a linear
// numerator over a fixed denominator. The span length and source
// extent are bounded by VDP1 coordinates and the 6-bit width field.
#[inline]
fn columns(len: usize, width: usize, flip: bool, hss: bool, odd: usize) -> impl Fn(usize) -> usize {
    let half = hss && len < width;
    let source = width >> usize::from(half);
    let bias = usize::from(flip);
    let (step, initial, den) = if len <= source {
        (source * 2, source - bias, len * 2)
    } else if source > 0 {
        ((source - 1) * 2, len - 2 + bias, 2 * (len - 1))
    } else {
        (0, 0, 1)
    };
    let offset = if half { odd ^ bias } else { 0 };
    move |i| (((i * step + initial) / den) << usize::from(half)) + offset
}
fn distance(p: Point, q: Point) -> i32 {
    (q.0 - p.0).abs().max((q.1 - p.1).abs())
}
#[cfg(test)]
fn lerp(p: Point, q: Point, i: i32, n: i32) -> Point {
    if n == 0 {
        return p;
    }
    let at = |x: i32, y: i32| x + ((y - x) * i + (y - x).signum() * (n / 2)) / n;
    (at(p.0, q.0), at(p.1, q.1))
}
// Integer error accumulation gives the same nearest-dot ties as lerp
// without dividing both coordinates for every sample.
#[inline]
fn line(p: Point, q: Point, n: i32) -> impl Iterator<Item = (i32, Point)> {
    let delta = (q.0 - p.0, q.1 - p.1);
    let mut at = p;
    let mut error = (n / 2, n / 2);
    (0..=n).map(move |i| {
        let dot = at;
        error.0 += delta.0.abs();
        error.1 += delta.1.abs();
        if error.0 >= n {
            error.0 -= n;
            at.0 += delta.0.signum();
        }
        if error.1 >= n {
            error.1 -= n;
            at.1 += delta.1.signum();
        }
        (i, dot)
    })
}
// Xsp, Ysp, dX, dY and the center have ten fractional bits. The
// coefficient address uses the same precision, but the scale uses sixteen.
struct Span {
    center: [i64; 2],
    start: [i64; 2],
    step: [i64; 2],
    scale: [i64; 2],
    overflow: usize,
    ctrl: usize,
    address: i64,
    delta: i64,
    first: u32,
}
impl Span {
    #[inline]
    fn fetch(&self, view: &View, x: usize) -> u32 {
        let index = ((self.address + self.delta * x as i64) >> 10) as usize;
        let short = self.ctrl & 2 != 0;
        let byte = index.wrapping_mul(if short { 2 } else { 4 });
        let addr = if view.reg(14) & 0x8000 != 0 {
            PAL + 0x800 + (byte & 0x7ff)
        } else {
            BG + (byte & 0x7ffff)
        };
        let hi = view.word(addr) as u32;
        if short {
            // Sign-extend the 15-bit Q10 value independently of the MSB.
            (hi & 0x8000) << 16 | ((((hi << 17) as i32 >> 11) as u32) & 0xffffff)
        } else {
            hi << 16 | view.word(addr + 2) as u32
        }
    }
    #[inline]
    fn coefficient(&self, view: &View, x: usize) -> u32 {
        if self.delta == 0 {
            self.first
        } else {
            self.fetch(view, x)
        }
    }
    fn transform(&self, coefficient: u32) -> Option<([i64; 2], [i64; 2])> {
        let mut scale = self.scale;
        let mut center = self.center;
        if self.ctrl & 1 != 0 {
            if coefficient >> 31 != 0 {
                return None;
            }
            let k = ((coefficient << 8) as i32 >> 8) as i64;
            match self.ctrl >> 2 & 3 {
                0 => scale = [k, k],
                1 => scale[0] = k,
                2 => scale[1] = k,
                _ => center[0] = k << 2,
            }
        }
        Some((center, scale))
    }
    // Return the first source dot that crosses a Q10 table boundary.
    // A single change allows two affine spans. More changes require the
    // per-dot path. Negative steps cross strictly below the lower edge.
    fn split(&self, width: usize) -> Option<usize> {
        if self.delta == 0 {
            return Some(width);
        }
        let last = self.address + self.delta * (width as i64 - 1);
        match ((last >> 10) - (self.address >> 10)).abs() {
            0 => Some(width),
            1 => {
                let fraction = (self.address & 1023) as usize;
                Some(if self.delta > 0 {
                    (1024 - fraction).div_ceil(self.delta as usize)
                } else {
                    fraction / (-self.delta) as usize + 1
                })
            }
            _ => None,
        }
    }
    // A span with a constant coefficient has an exact Q26 origin and
    // increment. Send two limbs each, avoiding floats and 64-bit shader
    // arithmetic. Keep extreme clipped coordinates on the scalar path.
    fn encode(&self, row: &mut [u32], width: usize, coefficient: u32) -> bool {
        let Some((center, scale)) = self.transform(coefficient) else {
            row.fill(0);
            return true;
        };
        row[0] = 1;
        for axis in 0..2 {
            let start = (center[axis] << 16) + self.start[axis] * scale[axis];
            let step = self.step[axis] * scale[axis];
            let end = start + step * (width as i64 - 1);
            if self.overflow != 0
                && [start, end]
                    .iter()
                    .any(|v| !(-(1i64 << 47)..1i64 << 47).contains(v))
            {
                return false;
            }
            let i = 1 + 4 * axis;
            row[i..i + 4].copy_from_slice(&[
                (start >> 16) as u32,
                start as u32 & 65535,
                (step >> 16) as u32,
                step as u32 & 65535,
            ]);
        }
        true
    }
    fn at(&self, x: usize, l: &Layer, coefficient: u32) -> Option<(usize, usize)> {
        let (center, scale) = self.transform(coefficient)?;
        let axis = |i: usize| {
            ((center[i] + ((scale[i] * (self.start[i] + self.step[i] * x as i64)) >> 16)) >> 10)
                as usize
        };
        let (u, v) = (axis(0), axis(1));
        let (width, height) = if self.overflow == 3 {
            (512, 512)
        } else if l.bitmap {
            (
                if l.wide { 1024 } else { 512 },
                if l.high { 512 } else { 256 },
            )
        } else {
            (2048 << (l.plane & 1), 2048 << (l.plane >> 1))
        };
        if self.overflow != 0 && (u >= width || v >= height) {
            return None;
        }
        Some((u & (width - 1), v & (height - 1)))
    }
}
#[derive(Clone, Copy)]
struct Dot {
    color: u32,
    bit: usize,
    ratio: usize,
    mix: bool,
}
fn combine(top: u32, second: u32, weight: usize, add: bool) -> u32 {
    let mut out = 0xff000000;
    for n in [0, 8, 16] {
        let a = (top >> n) & 255;
        let b = (second >> n) & 255;
        let v = if add {
            (a + b).min(255)
        } else {
            (a * (32 - weight as u32) + b * weight as u32) >> 5
        };
        out |= v << n;
    }
    out
}
#[derive(Clone, Copy)]
struct Windows {
    bounds: [(usize, usize); 2],
}
impl Windows {
    // With sprite windows disabled, window membership can change only at
    // four horizontal edges. Test each interval once, even for line windows.
    fn visible(&self, ctrl: usize, width: usize, mut draw: impl FnMut(std::ops::Range<usize>)) {
        if ctrl & 0x0a == 0 {
            if !self.hit(ctrl, 0, false) {
                draw(0..width)
            }
            return;
        }
        let [(a, b), (c, d)] = self.bounds;
        let mut edges = [a, b + 1, c, d + 1, width];
        edges.sort_unstable();
        let mut start = 0;
        for end in edges {
            if start == width {
                break;
            }
            if start < end && !self.hit(ctrl, start, false) {
                draw(start..end)
            }
            start = end;
        }
    }

    fn hit(&self, ctrl: usize, x: usize, sw: bool) -> bool {
        if ctrl & 0x2a == 0 {
            return ctrl & 128 != 0;
        }
        let intersection = ctrl & 128 != 0;
        for (i, inside) in self
            .bounds
            .iter()
            .map(|&(a, b)| x >= a && x <= b)
            .chain([sw])
            .enumerate()
        {
            let mode = ctrl >> (2 * i);
            if mode & 2 == 0 {
                continue;
            }
            if (inside ^ (mode & 1 != 0)) != intersection {
                return !intersection;
            }
        }
        intersection
    }
}
impl View<'_> {
    fn windows(&self, y: usize, wide: bool) -> Windows {
        let bounds = std::array::from_fn(|i| {
            let w = 0xc0 + 8 * i;
            if y < self.reg(w + 2) & 511 || y > self.reg(w + 6) & 511 {
                return (1, 0);
            }
            let table = 0xd8 + 4 * i;
            let ctrl = self.reg(table);
            let (l, r) = if ctrl & 32768 != 0 {
                let p = (((ctrl & 7) << 17) | (self.reg(table + 2) << 1)) & !3;
                (self.vram(p + y * 4), self.vram(p + y * 4 + 2))
            } else {
                (self.reg(w), self.reg(w + 4))
            };
            if r == 65535 {
                return (1, 0);
            }
            let shift = usize::from(!wide);
            ((l & 1023) >> shift, (r & 1023) >> shift)
        });
        Windows { bounds }
    }
    fn scroll_line(&self, layer: &mut Layer, y: usize) {
        let i = layer.index;
        if i >= 2 {
            return;
        }
        let mode = self.reg(0x9a) >> (8 * i);
        let flags = mode & 14;
        if flags == 0 {
            return;
        }
        let interval = 1 << ((mode >> 4) & 3);
        let base = 0xa0 + 4 * i;
        let mut ptr = (((self.reg(base) & 7) << 17) | (self.reg(base + 2) << 1)) & !3;
        ptr += y / interval * flags.count_ones() as usize * 4;
        if flags & 2 != 0 {
            let dx = layer.fraction[0] + (self.vram(ptr + 2) >> 8);
            layer.scroll[0] += (self.vram(ptr) & 2047) + (dx >> 8);
            layer.fraction[0] = dx & 255;
            ptr += 4;
        }
        if flags & 4 != 0 {
            layer.scroll[1] += self.vram(ptr) & 2047;
            layer.fraction[1] += (y % interval) * layer.scale[1] + (self.vram(ptr + 2) >> 8);
            layer.scale[1] = 0;
            ptr += 4;
        }
        if flags & 8 != 0 {
            layer.scale[0] = (self.vram(ptr) & 7) * 256 + (self.vram(ptr + 2) >> 8);
        }
    }
    #[inline]
    fn sprite_format(kind: usize) -> [usize; 5] {
        [
            [14, 13, 14, 13, 13, 12, 12, 12, 7, 7, 6, 0, 7, 7, 6, 0][kind],
            [3, 7, 1, 3, 3, 7, 7, 7, 1, 1, 3, 0, 1, 1, 3, 0][kind],
            [11, 11, 11, 11, 10, 11, 10, 9, 0, 6, 0, 6, 0, 6, 0, 6][kind],
            [7, 3, 7, 3, 7, 1, 3, 7, 0, 1, 0, 3, 0, 1, 0, 3][kind],
            [
                2047, 2047, 2047, 2047, 1023, 2047, 1023, 511, 127, 63, 63, 63, 255, 255, 255, 255,
            ][kind],
        ]
    }
    fn sprite_dot(&self, sp: u16) -> Option<(usize, Dot)> {
        if sp == 0 {
            return None;
        }
        let ctl = self.reg(0xe0);
        let kind = ctl & 15;
        let direct = kind < 8 && sp & 32768 != 0 && ctl & 32 != 0;
        let value = if direct { 0 } else { sp as usize };
        let [pri_shift, pri_mask, ratio_shift, ratio_mask, mask] = Self::sprite_format(kind);
        let id = (value >> pri_shift) & pri_mask;
        let pri = self.reg(0xf0 + id / 2 * 2) >> (id % 2 * 8) & 7;
        if pri == 0 {
            return None;
        }
        let code = (value >> ratio_shift) & ratio_mask;
        let index = (value & mask) + ((self.reg(0xe6) >> 4 & 7) * 256);
        let color = if direct { rgb(sp) } else { self.palette(index) };
        let threshold = ctl >> 8 & 7;
        let mix = self.reg(0xec) & 64 != 0
            && match ctl >> 12 & 3 {
                0 => pri <= threshold,
                1 => pri == threshold,
                2 => pri >= threshold,
                _ => direct || self.palette_msb(index),
            };
        Some((
            pri,
            Dot {
                color,
                bit: 64,
                ratio: self.reg(0x100 + code / 2 * 2) >> (code % 2 * 8) & 31,
                mix,
            },
        ))
    }
    fn palette_msb(&self, index: usize) -> bool {
        let i = match self.reg(14) >> 12 & 3 {
            2 => (index & 1023) * 4,
            1 => (index & 2047) * 2,
            _ => (index & 1023) * 2,
        };
        self.word(PAL + i) & 0x8000 != 0
    }
    fn finish(&self, top: Dot, second: Dot, enable: bool, colors: usize) -> u32 {
        let ctrl = self.reg(0xec);
        let p = if top.mix && enable {
            let weight = if ctrl & 0x200 != 0 {
                second.ratio + 1
            } else {
                top.ratio + 1
            };
            combine(top.color, second.color, weight, ctrl & 0x100 != 0)
        } else {
            top.color
        };
        self.adjust(top.bit, p, colors)
    }
}

#[derive(Clone, Copy)]
struct Layer {
    map_register: usize,
    enabled: bool,
    index: usize,
    priority: usize,
    format: usize,
    bitmap: bool,
    wide: bool,
    high: bool,
    cell: usize,
    pnc: usize,
    plane: usize,
    base: usize,
    bmp_pal: usize,
    offset: usize,
    scroll: [usize; 2],
    fraction: [usize; 2],
    scale: [usize; 2],
    vc: Option<(usize, usize)>,
    solid: bool,
}
impl View<'_> {
    #[inline]
    fn word(&self, p: usize) -> usize {
        (self.0[p] as usize) << 8 | self.0[p + 1] as usize
    }
    #[inline]
    fn reg(&self, i: usize) -> usize {
        self.word(V + i)
    }
    #[inline]
    fn vram(&self, i: usize) -> usize {
        self.word(BG + (i & 0x7fffe))
    }
    fn palette(&self, i: usize) -> u32 {
        if self.reg(14) >> 12 & 3 == 2 {
            let p = PAL + (i & 1023) * 4;
            0xff000000 | ((self.word(p) as u32 & 255) << 16) | self.word(p + 2) as u32
        } else {
            let mask = if self.reg(14) >> 12 & 3 == 1 {
                2047
            } else {
                1023
            };
            rgb(self.word(PAL + (i & mask) * 2) as u16)
        }
    }
    fn rotation_bank(&self, line: usize, bank: usize) -> Span {
        let addr = (((self.reg(0xbc) & 7) << 17) | (self.reg(0xbe) << 1)) & !0xff | (bank * 128);
        let long = |off| ((self.vram(addr + off) << 16) | self.vram(addr + off + 2)) as u32;
        let signed = |n: u32, bits: u32| ((n << (32 - bits)) as i32 >> (32 - bits)) as i64;
        let fixed = |off, bits| signed(long(off), bits) >> 6;
        let point = |off| signed(self.vram(addr + off) as u32, 14);
        let y = line as i64;
        let p = [point(52), point(54), point(56)];
        let c = [point(60), point(62), point(64)];
        let s = [
            fixed(0, 29) + fixed(12, 19) * y,
            fixed(4, 29) + fixed(16, 19) * y,
            fixed(8, 29),
        ];
        let ctrl = self.reg(0xb4) >> (8 * bank);
        let mut span = Span {
            center: [0; 2],
            start: [0; 2],
            step: [0; 2],
            scale: [signed(long(76), 24), signed(long(80), 24)],
            overflow: self.reg(0x3a) >> (10 + 4 * bank) & 3,
            ctrl,
            address: ((((self.reg(0xb6) >> (8 * bank)) & 7) as i64) << 26)
                + i64::from(long(84) >> 6)
                + fixed(88, 26) * y,
            delta: 0,
            first: 0,
        };
        if ctrl & 1 != 0 {
            // In coefficient-switch mode B supplies the line's alternate
            // parameters. A's table decides which dots use them.
            if bank == 0 || self.reg(0xb0) & 3 != 2 {
                span.delta = fixed(92, 26);
            }
            span.first = span.fetch(self, 0);
        }
        for axis in 0..2 {
            let m = 28 + axis * 12;
            let row = [fixed(m, 20), fixed(m + 4, 20), fixed(m + 8, 20)];
            span.center[axis] = (c[axis] << 10) + fixed(68 + axis * 4, 30);
            for j in 0..3 {
                span.center[axis] += row[j] * (p[j] - c[j]);
                span.start[axis] += row[j] * (s[j] - (p[j] << 10));
            }
            span.start[axis] >>= 10;
            span.step[axis] = (row[0] * fixed(20, 19) + row[1] * fixed(24, 19)) >> 10;
        }
        span
    }
    fn layer(&self, index: usize) -> Layer {
        self.layer_bank(index, 0)
    }
    fn layer_bank(&self, index: usize, bank: usize) -> Layer {
        let desc = if index < 2 {
            self.reg(0x28) >> (index * 8)
        } else {
            self.reg(0x2a) >> (4 * (index - 2))
        };
        let rot = index == 4;

        let plane = self.reg(0x3a) >> (2 * index + if rot { 4 * bank } else { 0 }) & 3;
        let s = if index < 2 {
            0x70 + index * 16
        } else {
            0x90 + (index - 2) * 4
        };
        Layer {
            index,
            map_register: if rot {
                0x50 + bank * 16
            } else {
                0x40 + index * 4
            },
            enabled: self.reg(32) & (1 << index) != 0,
            priority: self.reg(0xf8 + (index / 2) * 2) >> ((index % 2) * 8) & 7,
            format: if rot {
                desc >> 4 & 7
            } else if index < 2 {
                desc >> 4 & if index == 0 { 7 } else { 3 }
            } else {
                desc >> 1 & 1
            },
            bitmap: (index < 2 || rot) && desc & 2 != 0,
            wide: if rot { desc & 4 != 0 } else { desc & 8 != 0 },
            high: !rot && desc & 4 != 0,
            cell: 8 << (desc & 1),
            pnc: self.reg(0x30 + index * 2),
            plane,
            base: if rot {
                self.reg(0x3e) >> (4 * bank) & 7
            } else {
                self.reg(0x3c) >> (index * 4) & 7
            },
            bmp_pal: if rot {
                (self.reg(0x2e) & 7) * 256
            } else {
                (self.reg(0x2c) >> (index * 8) & 7) * 256
            },
            offset: if rot {
                (self.reg(0xe6) & 7) * 256
            } else {
                (self.reg(0xe4) >> (index * 4) & 7) * 256
            },
            vc: if index < 2
                && self.reg(0x9a) & (1 << (8 * index)) != 0
                && self.reg(0x22) & (1 << index) == 0
            {
                let both = self.reg(0x9a) & 0x101 == 0x101;
                let base = (self.reg(0x9c) & 7) * 0x20000 + (self.reg(0x9e) & !1) * 2;
                Some(if both {
                    (base + index * 4, 8)
                } else {
                    (base, 4)
                })
            } else {
                None
            },
            scale: std::array::from_fn(|k| {
                if index >= 2 {
                    return 256;
                }
                let i = s + 8 + k * 4;
                let v = (self.reg(i) & 7) * 256 + (self.reg(i + 2) >> 8);
                if v == 0 {
                    256
                } else {
                    v
                }
            }),
            fraction: if index < 2 {
                [self.reg(s + 2) >> 8, self.reg(s + 6) >> 8]
            } else {
                [0; 2]
            },
            scroll: if rot {
                [0; 2]
            } else {
                [self.reg(s), self.reg(s + if index < 2 { 4 } else { 2 })]
            },
            solid: self.reg(32) & (256 << index) != 0,
        }
    }
    fn pixel(&self, l: &Layer, x: usize, y: usize) -> Option<u32> {
        // Add cell and line offsets before truncating. A fractional carry
        // can move the right part of a bitmap scanline to the next row.
        let mut fy = y * l.scale[1] + l.fraction[1];
        if let Some((base, stride)) = l.vc {
            let cell = (x + (l.scroll[0] & 7)) >> 3;
            let addr = base + cell * stride;
            fy += ((self.vram(addr) & 2047) << 8) + (self.vram(addr + 2) >> 8);
        }
        let x = (x * l.scale[0] + l.fraction[0]) / 256 + l.scroll[0];
        let y = (fy >> 8) + l.scroll[1];
        let (base, pal, pix) = self.pattern(l, x, y);
        self.texel(l, base, pal, pix)
    }
    #[inline(always)]
    fn pattern(&self, l: &Layer, mut x: usize, mut y: usize) -> (usize, usize, usize) {
        if l.bitmap {
            let w = if l.wide { 1024 } else { 512 };
            let h = if l.high { 512 } else { 256 };
            (l.base * 0x20000, l.bmp_pal, (y % h) * w + x % w)
        } else {
            // Plane and cell sizes are powers of two. Keep the hot path
            // integer-only with no variable division per sampled tile.
            let pw = l.plane & 1;
            let ph = l.plane >> 1;
            let cells = if l.index == 4 { 4 } else { 2 };
            let plane = ((x >> (9 + pw)) & (cells - 1)) + cells * ((y >> (9 + ph)) & (cells - 1));
            let page = ((x >> 9) & pw) + (((y >> 9) & ph) << pw);
            let map = self.reg(l.map_register + plane / 2 * 2) >> (8 * (plane & 1)) & 63;
            let shift = if l.cell == 8 { 3 } else { 4 };
            let num = 9 - shift;
            let len = if l.pnc & 0x8000 != 0 { 1 } else { 2 };
            let start = ((l.base * 64 + map) & !((1 << (pw + ph)) - 1)) + page;
            let cell = (((y & 511) >> shift) << num) + ((x & 511) >> shift);
            let off = ((start << (2 * num)) + cell) << len;
            let a = self.vram(off);
            let (ch, pal, flip) = if len == 2 {
                (self.vram(off + 2) & 0x7fff, (a & 127) * 16, a >> 14)
            } else {
                let ext = l.pnc & 0x4000 != 0;
                let bits = if ext { 12 } else { 10 };
                let low = a & ((1 << bits) - 1);
                // Supplement bits keep their absolute bit positions. The
                // extended character number replaces bits 10 and 11.
                let chr = if l.cell == 8 {
                    low | ((l.pnc & if ext { 28 } else { 31 }) << 10)
                } else {
                    (low << 2) | (l.pnc & 3) | ((l.pnc & if ext { 16 } else { 28 }) << 10)
                };
                (
                    chr,
                    if l.format == 0 {
                        (a >> 12) * 16 + ((l.pnc & 0xe0) << 3)
                    } else {
                        (a >> 12) * 256
                    },
                    if ext { 0 } else { a >> 10 & 3 },
                )
            };
            if flip & 1 != 0 {
                x ^= l.cell - 1
            }
            if flip & 2 != 0 {
                y ^= l.cell - 1
            }
            let part = ((y & (l.cell - 1)) >> 3) * 2 + ((x & (l.cell - 1)) >> 3);
            (ch * 32, pal, part * 64 + (y & 7) * 8 + (x & 7))
        }
    }
    #[inline(always)]
    fn texel(&self, l: &Layer, base: usize, pal: usize, pix: usize) -> Option<u32> {
        let (color, key) = match l.format {
            0 => {
                let v = self.0[BG + ((base + pix / 2) & 0x7ffff)] as usize
                    >> if pix & 1 != 0 { 0 } else { 4 }
                    & 15;
                if v == 0 && !l.solid {
                    return None;
                }
                (self.palette(l.offset + pal + v), v)
            }
            1 => {
                let v = self.0[BG + ((base + pix) & 0x7ffff)] as usize;
                if v == 0 && !l.solid {
                    return None;
                }
                (self.palette(l.offset + (pal & 0x700) + v), v)
            }
            2 => {
                let v = self.vram(base + pix * 2) & 2047;
                (self.palette(l.offset + v), v)
            }
            3 => {
                let v = self.vram(base + pix * 2);
                (rgb(v as u16), v & 0x8000)
            }
            _ => {
                let a = self.vram(base + pix * 4);
                let b = self.vram(base + pix * 4 + 2);
                (0xff000000 | ((a as u32 & 255) << 16) | b as u32, a & 0x8000)
            }
        };
        (key != 0 || l.solid).then_some(color)
    }
    fn raster_colors(&self) -> bool {
        self.0[V + 0x3fa] != 0
    }
    fn color_base(&self, line: usize) -> usize {
        if self.raster_colors() {
            V + 0x400 + 16 * line
        } else {
            V + 0x110
        }
    }
    fn adjust(&self, bit: usize, p: u32, colors: usize) -> u32 {
        if self.word(colors) & bit == 0 {
            return p;
        }
        let base = colors
            + if self.word(colors + 2) & bit == 0 {
                4
            } else {
                10
            };
        let mut out = 0xff000000;
        for i in 0..3 {
            let d = ((self.word(base + i * 2) as i16) << 7) >> 7;
            out |= ((((p >> (8 * i)) & 255) as i16 + d).clamp(0, 255) as u32) << (i * 8)
        }
        out
    }
    #[inline(never)]
    fn sprites(&self, out: &mut [u16], w: usize, h: usize) {
        let out = &mut out[..w * h];
        #[cfg(all(target_arch = "aarch64", unix))]
        if w >= 320 && h >= 32 && self.word(0) & 0x8000 == 0 {
            use rayon::prelude::*;
            let done = POOL.with(|pool| {
                let Some(pool) = pool else { return false };
                let lines = h.div_ceil(pool.current_num_threads());
                pool.install(|| {
                    out.par_chunks_mut(lines * w)
                        .enumerate()
                        .for_each(|(i, rows)| self.sprite_rows(rows, w, h, (i * lines) as i32))
                });
                true
            });
            if done {
                return;
            }
        }
        self.sprite_rows(out, w, h, 0)
    }

    // Each band walks the full list in command order. Charge the same
    // work limit even for skipped spans so all workers stop at the same
    // dot. Clip writes in screen coordinates, including diagonal bridges.
    fn sprite_rows(&self, out: &mut [u16], w: usize, h: usize, start: i32) {
        let stop_y = start + (out.len() / w) as i32;
        out.fill(0);
        let (mut cx, mut cy) = (0i32, 0i32);
        let mut a = 0;
        let mut ret = 0;
        let mut limit = 4_000_000i64;
        let mut sys = (w as i32 - 1, h as i32 - 1);
        let mut user = (0, 0, sys.0, sys.1);
        let eight = self.word(V + 512) & 1 != 0;
        for _ in 0..4096 {
            if a > 0x7ffe0 {
                break;
            }
            let cmd = self.word(a);
            if cmd & 0x8000 != 0 {
                break;
            }
            let pos = |offset| ((self.word(a + offset) as i16) << 3 >> 3) as i32;
            let kind = cmd & 15;
            if cmd & 0x4000 == 0 {
                match kind {
                    10 => {
                        cx = pos(12);
                        cy = pos(14)
                    }
                    9 => sys = (pos(20).min(w as i32 - 1), pos(22).min(h as i32 - 1)),
                    8 => user = (pos(12), pos(14), pos(20), pos(22)),
                    0..=2 | 4..=6 => {
                        let size = self.word(a + 10);
                        let tw = (size >> 8 & 63) * 8;
                        let th = size & 255;
                        let mode = self.word(a + 4);
                        let color = self.word(a + 6);
                        let src = self.word(a + 8) * 8;
                        let points = std::array::from_fn::<_, 4, _>(|k| {
                            (cx + pos(12 + k * 4), cy + pos(14 + k * 4))
                        });
                        let (mut x, mut y) = points[0];
                        let table = self.word(a + 28) * 8;
                        let shade = std::array::from_fn::<_, 4, _>(|q| {
                            self.word((table + q * 2) & 0x7fffe)
                        });
                        let hss = matches!(kind, 1 | 2) && mode & 0x1000 != 0;
                        let odd = self.reg(0x202) >> 4 & 1;
                        let end = mode & 128 == 0 && kind < 4;
                        let mut scanned = [0u16; 256];
                        let mut ends = [0u8; 256];
                        let shaded = !eight && mode & 0x8004 == 4;
                        let span = |y| {
                            if shaded {
                                shade_edges(shade, y)
                            } else {
                                [(0, 0); 3]
                            }
                        };
                        let dir = |t: usize| {
                            if cmd & 16 != 0 && tw != 0 {
                                tw - 1 - t
                            } else {
                                t
                            }
                        };
                        let marker = |ty: usize, col: usize| {
                            let q = ty * tw + dir(col);
                            match mode >> 3 & 7 {
                                0 | 1 => {
                                    self.0[(src + q / 2) & 0x7ffff]
                                        >> (if q & 1 == 0 { 4 } else { 0 })
                                        & 15
                                        == 15
                                }
                                2..=4 => self.0[(src + q) & 0x7ffff] == 255,
                                _ => self.word((src + q * 2) & 0x7fffe) == 0x7fff,
                            }
                        };
                        let mut plot = |out: &mut [u16],
                                        i: i32,
                                        j: i32,
                                        mut tx: usize,
                                        mut ty: usize,
                                        horizontal: Point,
                                        edges: [Point; 3]| {
                            if i < 0 || j < start || i > sys.0 || j > sys.1 || j >= stop_y {
                                return;
                            }
                            if mode & 0x400 != 0
                                && ((i >= user.0 && i <= user.2 && j >= user.1 && j <= user.3)
                                    == (mode & 0x200 != 0))
                            {
                                return;
                            }
                            if mode & 0x100 != 0 && (i ^ j) & 1 != 0 {
                                return;
                            }

                            if cmd & 32 != 0 && th > 0 {
                                ty = th - 1 - ty
                            }
                            if end {
                                // HSS drops the end-of-line counter on reduced spans.
                                // A marker is still transparent unless ECD disables it.
                                if hss && (horizontal.1 + 1) < tw as i32 {
                                    if marker(ty, tx) {
                                        return;
                                    }
                                } else {
                                    // Count source texels, including skipped texels on reduction.
                                    // A repeated sample on enlargement counts only once.
                                    if tx < scanned[ty] as usize && tx + 1 < scanned[ty] as usize {
                                        scanned[ty] = 0;
                                        ends[ty] = 0
                                    }
                                    while scanned[ty] as usize <= tx && ends[ty] < 2 {
                                        ends[ty] += u8::from(marker(ty, scanned[ty] as usize));
                                        scanned[ty] += 1;
                                    }
                                    if ends[ty] >= 2 || marker(ty, tx) {
                                        return;
                                    }
                                }
                            }
                            tx = dir(tx);
                            let q = ty * tw + tx;
                            let (mut v, key) = if kind >= 4 {
                                (color, 1)
                            } else {
                                match mode >> 3 & 7 {
                                    t @ 0..=1 => {
                                        let v = self.0[(src + q / 2) & 0x7ffff] as usize
                                            >> if q & 1 == 0 { 4 } else { 0 }
                                            & 15;
                                        (
                                            if t == 0 {
                                                (color & !15) | v
                                            } else {
                                                self.word((color * 8 + v * 2) & 0x7fffe)
                                            },
                                            v,
                                        )
                                    }
                                    t @ 2..=4 => {
                                        let mask = (1 << (4 + t)) - 1;
                                        let v = self.0[(src + q) & 0x7ffff] as usize & mask;
                                        ((color & !mask) | v, v)
                                    }
                                    _ => {
                                        let v = self.word((src + 2 * q) & 0x7fffe);
                                        (v, v & 0x8000)
                                    }
                                }
                            };
                            if key == 0 && mode & 64 == 0 {
                                return;
                            }
                            let dst = &mut out[(j - start) as usize * w + i as usize];
                            if eight {
                                v &= 255
                            } else if mode & 0x8000 != 0 {
                                v = *dst as usize | 0x8000
                            } else if mode & 7 == 1 {
                                if *dst & 0x8000 == 0 {
                                    return;
                                }
                                v = 0x8000 | ((*dst as usize & 0x7bde) >> 1);
                            } else {
                                if mode & 4 != 0 {
                                    v = shade_dot(v, edges, horizontal)
                                }
                                let half = |n: usize| (n & 0x7bde) >> 1;
                                v = match mode & 3 {
                                    2 => 0x8000 | half(v),
                                    3 if *dst & 0x8000 != 0 => {
                                        0x8000 | (half(v) + half(*dst as usize))
                                    }
                                    _ => v,
                                }
                            }
                            *dst = v as u16
                        };
                        if matches!(kind, 5 | 6) {
                            for k in 0..if kind == 6 { 1 } else { 4 } {
                                let (p, q) = (points[k], points[(k + 1) & 3]);
                                let n = distance(p, q);
                                limit -= n as i64 + 1;
                                if limit < 0 {
                                    return;
                                }
                                for (i, (x, y)) in line(p, q, n) {
                                    let (u, v) = match k {
                                        0 => ((i, n), (0, n)),
                                        1 => ((n, n), (i, n)),
                                        2 => ((n - i, n), (n, n)),
                                        _ => ((0, n), (n - i, n)),
                                    };
                                    plot(out, x, y, 0, 0, u, span(v))
                                }
                            }
                        } else if kind == 4 || tw * th > 0 {
                            if kind == 2 || kind == 4 {
                                // VDP1 draws corresponding points on AD and BC as a sequence of
                                // textured lines. This also covers skewed and degenerate quads.
                                let [a, b, c, d] = points;
                                let format = mode >> 3 & 7;
                                // The replacement modes have no destination read. A bridge
                                // and its main dot can share one lookup and one correction.
                                let replace = mode & 0x500 == 0 && (eight || mode & 0x8003 == 0);
                                let flat = kind == 4;
                                let packed = format <= 1;
                                let indexed = (2..=4).contains(&format);
                                let n = distance(a, d).max(distance(b, c));
                                let mut last_cut = None;
                                for ((j, p), (_, q)) in line(a, d, n).zip(line(b, c, n)) {
                                    let m = distance(p, q);
                                    limit -= m as i64 + 1;
                                    if limit < 0 {
                                        return;
                                    }
                                    let ty = if kind == 4 {
                                        0
                                    } else {
                                        sample_axis(j as usize, n as usize + 1, th, cmd & 32 != 0)
                                    };
                                    if p.1.max(q.1) < start
                                        || p.1.min(q.1) >= stop_y
                                        || p.1.min(q.1) > sys.1
                                        || p.0.max(q.0) < 0
                                        || p.0.min(q.0) > sys.0
                                    {
                                        continue;
                                    }
                                    if flat && replace && !shaded && p.1 == q.1 {
                                        let x0 = p.0.min(q.0).max(0);
                                        let x1 = p.0.max(q.0).min(sys.0);
                                        if x0 <= x1 {
                                            let base = (p.1 - start) as usize * w;
                                            out[base + x0 as usize..=base + x1 as usize].fill(
                                                (if eight { color & 255 } else { color }) as u16,
                                            );
                                        }
                                        continue;
                                    }
                                    let edges = span((j, n));
                                    if replace {
                                        let source_y = if cmd & 32 == 0 || th == 0 {
                                            ty
                                        } else {
                                            th - 1 - ty
                                        };
                                        let row = source_y * tw;
                                        // A reduced span can skip end codes. Find the second
                                        // in source order once, even if several spans share
                                        // the row. HSS reductions only hide the markers.
                                        let stop = if !end || hss && m + 1 < tw as i32 {
                                            tw
                                        } else if let Some((_, cut)) =
                                            last_cut.filter(|&(y, _)| y == source_y)
                                        {
                                            cut
                                        } else {
                                            let cut = (0..tw)
                                                .filter(|&x| marker(source_y, x))
                                                .nth(1)
                                                .unwrap_or(tw);
                                            last_cut = Some((source_y, cut));
                                            cut
                                        };
                                        let mask = (1usize << (4 + format)) - 1;
                                        let flip = cmd & 16 != 0;
                                        let column = columns(m as usize + 1, tw, flip, hss, odd);
                                        let mut prev = p;
                                        for (i, (x, y)) in line(p, q, m) {
                                            let sample = if flat {
                                                Some(color)
                                            } else {
                                                let u = column(i as usize);
                                                if u >= stop {
                                                    break;
                                                }
                                                let texel = row + if flip { tw - 1 - u } else { u };
                                                if packed {
                                                    let byte = self.0[(src + texel / 2) & 0x7ffff]
                                                        as usize;
                                                    let key = byte >> (4 - (texel & 1) * 4) & 15;
                                                    if end && key == 15
                                                        || key == 0 && mode & 64 == 0
                                                    {
                                                        None
                                                    } else if format == 0 {
                                                        Some((color & !15) | key)
                                                    } else {
                                                        Some(
                                                            self.word(
                                                                (color * 8 + key * 2) & 0x7fffe,
                                                            ),
                                                        )
                                                    }
                                                } else if indexed {
                                                    let b =
                                                        self.0[(src + texel) & 0x7ffff] as usize;
                                                    let key = b & mask;
                                                    if end && b == 255 || key == 0 && mode & 64 == 0
                                                    {
                                                        None
                                                    } else {
                                                        Some(key | (color & !mask))
                                                    }
                                                } else {
                                                    let b = self.word((src + 2 * texel) & 0x7fffe);
                                                    if end && b == 0x7fff
                                                        || b & 0x8000 == 0 && mode & 64 == 0
                                                    {
                                                        None
                                                    } else {
                                                        Some(b)
                                                    }
                                                }
                                            };
                                            if let Some(value) = sample {
                                                let dot = if eight {
                                                    value & 255
                                                } else if shaded {
                                                    shade_dot(value, edges, (i, m))
                                                } else {
                                                    value
                                                }
                                                    as u16;
                                                let mut write = |x: i32, y: i32| {
                                                    if (0..=sys.0).contains(&x)
                                                        && (start..=sys.1).contains(&y)
                                                        && y < stop_y
                                                    {
                                                        out[(y - start) as usize * w
                                                            + x as usize] = dot;
                                                    }
                                                };
                                                if x != prev.0 && y != prev.1 {
                                                    if (q.0 > p.0) == (q.1 > p.1) {
                                                        write(prev.0, y)
                                                    } else {
                                                        write(x, prev.1)
                                                    }
                                                }
                                                write(x, y);
                                            }
                                            prev = (x, y);
                                        }
                                        continue;
                                    }
                                    let mut prev = p;
                                    for (i, (x, y)) in line(p, q, m) {
                                        let tx = if kind == 4 {
                                            0
                                        } else {
                                            sample_column(
                                                i as usize,
                                                m as usize + 1,
                                                tw,
                                                cmd & 16 != 0,
                                                hss,
                                                odd,
                                            )
                                        };
                                        // Bridge diagonal steps in a filled primitive so
                                        // neighboring spans cannot leave single-pixel holes.
                                        if prev.0 != x && prev.1 != y {
                                            let (u, v) = if (q.0 > p.0) == (q.1 > p.1) {
                                                (prev.0, y)
                                            } else {
                                                (x, prev.1)
                                            };
                                            plot(out, u, v, tx, ty, (i, m), edges);
                                        }
                                        plot(out, x, y, tx, ty, (i, m), edges);
                                        prev = (x, y);
                                    }
                                }
                            } else {
                                let (mut dw, mut dh) = (tw as i32, th as i32);
                                if kind == 1 && cmd & 0xf00 != 0 {
                                    dw = pos(16) + 1;
                                    dh = pos(18) + 1;
                                    x -= match cmd >> 8 & 3 {
                                        2 => (dw - 1) / 2,
                                        3 => dw - 1,
                                        _ => 0,
                                    };
                                    y -= match cmd >> 10 & 3 {
                                        2 => (dh - 1) / 2,
                                        3 => dh - 1,
                                        _ => 0,
                                    };
                                } else if kind == 1 {
                                    let (right, bottom) = points[2];
                                    dw = (right - x).abs() + 1;
                                    dh = (bottom - y).abs() + 1;
                                    x = x.min(right);
                                    y = y.min(bottom)
                                }
                                // Unscaled, forward sprites have contiguous rows. Decode
                                // packed indices or RGB words directly, preserving the
                                // source end-code count even left of the screen.
                                let format = mode >> 3 & 7;
                                let left = x.max(0);
                                let right = (x + dw).min(w as i32);
                                let top = y.max(0);
                                let bottom = (y + dh).min(h as i32);
                                let area = i64::from((right - left).max(0))
                                    * i64::from((bottom - top).max(0));
                                if kind == 0
                                    && cmd & 48 == 0
                                    && mode & 0x8507 == 0
                                    && (format == 0 && !end || format == 5)
                                    && area <= limit
                                {
                                    limit -= area;
                                    let stop = right.min(sys.0 + 1);
                                    let opaque = mode & 64 != 0;
                                    let mask = if eight { 255 } else { 65535 };
                                    if left < stop {
                                        for j in top.max(start)..bottom.min(sys.1 + 1).min(stop_y) {
                                            let row = (j - y) as usize * tw;
                                            let at = (j - start) as usize * w + left as usize;
                                            let dest = &mut out[at..at + (stop - left) as usize];
                                            let start = (left - x) as usize;
                                            if format == 0 {
                                                let base = (color & !15 & mask) as u16;
                                                for (i, dst) in dest.iter_mut().enumerate() {
                                                    let q = row + start + i;
                                                    let b = self.0[(src + (q >> 1)) & 0x7ffff];
                                                    let index = (b >> ((1 - (q & 1)) * 4)) & 15;
                                                    if index != 0 || opaque {
                                                        *dst = base | u16::from(index);
                                                    }
                                                }
                                            } else {
                                                let mut marks = 0;
                                                for col in 0..start + dest.len() {
                                                    let value = self
                                                        .word((src + 2 * (row + col)) & 0x7fffe);
                                                    if end && value == 0x7fff {
                                                        marks += 1;
                                                        if marks == 2 {
                                                            break;
                                                        }
                                                    } else if col >= start
                                                        && (value & 0x8000 != 0 || opaque)
                                                    {
                                                        dest[col - start] = (value & mask) as u16;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    for j in top..bottom {
                                        let ty = sample_axis(
                                            (j - y) as usize,
                                            dh as usize,
                                            th,
                                            cmd & 32 != 0,
                                        );
                                        let edges = span((j - y, dh - 1));
                                        for i in left..right {
                                            limit -= 1;
                                            if limit < 0 {
                                                return;
                                            }
                                            plot(
                                                out,
                                                i,
                                                j,
                                                sample_column(
                                                    (i - x) as usize,
                                                    dw as usize,
                                                    tw,
                                                    cmd & 16 != 0,
                                                    hss,
                                                    odd,
                                                ),
                                                ty,
                                                (i - x, dw - 1),
                                                edges,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => (),
                }
            }
            match cmd >> 12 & 3 {
                0 => a += 32,
                1 => a = self.word(a + 2) * 8,
                2 => {
                    ret = a + 32;
                    a = self.word(a + 2) * 8
                }
                _ => {
                    if ret == 0 {
                        break;
                    }
                    a = ret;
                    ret = 0
                }
            }
        }
    }
    // Decode only the tile rows touched by this visible interval. Scaling
    // advances in fixed point, so a run never crosses a tile boundary.
    fn tile_run(&self, l: &Layer, y: usize, x: usize, dst: &mut [u32], tag: u32) {
        let step = l.scale[0];
        let v = ((y * l.scale[1] + l.fraction[1]) >> 8) + l.scroll[1];
        let mut pos = (l.scroll[0] << 8) + l.fraction[0] + x * step;
        let mut cursor = 0;
        while cursor < dst.len() {
            if dst[cursor] >= tag {
                pos += step;
                cursor += 1;
                continue;
            }
            let (base, pal, pix) = self.pattern(l, (pos >> 8) & !7, v);
            // Eight adjacent source texels share one aligned character row.
            // Empty rows are common in transparent overlays.
            let empty = if l.solid {
                false
            } else {
                match l.format {
                    0 => {
                        let at = BG + ((base + ((pix & !7) >> 1)) & 0x7ffff);
                        self.0[at..at + 4] == [0; 4]
                    }
                    1 => {
                        let at = BG + ((base + (pix & !7)) & 0x7ffff);
                        self.0[at..at + 8] == [0; 8]
                    }
                    _ => false,
                }
            };
            let stop = (pos | 2047) + 1;
            if empty {
                let count = (stop - pos).div_ceil(step);
                cursor += count;
                pos += count * step;
                continue;
            }
            while pos < stop && cursor < dst.len() {
                if dst[cursor] < tag {
                    if let Some(color) = self.texel(l, base, pal, pix ^ ((pos >> 8) & 7)) {
                        dst[cursor] = (color & 0xffffff) | tag;
                    }
                }
                cursor += 1;
                pos += step;
            }
        }
    }
    // Keep the full-width fixed-point products here. Both compositors
    // consume exactly one rotation sample per source dot and field line.
    fn rotation_row(&self, line: usize, l: &Layer, row: &mut [u32]) {
        let mode = self.reg(0xb0) & 3;
        let other = self.layer_bank(4, 1);
        let span = self.rotation_bank(line, usize::from(mode == 1));
        let alt = (mode == 2).then(|| self.rotation_bank(line, 1));
        for (x, p) in row.iter_mut().enumerate() {
            let k = span.coefficient(self, x);
            let (s, src, c) = if let Some(b) = alt.as_ref().filter(|_| k >> 31 != 0) {
                (b, &other, b.first)
            } else {
                (&span, if mode == 1 { &other } else { l }, k)
            };
            *p = s
                .at(x, src, c)
                .and_then(|(u, v)| self.pixel(src, u, v))
                .unwrap_or(0);
        }
    }
    fn rotation_table(
        &self,
        dst: &mut [u32],
        base: usize,
        width: usize,
        lines: usize,
    ) -> Option<usize> {
        // Reserve a fixed entry per scanline and append only the required
        // second spans. Both transforms use the original column index.
        let mut end = base + lines * 9;
        for line in 0..lines {
            let span = self.rotation_bank(line, 0);
            let split = span.split(width)?;
            let start = base + line * 9;
            if !span.encode(&mut dst[start..start + 9], width, span.first) {
                return None;
            }
            if split < width {
                let next = span.fetch(self, split);
                if next != span.first {
                    if !span.encode(&mut dst[end..end + 9], width, next) {
                        return None;
                    }
                    // Bit 0 is visibility, bits 1..9 are the split column,
                    // and bits 10..31 address the second transform.
                    dst[start] |= ((end as u32) << 10) | ((split as u32) << 1);
                    end += 9;
                }
            }
        }
        Some(end)
    }
    // Packet ABI shared with saturn.wgsl. Only prepared video data crosses
    // this boundary. CPU state, including field history, stays on the CPU.
    fn packet(&self, p: &mut [u32], w: usize, h: usize, layers: &[Layer]) {
        let wide = w >= 640;
        let tall = h >= 448;
        // The shader needs the format and the eight priority/ratio
        // selectors, not a 65,536-entry expansion of all sprite values.
        p[..4096].fill(0);
        let mut len = 4096;
        if self.raster_colors() {
            p[230] = len as u32;
            p[231] = u32::from(tall);
            for y in 0..h >> usize::from(tall) {
                let base = self.color_base(y);
                for i in 0..8 {
                    let value = self.word(base + i * 2);
                    p[len + i] = if i < 2 {
                        value as u32
                    } else {
                        (((value as i16) << 7) >> 7) as u32
                    };
                }
                len += 8;
            }
        }
        let mosaic = self.reg(0x22);
        let line_color = self.reg(0xe8) & 15;
        p[227] = (self.reg(0x200) & 1) as u32;
        p[224] = line_color as u32;
        p[225] = (self.reg(0x10e) & 31) as u32;
        if line_color != 0 {
            p[226] = len as u32;
            let addr = (self.reg(0xa8) & 7) * 0x20000 + self.reg(0xaa) * 2;
            let stride = if self.reg(0xa8) & 0x8000 != 0 { 2 } else { 0 };
            for y in 0..h {
                let sy = y >> usize::from(tall);
                p[len + y] = self.palette(self.vram(addr + sy * stride) & 2047);
            }
            len += h;
        }
        let ctl = self.reg(0xec);
        let offset = |n| (((self.reg(n) as i16) << 7) >> 7) as u32;
        p[..16].copy_from_slice(&[
            w as u32,
            h as u32,
            layers.len() as u32,
            ctl as u32,
            (self.reg(0xd4) >> 8) as u32,
            (self.reg(0xd6) >> 8) as u32,
            self.reg(0x110) as u32,
            self.reg(0x112) as u32,
            offset(0x114),
            offset(0x116),
            offset(0x118),
            offset(0x11a),
            offset(0x11c),
            offset(0x11e),
            0,
            0,
        ]);
        for (i, l) in layers.iter().enumerate() {
            let n = 16 + 24 * i;
            let shift = l.index % 2 * 8;
            let win = self.reg(0xd0 + l.index / 2 * 2) >> shift;
            let ratio = self.reg(0x108 + l.index / 2 * 2) >> shift & 31;
            p[n..n + 24].copy_from_slice(
                &[
                    l.index,
                    win,
                    l.priority,
                    l.format,
                    if !l.bitmap {
                        0
                    } else if l.wide {
                        1024
                    } else {
                        512
                    },
                    if l.high { 512 } else { 256 },
                    if l.cell == 8 { 3 } else { 4 },
                    l.pnc,
                    l.plane & 1,
                    l.plane >> 1,
                    l.base,
                    l.bmp_pal,
                    l.offset,
                    l.scroll[0] * 256 + l.fraction[0],
                    l.scroll[1] * 256 + l.fraction[1],
                    l.scale[0],
                    l.scale[1],
                    l.solid as usize,
                    self.reg(l.map_register),
                    self.reg(l.map_register + 2),
                    ratio,
                    0,
                    l.vc.map_or(0, |(base, stride)| base | (stride << 24)),
                    if mosaic & (1 << l.index) != 0 {
                        mosaic >> 8
                    } else {
                        0
                    },
                ]
                .map(|x| x as u32),
            );
            // Expand the scroll table once per scanline. Reuse the same
            // fixed-point decoding as software, including fractional carries.
            if l.index < 2 && self.reg(0x9a) >> (8 * l.index) & 14 != 0 {
                p[n + 21] = len as u32;
                for y in 0..h {
                    let mut row = *l;
                    self.scroll_line(&mut row, y);
                    p[len..len + 4].copy_from_slice(&[
                        (row.scroll[0] * 256 + row.fraction[0]) as u32,
                        (row.scroll[1] * 256 + row.fraction[1]) as u32,
                        row.scale[0] as u32,
                        row.scale[1] as u32,
                    ]);
                    len += 4;
                }
            }
            if l.index == 4 {
                let stride = w >> usize::from(wide);
                let rot = len;
                p[14] = rot as u32;
                let lines = h >> usize::from(tall);
                let mode = self.reg(0xb0) & 3;
                // Parameter switching can select a different map. Mode 3
                // with an active parameter window uses the full compositor.
                let table = if matches!(mode, 0 | 3) {
                    self.rotation_table(p, rot, stride, lines)
                } else {
                    None
                };
                if let Some(end) = table {
                    p[232] = (1 + (self.reg(0x3a) >> 10 & 3)) as u32;
                    for i in 0..8 {
                        p[233 + i] = self.reg(l.map_register + i * 2) as u32;
                    }
                    len = end;
                    continue;
                }
                len += stride * lines;
                for (line, row) in p[rot..len].chunks_exact_mut(stride).enumerate() {
                    self.rotation_row(line, l, row);
                }
            }
        }
        for (i, v) in p[256..2304].iter_mut().enumerate() {
            *v = self.palette(i)
        }
        let back = (self.reg(0xac) & 7) * 0x20000 + self.reg(0xae) * 2;
        for y in 0..h {
            let n = 2304 + 3 * y;
            for (i, (a, b)) in self.windows(y, wide).bounds.into_iter().enumerate() {
                p[n + i] = (a | (b << 16)) as u32;
            }
            p[n + 2] = rgb(self.vram(
                back + if self.reg(0xac) & 0x8000 != 0 {
                    y * 2
                } else {
                    0
                },
            ) as u16);
        }
        let ctl = self.reg(0xe0);
        p[137..142].copy_from_slice(&Self::sprite_format(ctl & 15).map(|v| v as u32));
        p[142] = ctl as u32;
        p[143] = ((self.reg(0xe6) >> 4 & 7) * 256) as u32;
        for i in 0..8 {
            p[144 + i] = (self.reg(0xf0 + i / 2 * 2) >> (i % 2 * 8) & 7) as u32;
            p[152 + i] = (self.reg(0x100 + i / 2 * 2) >> (i % 2 * 8) & 31) as u32;
        }
        if ctl >> 12 & 3 == 3 {
            for i in 0..2048 {
                if self.palette_msb(i) {
                    p[160 + i / 32] |= 1 << (i % 32)
                }
            }
        }
        p[15] = len as u32;
        p[136] = (self.reg(0x10e) >> 8 & 31) as u32;
    }
    // When color math and sprite windows are disabled, composition can process
    // whole spans in priority order. Alpha holds the priority of the
    // frontmost dot, with sprites winning ties. No history between fields.
    #[inline(never)]
    fn opaque(
        &self,
        pixels: &mut [u32],
        sprite: &[u16],
        w: usize,
        h: usize,
        layers: &[Layer],
    ) -> bool {
        if self.reg(0xec) & 0x5f != 0
            || self.raster_colors()
            || self.reg(0x110) & 127 != 0
            || self.reg(0x22) & 31 != 0
            || self.reg(0xe0) & 0x30 == 0x10
            || self.reg(0xd6) & 0xaa != 0
            || self.reg(0x9a) & 0x0f0f != 0
            || layers.iter().any(|l| l.index != 4 && l.scale[0] > 256)
        {
            return false;
        }
        let back = (self.reg(0xac) & 7) * 0x20000 + self.reg(0xae) * 2;
        let encode = |sp| {
            self.sprite_dot(sp).map_or(0, |(priority, dot)| {
                (priority as u32) << 24 | (dot.color & 0xffffff)
            })
        };
        let eight = self.reg(0x200) & 1 != 0;
        let mut sprites = [0u32; 256];
        if eight {
            for (i, p) in sprites.iter_mut().enumerate() {
                *p = encode(i as u16)
            }
        }
        let draw = |y: usize, row: &mut [u32], rotation: &mut [u32; 352]| {
            let windows = self.windows(y, w >= 640);
            let sp = &sprite[y * w..(y + 1) * w];
            row.fill(0);
            windows.visible(self.reg(0xd4) >> 8, w, |range| {
                let pairs = row[range.clone()].iter_mut().zip(&sp[range]);
                if eight {
                    for (p, &s) in pairs {
                        *p = sprites[s as u8 as usize]
                    }
                } else {
                    for (p, &s) in pairs {
                        *p = encode(s)
                    }
                }
            });
            for l in layers {
                let win = self.reg(0xd0 + l.index / 2 * 2) >> (l.index % 2 * 8);
                let tag = (l.priority as u32) << 24;
                if l.index == 4 {
                    let shift = usize::from(w >= 640);
                    if h < 448 || y.is_multiple_of(2) {
                        let line = if h >= 448 { y / 2 } else { y };
                        self.rotation_row(line, l, &mut rotation[..w >> shift]);
                    }
                    windows.visible(win, w, |range| {
                        for x in range {
                            let c = rotation[x >> shift];
                            if row[x] < tag && c != 0 {
                                row[x] = (c & 0xffffff) | tag
                            }
                        }
                    });
                } else {
                    windows.visible(win, w, |range| {
                        self.tile_run(l, y, range.start, &mut row[range], tag)
                    });
                }
            }
            let under = rgb(self.vram(
                back + if self.reg(0xac) & 0x8000 != 0 {
                    y * 2
                } else {
                    0
                },
            ) as u16);
            for p in row.iter_mut() {
                *p = if *p == 0 { under } else { *p | 0xff000000 }
            }
        };
        compose_rows(pixels, w, h, || [0u32; 352], draw);
        true
    }
    #[cfg(test)]
    fn draw(&self, pixels: &mut [u32], sprite: &mut [u16]) -> u32 {
        self.compose(pixels, sprite, &mut Fields::default())
    }
    #[inline(never)]
    fn compose(&self, pixels: &mut [u32], sprite: &mut [u16], fields: &mut Fields) -> u32 {
        self.draw_field(pixels, sprite, fields, false)
    }
    fn draw_field(
        &self,
        pixels: &mut [u32],
        sprite: &mut [u16],
        fields: &mut Fields,
        gpu: bool,
    ) -> u32 {
        let tv = self.reg(0);
        let w = [320, 352, 640, 704][tv & 3];
        let h = [224, 240, 256, 224][tv >> 4 & 3] * if tv & 192 == 192 { 2 } else { 1 };
        if gpu
            && (tv & 0x8000 == 0
                || (self.reg(0x20) & 16 != 0
                    && (self.reg(0x22) & 16 != 0
                        || self.reg(0xe8) & 16 != 0
                        || (self.reg(0xb0) & 3 == 3 && self.reg(0xd6) & 0xaa != 0))))
        {
            return 0;
        }
        if tv & 0x8000 == 0 {
            pixels[..w * h].fill(0xff000000);
            return ((w << 16) | h) as u32;
        }
        let mut base_layers = std::array::from_fn::<_, 5, _>(|i| self.layer(i));
        let active = base_layers
            .iter()
            .filter(|l| l.enabled && l.priority > 0)
            .count();
        base_layers.sort_by_key(|l| {
            (
                !l.enabled || l.priority == 0,
                7 - l.priority,
                (l.index + 1) % 5,
            )
        });
        let low_x = w >= 640 && self.reg(0x200) & 1 == 0;
        let low_y = h >= 448 && self.reg(0x202) & 8 == 0;
        let sx = w >> usize::from(low_x);
        let sy = h >> usize::from(low_y);
        // Only the front bank is sampled between manual swaps. The next
        // swap rasterizes its own command list, so intermediate back-bank
        // images are never consumed. VDP2 still runs for every field.
        let held = fields.held(self, w, h);
        if !held {
            self.sprites(&mut sprite[..sx * sy], sx, sy);
        }
        // Automatic, non-woven fields do not consume display-size
        // history. Let the fragment shader expand the native VDP1 raster.
        let compact =
            gpu && self.reg(0x202) & 2 == 0 && (h < 448 || low_y || self.reg(0x3f8) & 1 != 0);
        if !held && !compact && (low_x || low_y) {
            for j in (0..h).rev() {
                for i in (0..w).rev() {
                    sprite[j * w + i] =
                        sprite[(j >> usize::from(low_y)) * sx + (i >> usize::from(low_x))];
                }
            }
        }
        fields.update(self, sprite, w, h);
        if gpu {
            self.packet(pixels, w, h, &base_layers[..active]);
            pixels[228] = u32::from(compact && low_x);
            pixels[229] = u32::from(compact && low_y);
            return ((w << 16) | h) as u32;
        }
        #[cfg(test)]
        let batch = !fields.scalar;
        #[cfg(not(test))]
        let batch = true;
        if batch && self.opaque(pixels, sprite, w, h, &base_layers[..active]) {
            return ((w << 16) | h) as u32;
        }
        let back = (self.reg(0xac) & 7) * 0x20000 + self.reg(0xae) * 2;
        let mosaic = self.reg(0x22);
        let ctrl = self.reg(0xec);
        let mode = self.reg(0xb0) & 3;
        let other = self.layer_bank(4, 1);
        // Color calculation needs the two highest visible dots. Retain
        // the existing ordering and blend logic, but sample regular tile
        // and bitmap spans only once. Zero is transparent, all actual
        // colors have opaque alpha, including black.
        let sprite = &*sprite;
        let sw_enabled = self.reg(0xe0) & 0x30 == 0x10 && (2..=7).contains(&(self.reg(0xe0) & 15));
        let draw = |y: usize, dst: &mut [u32], rows: &mut [[u32; 704]; 4]| {
            let colors = self.color_base(y >> usize::from(h >= 448));
            let mut row = base_layers;
            let layers = &mut row[..active];
            for layer in layers.iter_mut() {
                self.scroll_line(layer, y);
            }
            let windows = self.windows(y, w >= 640);
            let mut ready = 0usize;
            if batch && !sw_enabled {
                for l in layers.iter().filter(|l| {
                    l.index < 4
                        && l.vc.is_none()
                        && mosaic & (1 << l.index) == 0
                        && (1..=256).contains(&l.scale[0])
                }) {
                    let win = self.reg(0xd0 + l.index / 2 * 2) >> (l.index % 2 * 8);
                    let dst = &mut rows[l.index][..w];
                    dst.fill(0);
                    windows.visible(win, w, |range| {
                        self.tile_run(l, y, range.start, &mut dst[range], 0xff000000)
                    });
                    ready |= 1 << l.index;
                }
            }
            let sy = if h >= 448 { y / 2 } else { y };
            let rotate = self.reg(32) & 16 != 0;
            let spans = std::array::from_fn::<_, 2, _>(|b| {
                if rotate && (mode >= 2 || b == mode) {
                    // Rotation parameters and coefficient addresses advance
                    // once per scanline of the field, even when two fields
                    // occupy separate rows of the output surface.
                    let line = if mosaic & 16 != 0 {
                        sy - sy % ((mosaic >> 12 & 15) + 1)
                    } else {
                        sy
                    };
                    Some(self.rotation_bank(line, b))
                } else {
                    None
                }
            });
            let under = Dot {
                color: rgb(self.vram(
                    back + if self.reg(0xac) & 0x8000 != 0 {
                        y * 2
                    } else {
                        0
                    },
                ) as u16),
                bit: 32,
                ratio: self.reg(0x10e) >> 8 & 31,
                mix: false,
            };
            let line_color = if self.reg(0xe8) & 0x1f != 0 {
                let addr = (self.reg(0xa8) & 7) * 0x20000 + self.reg(0xaa) * 2;
                let index = self.vram(
                    addr + if self.reg(0xa8) & 0x8000 != 0 {
                        sy * 2
                    } else {
                        0
                    },
                ) & 2047;
                Some((
                    index,
                    Dot {
                        color: self.palette(index),
                        bit: 0,
                        ratio: self.reg(0x10e) & 31,
                        mix: false,
                    },
                ))
            } else {
                None
            };
            for (x, &sp) in sprite[y * w..(y + 1) * w].iter().enumerate() {
                let sw = sw_enabled && sp & 0x8000 != 0;
                let mut front = None;
                let mut second = under;
                let mut obj = if sw || windows.hit(self.reg(0xd4) >> 8, x, sw) {
                    None
                } else {
                    self.sprite_dot(sp)
                };
                for l in layers.iter() {
                    if let Some((priority, dot)) = obj {
                        if priority >= l.priority {
                            obj = None;
                            if front.is_some() {
                                second = dot;
                                break;
                            }
                            front = Some(dot);
                            if !dot.mix {
                                break;
                            }
                        }
                    }
                    let bit = 1 << l.index;
                    let mut line_offset = None;
                    let color = if ready & bit != 0 {
                        let c = rows[l.index][x];
                        (c != 0).then_some(c)
                    } else {
                        let win = self.reg(0xd0 + l.index / 2 * 2) >> (l.index % 2 * 8);
                        if windows.hit(win, x, sw) {
                            continue;
                        }
                        let (mut u, mut v) = (x, y);
                        if mosaic & bit != 0 {
                            u -= u % ((mosaic >> 8 & 15) + 1);
                            v -= v % ((mosaic >> 12 & 15) + 1);
                        }
                        let mut l = l;
                        if l.index == 4 {
                            let dot = if w >= 640 { u / 2 } else { u };
                            let mut b = match mode {
                                1 => 1,
                                3 => usize::from(windows.hit(self.reg(0xd6), x, sw)),
                                _ => 0,
                            };
                            let mut span = spans[b].as_ref().unwrap();
                            let mut coefficient = span.coefficient(self, dot);
                            if span.ctrl & 0x13 == 0x11 {
                                line_offset = Some((coefficient >> 24 & 127) as usize);
                            }
                            if mode == 2 && coefficient >> 31 != 0 {
                                b = 1;
                                span = spans[1].as_ref().unwrap();
                                coefficient = span.first;
                            }
                            if b == 1 {
                                l = &other
                            }
                            let Some(pos) = span.at(dot, l, coefficient) else {
                                continue;
                            };
                            (u, v) = pos;
                        }
                        self.pixel(l, u, v)
                    };
                    if let Some(color) = color {
                        let dot = Dot {
                            color,
                            bit,
                            ratio: self.reg(0x108 + 2 * (l.index / 2)) >> (l.index % 2 * 8) & 31,
                            mix: ctrl & bit != 0,
                        };
                        if front.is_some() {
                            second = dot;
                            break;
                        }
                        front = Some(dot);
                        if !dot.mix {
                            break;
                        }
                        if let Some((index, mut line)) =
                            line_color.filter(|_| self.reg(0xe8) & bit != 0)
                        {
                            if let Some(low) = line_offset {
                                line.color = self.palette((index & !127) | low);
                            }
                            second = line;
                            break;
                        }
                    }
                }
                if let Some((_, dot)) = obj {
                    if front.is_none() {
                        front = Some(dot)
                    } else if second.bit == 32 {
                        second = dot
                    }
                }
                let top = front.unwrap_or(under);
                dst[x] = self.finish(
                    top,
                    second,
                    top.mix && !windows.hit(self.reg(0xd6) >> 8, x, sw),
                    colors,
                );
            }
        };
        compose_rows(pixels, w, h, || [[0u32; 704]; 4], draw);

        ((w << 16) | h) as u32
    }
}
// Keep the last drawn lines of the two fields separately. The worker can
// consume non-consecutive snapshots; weaving across such a gap produces
// combing, so the first new field is reconstructed from its full command list.
#[derive(Default)]
struct Fields {
    #[cfg(test)]
    scalar: bool,
    banks: [Vec<u16>; 2],
    geometry: (usize, usize, usize),
    last: Option<(usize, u32)>,

    manual_epoch: u32,
}
impl Fields {
    fn geometry(v: &View<'_>, w: usize, h: usize) -> (usize, usize, usize) {
        (w, h, (v.reg(0x202) & 10) | (v.reg(0x200) & 1) << 4)
    }
    fn epoch(v: &View<'_>) -> u32 {
        ((v.reg(0x3f4) << 16) | v.reg(0x3f6)) as u32
    }
    fn held(&self, v: &View<'_>, w: usize, h: usize) -> bool {
        let ctrl = v.reg(0x202);
        ctrl & 2 != 0
            && !(h >= 448 && ctrl & 8 != 0)
            && self.last.is_some()
            && self.geometry == Self::geometry(v, w, h)
            && self.manual_epoch == Self::epoch(v)
    }
    fn update(&mut self, v: &View<'_>, buf: &mut [u16], w: usize, h: usize) {
        let ctrl = v.reg(0x202);
        let interlace = h >= 448 && ctrl & 8 != 0;
        let manual = ctrl & 2 != 0;
        let geometry = Self::geometry(v, w, h);
        let serial = ((v.reg(0x3f0) << 16) | v.reg(0x3f2)) as u32;

        if self.geometry != geometry {
            self.geometry = geometry;
            self.last = None;

            for bank in &mut self.banks {
                bank.clear()
            }
        }
        if interlace && v.reg(0x3f8) & 1 != 0 {
            // No previous field is used by this presentation mode. Resume
            // weaving only once a fresh adjacent pair has been captured.
            self.last = None;
        } else if interlace {
            let parity = ctrl >> 2 & 1;
            let old = 1 - parity;
            let adjacent = self.last == Some((old, serial.wrapping_sub(1)));
            let current = &mut self.banks[parity];
            current.resize(w * h / 2, 0);
            for y in 0..h / 2 {
                let i = (2 * y + parity) * w;
                current[y * w..(y + 1) * w].copy_from_slice(&buf[i..i + w]);
            }
            // The preview can reconstruct both parities from this command
            // list without modifying the SH-2's view of the VDP registers.
            if adjacent {
                let prev = &self.banks[old];
                for y in 0..h / 2 {
                    let i = (2 * y + old) * w;
                    buf[i..i + w].copy_from_slice(&prev[y * w..(y + 1) * w])
                }
            }
            self.last = Some((parity, serial));
        } else if manual {
            let epoch = Self::epoch(v);
            let front = &mut self.banks[0];
            if self.last.is_none() || epoch != self.manual_epoch {
                front.resize(w * h, 0);
                front.copy_from_slice(&buf[..w * h]);
                self.manual_epoch = epoch;
            } else {
                buf[..w * h].copy_from_slice(front);
            }
            self.last = Some((0, serial));
        }
    }
}

struct Raster {
    fields: Fields,
    data: Vec<u8>,
    frame: Vec<u32>,
    sprite: Vec<u16>,
}
thread_local! {static RASTER:std::cell::RefCell<Raster>=std::cell::RefCell::new(Raster{fields:Fields::default(),data:vec![0;VIDEO_BYTES],frame:vec![0;704*512],sprite:vec![0;704*512]})}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn video_input() -> *mut u8 {
    RASTER.with_borrow_mut(|r| r.data.as_mut_ptr())
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn pixels() -> *const u32 {
    RASTER.with_borrow(|r| r.frame.as_ptr())
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn render() -> u32 {
    RASTER.with_borrow_mut(|r| View(&r.data).compose(&mut r.frame, &mut r.sprite, &mut r.fields))
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn gpu_field() -> u32 {
    RASTER.with_borrow_mut(|r| packet(&r.data, &mut r.frame, &mut r.sprite, &mut r.fields))
}
// In 8-bit mode each framebuffer word contains one palette index. Pack
// only the upload buffer, leaving the u16 field history untouched.
fn pack_indices(data: &mut [u16]) {
    #[cfg(not(any(
        target_arch = "wasm32",
        all(target_arch = "aarch64", target_endian = "little")
    )))]
    let mut i = 0;
    #[cfg(any(
        target_arch = "wasm32",
        all(target_arch = "aarch64", target_endian = "little")
    ))]
    let mut i = {
        // SAFETY: Wasm validates SIMD support at module load. Little-endian
        // ARM64 builds of the native players have NEON enabled.
        unsafe { pack_vectors(data) }
    };
    while i < data.len() / 2 {
        data[i] = (data[2 * i] & 255) | (data[2 * i + 1] << 8);
        i += 1;
    }
}

#[cfg(any(
    target_arch = "wasm32",
    all(target_arch = "aarch64", target_endian = "little")
))]
#[cfg_attr(target_arch = "wasm32", target_feature(enable = "simd128"))]
unsafe fn pack_vectors(data: &mut [u16]) -> usize {
    let ptr = data.as_mut_ptr();
    let blocks = data.len() / 16;
    for i in 0..blocks {
        // SAFETY: each iteration reads 16 words and writes 8. Both
        // unaligned loads precede the potentially overlapping store.
        let src = ptr.add(i * 16);
        let dst = ptr.add(i * 8);
        #[cfg(target_arch = "wasm32")]
        {
            use core::arch::wasm32::*;
            let a = v128_load(src.cast());
            let b = v128_load(src.add(8).cast());
            v128_store(
                dst.cast(),
                i8x16_shuffle::<0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30>(a, b),
            );
        }
        #[cfg(target_arch = "aarch64")]
        {
            use core::arch::aarch64::*;
            let a = vld1q_u8(src.cast());
            let b = vld1q_u8(src.add(8).cast());
            vst1q_u8(dst.cast(), vuzp1q_u8(a, b));
        }
    }
    blocks * 8
}

fn packet(data: &[u8], frame: &mut [u32], sprite: &mut [u16], fields: &mut Fields) -> u32 {
    let size = View(data).draw_field(frame, sprite, fields, true);
    // Only the transport copy is packed. Interlace history remains
    // full width and sprites() clears the raster on the next draw.
    if size != 0 && frame[227] != 0 {
        let dots = ((size >> 16) * (size & 65535)) >> (frame[228] + frame[229]);
        pack_indices(&mut sprite[..dots as usize]);
    }
    size
}
#[cfg(all(target_arch = "aarch64", unix))]
pub(crate) fn prepare_gpu<R>(data: &[u8], send: impl FnOnce(u32, &[u32], &[u16]) -> R) -> R {
    RASTER.with_borrow_mut(|r| {
        let size = packet(data, &mut r.frame, &mut r.sprite, &mut r.fields);
        if size == 0 {
            // The rejected mode has not touched the field history.
            let wh = View(data).compose(&mut r.frame, &mut r.sprite, &mut r.fields);
            send(wh, &r.frame[..((wh >> 16) * (wh & 65535)) as usize], &[])
        } else {
            let dots = ((size >> 16) * (size & 65535)) >> (r.frame[228] + r.frame[229]);
            let count = dots >> u32::from(r.frame[227] != 0);
            send(
                size,
                &r.frame[..r.frame[15] as usize],
                &r.sprite[..count as usize],
            )
        }
    })
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn gpu_sprites() -> *const u16 {
    RASTER.with_borrow(|r| r.sprite.as_ptr())
}
#[test]
fn channels() {
    assert_eq!(rgb(31).to_le_bytes(), [255, 0, 0, 255]);
    assert_eq!(rgb(0x7c00).to_le_bytes(), [0, 0, 255, 255])
}

#[test]
fn skewed_edges_and_full_height() {
    let mut data = vec![0; VIDEO_BYTES];
    let mut write = |off: usize, v: u16| data[off..off + 2].copy_from_slice(&v.to_be_bytes());
    write(V, 0x80c3);
    write(V + 0x202, 8);
    write(V + 0xe0, 32);
    write(V + 0xf0, 1);
    write(0, 4);
    write(6, 0x801f);
    for (i, v) in [10, 10, 30, 10, 40, 20, 20, 20].iter().enumerate() {
        write(12 + 2 * i, *v)
    }
    write(32, 0x8000);
    let mut pixels = vec![0; 704 * 448];
    let mut sprites = vec![0; 704 * 448];
    let size = View(&data).draw(&mut pixels, &mut sprites);
    assert_eq!(size, (704 << 16) | 448);
    for y in 10..=20 {
        assert_eq!(pixels[y * 704 + 44], rgb(31))
    }
    assert_eq!(pixels[20 * 704 + 22], rgb(0));
    assert_eq!(pixels[10 * 704 + 78], rgb(0));
}
#[test]
fn coefficient_split_matches_signed_per_dot_addressing() {
    let data = vec![0; VIDEO_BYTES];
    let mut span = View(&data).rotation_bank(0, 0);
    for width in [320, 352] {
        for address in [-2048, -2047, -11, 0, 1, 511, 512, 1023, 1024, 3071] {
            for delta in -9..=9 {
                span.address = address;
                span.delta = delta;
                let mut prior = address >> 10;
                let mut changes = vec![];
                for x in 1..width {
                    let index = (address + delta * x as i64) >> 10;
                    if index != prior {
                        changes.push(x);
                    }
                    prior = index;
                }
                let expected = match changes.as_slice() {
                    [] => Some(width),
                    [x] => Some(*x),
                    _ => None,
                };
                assert_eq!(span.split(width), expected);
            }
        }
    }
}

#[test]
fn rotation_identity() {
    let mut data = vec![0; VIDEO_BYTES];
    for i in [16, 20, 28, 44, 76, 80] {
        data[BG + i..BG + i + 4].copy_from_slice(&65536u32.to_be_bytes())
    }
    let v = View(&data);
    let span = v.rotation_bank(101, 0);
    assert_eq!(span.at(67, &v.layer(4), 0), Some((67, 101)));
}

#[cfg(test)]
mod accuracy {
    use super::*;
    fn wr(data: &mut [u8], i: usize, v: u16) {
        data[i..i + 2].copy_from_slice(&v.to_be_bytes())
    }
    fn image(data: &[u8]) -> Vec<u32> {
        let mut frame = vec![0; 320 * 224];
        View(data).draw(&mut frame, &mut vec![0; 320 * 224]);
        frame
    }
    #[test]
    fn contiguous_sprites_match_general_clipping() {
        let mut d = vec![0; VIDEO_BYTES];
        wr(&mut d, 6, 0x7f0);
        wr(&mut d, 8, 128);
        wr(&mut d, 10, 0x202);
        wr(&mut d, 32, 0x8000);
        for i in 0..32 {
            wr(
                &mut d,
                1024 + 2 * i,
                [0x8123, 0x7fff, 0, 0x8000, 0x1234, 0x89ab][i % 6],
            );
        }
        for eight in [0, 1] {
            wr(&mut d, V + 0x200, eight);
            for x in [-20i16, -4, -1, 0, 5, 14] {
                wr(&mut d, 12, x as u16);
                for flags in [0x80, 0xc0, 0x28, 0x68, 0xa8, 0xe8] {
                    let mut compare = |user: u16| {
                        wr(&mut d, 4, flags | user);
                        let mut buf = [0; 24];
                        View(&d).sprites(&mut buf, 12, 2);
                        buf
                    };
                    assert_eq!(compare(0), compare(0x400));
                }
            }
        }
    }
    #[test]
    fn packed_indices_preserve_order_and_tail() {
        for count in 0..=130 {
            let mut dots: Vec<u16> = (0..count).map(|i| (i * 173 + 31) & 255).collect();
            let original = dots.clone();
            pack_indices(&mut dots);
            let expected: Vec<_> = original
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| p[0] | p[1] << 8)
                .collect();
            assert_eq!(dots[..expected.len()], expected);
            assert_eq!(dots[expected.len()..], original[expected.len()..]);
        }
    }
    #[test]
    fn span_columns_match_independent_samples() {
        for width in (8..=504).step_by(8) {
            for len in [
                1,
                2,
                7,
                width / 2 - 1,
                width / 2,
                width - 1,
                width,
                width + 1,
                511,
                8192,
            ] {
                for flip in [false, true] {
                    for (hss, odd) in [(false, 0), (true, 0), (true, 1)] {
                        let at = columns(len, width, flip, hss, odd);
                        for i in 0..len {
                            assert_eq!(at(i), sample_column(i, len, width, flip, hss, odd));
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn sprite_bands_preserve_blending_clips_and_order() {
        let mut d = vec![0; VIDEO_BYTES];
        // Overlapping primitives cover both sides of each band boundary.
        for (n, (kind, mode, color, points)) in [
            (9, 0, 0, [0, 0, 0, 0, 28, 16, 0, 0]),
            (4, 0, 0x8410, [-1, -1, 32, -1, 32, 19, -1, 19]),
            (0, 0xc0, 0x30, [3, 3, 0, 0, 0, 0, 0, 0]),
            (2, 0x0143, 0x8400, [3, -2, 12, 1, 33, 14, 4, 19]),
            (6, 0, 0xff00, [0, 2, 31, 17, 0, 0, 0, 0]),
            (4, 3, 0x8200, [8, 1, 21, 5, 24, 17, 1, 12]),
        ]
        .into_iter()
        .enumerate()
        {
            let p = n * 32;
            wr(&mut d, p, kind);
            wr(&mut d, p + 4, mode);
            wr(&mut d, p + 6, color);
            wr(&mut d, p + 8, 128);
            wr(&mut d, p + 10, 0x210);
            for (i, x) in points.into_iter().enumerate() {
                wr(&mut d, p + 12 + i * 2, x as u16);
            }
        }
        wr(&mut d, 192, 0x8000);
        d[1024..1152].fill(0x23);
        let v = View(&d);
        let mut whole = [0; 32 * 19];
        v.sprite_rows(&mut whole, 32, 19, 0);
        assert!(whole.iter().any(|&p| p != 0));
        for lines in [1, 3, 7, 10] {
            let mut split = [0xffff; 32 * 19];
            for (i, rows) in split.chunks_mut(32 * lines).enumerate() {
                v.sprite_rows(rows, 32, 19, (i * lines) as i32);
            }
            assert_eq!(split, whole);
        }
    }
    #[test]
    fn line_steps_match_coordinate_rounding() {
        let start = (4, -13);
        for x in -37..=37 {
            for y in -37..=37 {
                let end = (x, y);
                for n in [distance(start, end), distance(start, end) + 7] {
                    for (i, at) in line(start, end, n) {
                        assert_eq!(at, lerp(start, end, i, n));
                    }
                }
            }
        }
    }

    #[test]
    fn textured_quads_match_full_clip_path() {
        let mut d = vec![0; VIDEO_BYTES];
        wr(&mut d, V + 0x200, 1);
        wr(&mut d, 6, 0xc0);
        wr(&mut d, 8, 128);
        wr(&mut d, 10, 0x401);
        wr(&mut d, 32, 0x8000);
        for (i, b) in d[1024..1056].iter_mut().enumerate() {
            *b = if i % 6 == 0 { 255 } else { (i * 16) as u8 };
        }
        wr(&mut d, 28, 144);
        for (i, color) in [0, 0x4210, 0x2312, 0x7fff].into_iter().enumerate() {
            wr(&mut d, 1152 + 2 * i, color);
        }
        for flip in [0, 16, 32, 48] {
            for (kind, fmt, eight) in (0u16..=7)
                .flat_map(|fmt| [(2, fmt, 0), (2, fmt, 1)])
                .chain([(4, 0, 0), (4, 0, 1)])
            {
                wr(&mut d, 0, kind | flip);
                wr(&mut d, V + 0x200, eight);
                for flags in [0x1000u16, 0x1040, 0x1080, 0x80, 0xc0, 0x1004, 0xc4, 4, 0] {
                    for (i, points) in [
                        [-2, 9, 6, -2, 29, 8, 1, 6],
                        [12, 1, 1, 8, 40, 7, 3, 2],
                        [2, 3, 2, 3, 2, 3, 2, 3],
                    ]
                    .iter()
                    .enumerate()
                    {
                        for (j, &x) in points.iter().enumerate() {
                            wr(&mut d, 12 + 2 * j, x as u16);
                        }
                        let mut compare = |user: u16| {
                            let mut output = [0; 32 * 12];
                            wr(&mut d, 4, flags | (fmt << 3) | user);
                            let view = View(&d);
                            if user == 0 {
                                for (n, rows) in output.chunks_mut(5 * 32).enumerate() {
                                    view.sprite_rows(rows, 32, 12, (n * 5) as i32);
                                }
                            } else {
                                view.sprites(&mut output, 32, 12);
                            }
                            output
                        };
                        // A full-surface user clip is a no-op that forces the
                        // general rasterizer, including the end-code counter.
                        assert_eq!(compare(0), compare(0x400), "case {i} mode {flags:x}");
                    }
                }
            }
        }
    }
    #[test]
    fn raster_offsets_apply_to_both_rows_of_a_double_density_line() {
        let mut d = vec![0; VIDEO_BYTES];
        wr(&mut d, V, 0x80c0);
        wr(&mut d, BG, 0x7fff);
        d[V + 0x3fa] = 1;
        wr(&mut d, V + 0x400, 32);
        wr(&mut d, V + 0x404, 0x100);
        wr(&mut d, V + 0x410, 32);
        wr(&mut d, V + 0x412, 32);
        wr(&mut d, V + 0x41c, 0x100);
        let mut frame = vec![0; 704 * 512];
        let mut sprites = vec![0; 704 * 512];
        let view = View(&d);
        view.draw(&mut frame, &mut sprites);
        assert_eq!(
            [frame[0], frame[320], frame[640], frame[960], frame[1280]],
            [0xffffff00, 0xffffff00, 0xffff00ff, 0xffff00ff, 0xffffffff]
        );
        view.draw_field(&mut frame, &mut sprites, &mut Fields::default(), true);
        let start = frame[230] as usize;
        assert_eq!(frame[231], 1);
        assert_eq!(frame[start + 2] as i32, -256);
        assert_eq!(frame[start + 8 + 6] as i32, -256);
    }
    #[test]
    fn gpu_scanline_tables_share_a_packet_with_rotation_samples() {
        let mut d = vec![0; VIDEO_BYTES];
        for (reg, value) in [
            (0, 0x81e3),
            (0x20, 0x13),
            (0xf8, 0x0305),
            (0xfc, 1),
            (0x9a, 0x0f0f),
            (0xa2, 0x900),
            (0x9e, 0x800),
            (0xe8, 1),
        ] {
            wr(&mut d, V + reg, value);
        }
        wr(&mut d, BG + 0x1200, 2);
        wr(&mut d, BG + 0x1202, 0x8000);
        let mut frame = vec![0; 704 * 512];
        let mut sprites = vec![0; 704 * 512];
        let size = View(&d).draw_field(&mut frame, &mut sprites, &mut Fields::default(), true);
        assert_eq!(size, (704 << 16) | 512);
        assert_eq!(frame[226], 4096);
        assert_eq!(frame[16 + 21], 4096 + 512);
        assert_eq!(frame[4096 + 512], 2 * 256 + 128);
        assert_eq!(frame[16 + 22], (8 << 24) + 0x1000);
        assert_eq!(frame[40 + 22], (8 << 24) + 0x1004);
        assert_eq!(frame[14], 4096 + 512 + 2 * 512 * 4);
        assert_eq!(frame[232], 1);
        assert_eq!(frame[15], frame[14] + 9 * 256);
        wr(&mut d, V + 0xb0, 2);
        View(&d).draw_field(&mut frame, &mut sprites, &mut Fields::default(), true);
        assert_eq!(frame[232], 0);
        assert_eq!(frame[15], frame[14] + 352 * 256);
        // Rotation line color can depend on coefficient bits at each dot.
        wr(&mut d, V + 0xe8, 16);
        assert_eq!(
            View(&d).draw_field(&mut frame, &mut sprites, &mut Fields::default(), true),
            0
        );
    }
    #[test]
    fn coefficient_switch_and_line_color_follow_the_dot() {
        let mut d = vec![0; VIDEO_BYTES];
        for (reg, value) in [
            (0, 0x8000),
            (0x20, 16),
            (0x2a, 0x1200),
            (0x3e, 0x21),
            (0xfc, 1),
            (0xb0, 2),
            (0xb4, 0x11),
            (0xe8, 16),
            (0xec, 0x110),
            (0xaa, 0x600),
        ] {
            wr(&mut d, V + reg, value);
        }
        // Both bitmaps are solid. The address advances half an entry per
        // dot and one entry per line, producing a diagonal A/B boundary.
        wr(&mut d, BG + 84, 0x100);
        wr(&mut d, BG + 88, 1);
        wr(&mut d, BG + 94, 0x8000);
        for (i, val) in [0x8300, 0x8400, 0x0501, 0x0601].into_iter().enumerate() {
            wr(&mut d, BG + 0x400 + i * 4, val);
        }
        wr(&mut d, BG + 0xc00, 0x180);
        wr(&mut d, BG + 0x20000, 0x0101);
        wr(&mut d, BG + 0x40000, 0x0202);
        wr(&mut d, PAL + 2, 31);
        wr(&mut d, PAL + 4, 992);
        for n in 3..=6 {
            wr(&mut d, PAL + (0x180 + n) * 2, (n << 10) as u16);
        }
        let f = image(&d);
        for (x, n) in [3, 3, 4, 4, 5, 5, 6, 6].into_iter().enumerate() {
            let color = rgb(if x < 4 { 992 } else { 31 }) | rgb(n << 10);
            assert_eq!(f[x], color);
            if x >= 2 {
                assert_eq!(f[320 + x - 2], color);
            }
        }
    }
    #[test]
    fn signed_short_coefficients_wrap_in_color_ram() {
        let mut d = vec![0; VIDEO_BYTES];
        wr(&mut d, V + 14, 0x8000);
        wr(&mut d, V + 0xb4, 3);
        wr(&mut d, BG + 92, 0xffff);
        wr(&mut d, BG + 20, 1);
        wr(&mut d, BG + 28, 1);
        wr(&mut d, PAL + 0x800, 0x8000);
        wr(&mut d, PAL + 0xffe, 0x7c00);
        let v = View(&d);
        let s = v.rotation_bank(0, 0);
        assert_eq!(s.first, 0x80000000);
        assert_eq!(s.at(0, &v.layer(4), s.first), None);
        assert_eq!(s.at(1, &v.layer(4), s.coefficient(&v, 1)), Some((2047, 0)));
    }
    #[test]
    fn composition_keeps_rotation_pairs_and_absolute_line_numbers() {
        for (w, h) in [(320, 224), (352, 240), (640, 512), (704, 448), (352, 34)] {
            let mut pixels = vec![u32::MAX; w * h + 1];
            compose_rows(
                &mut pixels,
                w,
                h,
                || usize::MAX,
                |y, row, previous| {
                    if y.is_multiple_of(2) {
                        *previous = y;
                    } else {
                        assert_eq!(*previous, y - 1);
                    }
                    assert_eq!(row.len(), w);
                    row.fill(y as u32);
                },
            );
            assert_eq!(pixels[w * h], u32::MAX);
            assert!(pixels[..w * h]
                .iter()
                .enumerate()
                .all(|(i, &p)| p == (i / w) as u32));
        }
    }

    #[test]
    fn high_resolution_rotation_uses_field_lines_and_normal_dot_clock() {
        let mut d = vec![0; VIDEO_BYTES];
        for (reg, value) in [
            (0, 0x80c3),
            (0x20, 16),
            (0x2a, 0x1200),
            (0x3e, 1),
            (0xfc, 1),
        ] {
            wr(&mut d, V + reg, value);
        }
        for off in [16, 20, 28, 44, 76, 80] {
            wr(&mut d, BG + off, 1);
        }
        wr(&mut d, PAL + 2, 31);
        wr(&mut d, PAL + 4, 992);
        wr(&mut d, PAL + 6, 31744);
        wr(&mut d, BG + 0x20000, 0x0102);
        wr(&mut d, BG + 0x20200, 0x0300);
        let mut frame = vec![0; 704 * 448];
        View(&d).draw(&mut frame, &mut vec![0; 704 * 448]);
        assert_eq!(&frame[..4], &[rgb(31), rgb(31), rgb(992), rgb(992)]);
        assert_eq!(&frame[704..708], &frame[..4]);
        assert_eq!(&frame[1408..1410], &[rgb(31744); 2]);
        // Without double-density interlace, each output row is a field line.
        wr(&mut d, V, 0x8003);
        View(&d).draw(&mut frame, &mut vec![0; 704 * 448]);
        assert_eq!(&frame[704..706], &[rgb(31744); 2]);
    }
    #[test]
    fn extended_character_address_and_palette_mirroring() {
        let mut d = vec![0; VIDEO_BYTES];
        wr(&mut d, V + 0x30, 0xc004);
        wr(&mut d, V + 0x40, 1);
        wr(&mut d, BG + 8192, 1);
        wr(&mut d, BG + 0x20020, 0x1000);
        wr(&mut d, PAL + 2, 31);
        wr(&mut d, PAL + 2050, 992);
        let v = View(&d);
        assert_eq!(v.pixel(&v.layer(0), 0, 0), Some(rgb(31)));
        assert_eq!(v.palette(1025), rgb(31));
        wr(&mut d, V + 14, 4096);
        assert_eq!(View(&d).palette(1025), rgb(992));
    }
    #[test]
    fn subpixel_scroll_accumulates_before_rounding() {
        let mut d = vec![0; VIDEO_BYTES];
        wr(&mut d, V + 0x28, 0x32);
        wr(&mut d, V + 0x7a, 0x8000);
        wr(&mut d, V + 0x72, 0x8000);
        wr(&mut d, BG, 0x801f);
        wr(&mut d, BG + 2, 0x83e0);
        let v = View(&d);
        assert_eq!(v.pixel(&v.layer(0), 0, 0), Some(rgb(31)));
        assert_eq!(v.pixel(&v.layer(0), 1, 0), Some(rgb(992)));
    }
    #[test]
    fn foreground_and_back_screen() {
        let mut d = vec![0; VIDEO_BYTES];
        for (r, v) in [
            (0, 0x8000),
            (32, 1),
            (0x28, 0x32),
            (0xf8, 1),
            (0xec, 1),
            (0x108, 15),
            (0xae, 500),
        ] {
            wr(&mut d, V + r, v)
        }
        wr(&mut d, BG, 0x801f);
        wr(&mut d, BG + 1000, 0x7c00);
        assert_eq!(image(&d)[0], 0xff7f007f);
        wr(&mut d, V + 0xec, 0x101);
        assert_eq!(image(&d)[0], 0xffff00ff);
        wr(&mut d, V + 0xd6, 0x0200);
        assert_eq!(image(&d)[0], 0xff0000ff);
        wr(&mut d, V + 0xd0, 2);
        assert_eq!(image(&d)[0], 0xffff0000);
    }
    #[test]
    fn combine_two_backgrounds_and_sprite() {
        let mut d = vec![0; VIDEO_BYTES];
        for (r, v) in [
            (0, 0x8000),
            (32, 3),
            (0x28, 0x3232),
            (0x3c, 0x10),
            (0xf8, 0x102),
            (0xf0, 3),
            (0xe0, 0x1320),
            (0xec, 65),
            (0x100, 15),
            (0x108, 15),
        ] {
            wr(&mut d, V + r, v)
        }
        wr(&mut d, BG, 0x801f);
        wr(&mut d, BG + 0x20000, 0xfc00);
        wr(&mut d, 0, 4);
        wr(&mut d, 6, 0x83e0);
        wr(&mut d, 32, 0x8000);
        assert_eq!(image(&d)[0], 0xff007f7f);
        wr(&mut d, 0, 0x8000);
        assert_eq!(image(&d)[0], 0xff7f007f);
    }
    #[test]
    fn fractional_vertical_scroll_carries_at_a_cell_boundary() {
        let mut d = vec![0; VIDEO_BYTES];
        for (r, v) in [(0x28, 0x32), (0x9a, 7), (0x9e, 0x800), (0xa2, 0x900)] {
            wr(&mut d, V + r, v);
        }
        // Start at 192/256 of a line. Only the next cell adds 64/256.
        wr(&mut d, BG + 0x1206, 0xc000);
        wr(&mut d, BG + 0x1006, 0x4000);
        wr(&mut d, BG + 14, 0x801f);
        wr(&mut d, BG + 1024 + 16, 0x83e0);
        let v = View(&d);
        let mut l = v.layer(0);
        v.scroll_line(&mut l, 0);
        assert_eq!(v.pixel(&l, 7, 0), Some(rgb(31)));
        assert_eq!(v.pixel(&l, 8, 0), Some(rgb(992)));
        wr(&mut d, V + 0x9a, 0x101);
        let v = View(&d);
        assert_eq!(v.layer(0).vc, Some((0x1000, 8)));
        assert_eq!(v.layer(1).vc, Some((0x1004, 8)));
    }
    #[test]
    fn line_scroll_and_window() {
        let mut d = vec![0; VIDEO_BYTES];
        for (r, v) in [
            (0, 0x8000),
            (32, 1),
            (0x28, 0x32),
            (0xf8, 1),
            (0x9a, 14),
            (0xa2, 1024),
            (0xd0, 3),
            (0xc4, 2),
        ] {
            wr(&mut d, V + r, v)
        }
        wr(&mut d, BG + 2048, 2);
        wr(&mut d, BG + 2052, 1);
        wr(&mut d, BG + 2056, 1);
        for i in 0..3 {
            wr(&mut d, BG + 1028 + i * 2, 0x801f)
        }
        assert_eq!(image(&d)[..3], [rgb(31), rgb(31), rgb(0)]);
        let w = Windows {
            bounds: [(0, 5), (3, 7)],
        };
        assert!(w.hit(0x0a, 1, false));
        assert!(!w.hit(0x8a, 1, false));
        assert!(w.hit(0x8a, 4, false));
    }
    #[test]
    fn high_speed_shrink_selects_source_parity_before_flip() {
        let mut d = vec![0; VIDEO_BYTES];
        for (reg, v) in [
            (0, 2),
            (4, 0x1000),
            (8, 64),
            (10, 0x101),
            (16, 3),
            (20, 3),
            (32, 0x8000),
        ] {
            wr(&mut d, reg, v);
        }
        d[512..516].copy_from_slice(&[0x1f, 0x2f, 0x34, 0x56]);
        let mut out = [0; 4];
        View(&d).sprites(&mut out, 4, 1);
        assert_eq!(out, [1, 2, 3, 5]);
        wr(&mut d, V + 0x202, 16);
        View(&d).sprites(&mut out, 4, 1);
        assert_eq!(out, [0, 0, 4, 6]);
        wr(&mut d, 4, 0x1080);
        wr(&mut d, 0, 0x12);
        View(&d).sprites(&mut out, 4, 1);
        assert_eq!(out, [6, 4, 15, 15]);
        wr(&mut d, 0, 1);
        wr(&mut d, 20, 7);
        let mut full = [0; 8];
        View(&d).sprites(&mut full, 8, 1);
        assert_eq!(full, [1, 15, 2, 15, 3, 4, 5, 6]);
    }
    #[test]
    fn repeated_marker_is_one_end_code() {
        let mut d = vec![0; VIDEO_BYTES];
        wr(&mut d, 0, 1);
        wr(&mut d, 8, 64);
        wr(&mut d, 10, 0x101);
        wr(&mut d, 20, 15);
        wr(&mut d, 32, 0x8000);
        d[512..516].copy_from_slice(&[0x1f, 0x2f, 0x34, 0x56]);
        let mut out = [0; 16];
        View(&d).sprites(&mut out, 16, 1);
        assert_eq!(out, [1, 1, 0, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        wr(&mut d, 4, 128);
        View(&d).sprites(&mut out, 16, 1);
        assert_eq!(out[2], 15);
        assert_eq!(out[15], 6);
    }
    #[test]
    fn neutral_shade_clamp_and_shadow() {
        assert_eq!(gouraud(0x9123, [0x4210; 4], (3, 4), (1, 2)), 0x9123);
        assert_eq!(
            gouraud(0x8019, [0x4210, 0x421f, 0x421f, 0x4210], (5, 5), (4, 10)),
            0x801f
        );
        let mut d = vec![0; VIDEO_BYTES];
        for (r, v) in [(0, 4), (6, 0xffff), (32, 4), (36, 1), (64, 0x8000)] {
            wr(&mut d, r, v)
        }
        let mut out = [0; 2];
        View(&d).sprites(&mut out, 2, 1);
        assert_eq!(out, [0xbdef, 0]);
    }
}

#[test]
fn fields_preserve_opposite_parity_only_when_adjacent() {
    let mut fields = Fields::default();
    let mut data = vec![0; VIDEO_BYTES];
    let mut buf = vec![1; 448];
    data[V + 0x203] = 8;
    fields.update(&View(&data), &mut buf, 1, 448);
    data[V + 0x203] = 12;
    data[V + 0x3f3] = 1;
    buf.fill(2);
    fields.update(&View(&data), &mut buf, 1, 448);
    assert_eq!(buf[..4], [1, 2, 1, 2]);
    data[V + 0x203] = 8;
    data[V + 0x3f3] = 2;
    data[V + 0x3f9] = 1;
    buf.fill(7);
    fields.update(&View(&data), &mut buf, 1, 448);
    assert_eq!(buf[..4], [7; 4]);
    data[V + 0x3f9] = 0;
    data[V + 0x203] = 12;
    data[V + 0x3f3] = 5;
    buf.fill(3);
    fields.update(&View(&data), &mut buf, 1, 448);
    assert_eq!(buf[..4], [3, 3, 3, 3]);
    data[V + 0x203] = 2;
    let mut small = vec![5; 4];
    fields.update(&View(&data), &mut small, 2, 2);
    assert!(fields.held(&View(&data), 2, 2));
    assert!(!fields.held(&View(&data), 4, 1));
    data[V + 0x201] = 1;
    assert!(!fields.held(&View(&data), 2, 2));
    data[V + 0x201] = 0;
    small.fill(6);
    fields.update(&View(&data), &mut small, 2, 2);
    assert_eq!(small, [5; 4]);
    data[V + 0x3f7] = 1;
    assert!(!fields.held(&View(&data), 2, 2));
    small.fill(7);
    fields.update(&View(&data), &mut small, 2, 2);
    assert_eq!(small, [7; 4]);
}

#[test]
fn spans_match_per_dot_rendering() {
    let mut data = vec![0; VIDEO_BYTES];
    let mut seed = 5489u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 16) as u16
    };
    for b in &mut data[BG..V] {
        *b = next() as u8;
    }
    for n in 0..12 {
        let mut reg = |a: usize, v: u16| data[V + a..V + a + 2].copy_from_slice(&v.to_be_bytes());
        reg(0, if n == 11 { 0x80c3 } else { 0x8000 });
        reg(
            0x20,
            15 | (next() & 0xf00) | if n % 3 == 0 { 16 } else { 0 },
        );
        reg(0x28, ((n % 5) << 4) | (next() & 0x3f0f));
        reg(0x2a, next() & 0x3333);
        reg(0xf8, 0x0503);
        reg(0xfa, 0x0203);
        reg(0xfc, 4);
        for a in (0x30..0x50).step_by(2) {
            reg(a, next())
        }
        for a in (0x70..0x90).step_by(2) {
            reg(a, next() & 255)
        }
        for a in (0xc0..0xd6).step_by(2) {
            reg(a, next() & 0x3ff)
        }
        reg(0xec, if n % 2 == 0 { 0 } else { 0x103 });
        reg(0xb0, n % 4);
        reg(0x200, n % 2);
        data[..2].copy_from_slice(&0x8000u16.to_be_bytes());
        let mut slow = Fields {
            scalar: true,
            ..Default::default()
        };
        let mut a = vec![0; 704 * 512];
        let mut b = a.clone();
        let mut sp = vec![0; a.len()];
        let view = View(&data);
        view.compose(&mut a, &mut sp, &mut slow);
        view.draw(&mut b, &mut sp);
        assert_eq!(
            a.iter().zip(&b).position(|(x, y)| x != y),
            None,
            "scene {n}"
        );
    }
}

#[cfg(all(target_arch = "aarch64", unix))]
pub(crate) fn draw_native(data: &[u8], out: &mut [u32]) -> u32 {
    RASTER.with_borrow_mut(|r| View(data).compose(out, &mut r.sprite, &mut r.fields))
}
