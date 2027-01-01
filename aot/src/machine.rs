use crate::channel::{BUS_READ, BUS_WRITE, DSP_WRITE, POWER, RUNNING};
use crate::{disc::*, emit::*, program::*};
pub const VIDEO: usize = END;
pub const VDP2: usize = VIDEO + 0x100000;
pub const CRAM: usize = VDP2 + 0x80000;
pub const VREG: usize = CRAM + 4096;
const V1REG: usize = VREG + 512;
const LINE_COLORS: usize = V1REG + 512;
pub const SOUND: usize = LINE_COLORS + 256 * 16;
pub(crate) const SCU: usize = SOUND + 0x81000;
const SMPC: usize = SCU + 512;
pub const BUP: usize = SMPC + 256;
const IO: usize = BUP + 65536;
const CD: usize = IO + 1024;
// SH7604 §8.4.8. Each SH-2 exposes its own 4 KiB cache data array.
// This covers direct accesses (including on-chip work RAM in two-way
// mode). Ordinary RAM accesses still bypass tags and cache replacement.
const CACHE: usize = CD + 512;
const TOTAL: usize = CACHE + 2 * 4096;
pub const VIDEO_BYTES: usize = SOUND - VIDEO;
#[derive(Default, Clone)]
#[repr(C)]
pub struct Cpu {
    pub r: [u32; 24],
    pub budget: i32,
    pub asleep: bool,
    pub count: u64,
    // Absolute Wasm memory addresses valid for one slice.
    pub ram_base: u32,
    pub credit: u32,
    pub pages: u32,
    pub records: u32,
    pub fault: u32,
    pub initial: u32,
}
impl Cpu {
    fn fold(&mut self, kind: Spin, len: u32, ram: &[u8], cpu: usize) {
        self.reduce_wait::<false>(kind, len, ram, cpu, &mut 0);
    }

    // WHOLE consumes the entire slice only when the final branch also
    // loops. A failed attempt leaves the CPU untouched. The prefix path
    // keeps the last iteration in generated code, including low RAM bus
    // timing. Always sample the wait condition again after a handoff.
    #[inline]
    fn reduce_wait<const WHOLE: bool>(
        &mut self,
        kind: Spin,
        len: u32,
        ram: &[u8],
        cpu: usize,
        last_read: &mut u32,
    ) -> bool {
        debug_assert!(self.budget > 0);
        let mut laps = (self.budget as u32 - 1) / (len + 1) + u32::from(WHOLE);
        let mut flag = None;
        let mut icf = false;
        let mut sample = |addr: u32, allow_low: bool| {
            if addr == 0xfffffe11 {
                icf = true;
                Some(get(ram, IO + cpu * 512 + 17, 1))
            } else {
                work_ram(addr)
                    .filter(|o| *o >= HIGH || allow_low)
                    .map(|o| get(ram, o, 1))
            }
        };
        match (kind, len) {
            (Spin::Count(reg), 2) => {
                let r = &mut self.r[reg as usize];
                let available = r.wrapping_sub(1);
                if WHOLE && available < laps {
                    return false;
                }
                laps = laps.min(available);
                *r = r.wrapping_sub(laps);
                flag = Some(0);
            }
            (Spin::Poll(d), 3) => {
                let addr = self.r[GBR as usize].wrapping_add(d as u32);
                let Some(o) = work_ram(addr) else {
                    return false;
                };
                if (WHOLE && o < HIGH) || ram[o] >= 128 {
                    return false;
                }
                if WHOLE {
                    self.r[0] = ram[o] as u32
                }
                flag = Some(1);
            }
            (Spin::MaskedPoll { addr, mask }, 4) => {
                let Some(x) = sample(self.r[addr as usize], false) else {
                    return false;
                };
                if x & mask as u32 != 0 {
                    return false;
                }
                if WHOLE {
                    self.r[0] = 0
                }
                flag = Some(1);
            }
            (
                Spin::TestAdd {
                    value,
                    addr,
                    mask,
                    counter,
                    delta,
                },
                4,
            ) => {
                let Some(x) = sample(self.r[addr as usize], !WHOLE) else {
                    return false;
                };
                if x & self.r[mask as usize] != 0 {
                    return false;
                }
                if WHOLE {
                    self.r[value as usize] = x
                }
                let r = &mut self.r[counter as usize];
                *r = r.wrapping_add(laps.wrapping_mul(delta as u32));
                flag = Some(1);
            }
            (Spin::Idle, 2) => (),
            _ => return false,
        }
        if WHOLE {
            if icf {
                *last_read = 0xfffffe11
            }
            if let Some(t) = flag {
                self.r[SR as usize] = (self.r[SR as usize] & !1) | t
            }
        }
        self.count += u64::from(laps * len);
        self.budget -= (laps * (len + 1)) as i32;
        true
    }
    pub fn pc(&self) -> u32 {
        self.r[PC as usize]
    }
}
// A CPU owns the bus until the next scheduler boundary. If a chain of
// translated blocks returns to identical architectural state using only
// reads that are stable throughout a slice, subsequent complete laps have identical effects.
// ENTRY is dispatch scratch, overwritten at every link.
#[derive(Default)]
struct SliceStart {
    regs: [u32; ENTRY as usize],
    credit: i32,
    count: u64,
}
impl SliceStart {
    fn begin(&mut self, c: &Cpu) {
        self.regs.copy_from_slice(&c.r[..ENTRY as usize]);
        self.credit = c.budget;
        self.count = c.count;
    }
    #[inline]
    fn cancel(&mut self) {
        self.credit = 0;
    }
    #[inline]
    fn repeat(&mut self, c: &mut Cpu) {
        if self.credit <= c.budget || self.regs[PC as usize] != c.pc() {
            return;
        }
        let cycles = self.credit - c.budget;
        self.cancel();
        // Leave the last block (and any overrun) to the normal dispatcher.
        // Check whole registers. A bytewise Wasm memcmp is expensive here,
        // particularly when most of the registers match on every lap.
        if cycles < c.budget && (0..PC as usize).all(|i| self.regs[i] == c.r[i]) {
            let laps = (c.budget - 1) / cycles;
            c.budget -= laps * cycles;
            c.count += laps as u64 * (c.count - self.count);
        }
    }
}

#[inline]
fn work_ram(a: u32) -> Option<usize> {
    if a >= 0x4000_0000 {
        return None;
    }
    let x = a as usize & 0x7ff_ffff;
    match x {
        0x6000000..=0x7ffffff => Some(HIGH + (x & 0xfffff)),
        0x200000..=0x2fffff => Some(LOW + (x & 0xfffff)),
        _ => None,
    }
}

// Timing tags only. The SH-2s share the data in RAM, but each pays
// separately to refill a 16-byte line from the 16-bit low work RAM bus.
// Instruction fetches and high work RAM contention are not modeled here.
struct LowRamTiming([[u16; 4]; 64]);
impl LowRamTiming {
    fn read(&mut self, addr: u32, size: u32, ccr: u8) -> i32 {
        if addr & 0x2000_0000 != 0 || ccr & 1 == 0 {
            return if size == 4 { 14 } else { 7 };
        }
        let ways = if ccr & 8 == 0 { 4 } else { 2 };
        let tags = &mut self.0[(addr as usize >> 4) & 63][..ways];
        let tag = (addr >> 10) as u16;
        if tags[0] == tag {
            return 0;
        }
        if let Some(index) = tags.iter().position(|&x| x == tag) {
            tags[..=index].rotate_right(1);
            return 0;
        }
        if ccr & 4 == 0 {
            tags.rotate_right(1);
            tags[0] = tag;
        }
        56
    }
}

pub struct Machine {
    pub port: crate::channel::Port,
    low_timing: [LowRamTiming; 2],
    start: SliceStart,
    line_credit: i32,
    pub dsp: crate::dsp::Dsp,
    pub revision: u32,
    pub slot: crate::cartridge::Slot,
    pub dirty_bg: u32,
    pub audio: crate::sound::Audio,
    pub driver: usize,
    pub sound: bool,
    pub fault68: u32,
    pub watch: u32,
    pub done: [u32; 3],
    pub draw_wait: u32,
    plots: PlotBuffers,
    pub dma: bool,
    pub nmi: bool,
    pub irq: u32,
    pub boot: Option<Image>,
    pub disc: Disc,
    pub p: Program,
    pub ram: Vec<u8>,
    pub cpus: [Cpu; 3],
    pub active: usize,
    pub slave: bool,
    pub error: u32,
    pub line: u32,
    pub field: u32,
    pub pad: u32,
    pub second_pad: bool,
    pub last_read: u32,
    pub last_write: u32,
    pub last_cmd: u32,
    pub cmds: u32,
    pub output: Vec<u8>,
    pub drive: crate::cd::Drive,
    pub trace: [u32; 128],
    pub ti: usize,
    pub tracing: bool,
}
// A manual plot can be followed immediately by another command list.
// Preserve the source for the most recent completed plot until the game
// asks to display it. Neither copy is mapped into guest address space.
struct PlotBuffers {
    pending: Vec<u8>,
    shown: Vec<u8>,
    // Writes to live VRAM and changes to the displayed list have
    // independent lifetimes. Publication can miss several VBlanks.
    writes: u32,
    ready: u32,
}
impl Default for PlotBuffers {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            shown: Vec::new(),
            writes: u32::MAX,
            ready: u32::MAX,
        }
    }
}
// Adjacent 16 KiB pages use one memcpy or GPU upload.
pub(crate) fn page_runs(mut pages: u32, mut copy: impl FnMut(std::ops::Range<usize>)) {
    while pages != 0 {
        let first = pages.trailing_zeros();
        let end = first + (pages >> first).trailing_ones();
        copy((first as usize) << 14..(end as usize) << 14);
        if end == 32 {
            break;
        }
        pages &= u32::MAX << end;
    }
}
impl PlotBuffers {
    fn automatic(&mut self, source: &[u8]) {
        if self.shown.is_empty() {
            self.shown.resize(VIDEO_BYTES, 0);
            self.writes = u32::MAX;
        }
        self.ready |= self.writes;
        page_runs(std::mem::take(&mut self.writes), |span| {
            self.shown[span.clone()].copy_from_slice(&source[span]);
        });
    }
    fn take_dirty(&mut self) -> u32 {
        if self.shown.is_empty() {
            self.ready |= std::mem::take(&mut self.writes);
        }
        std::mem::take(&mut self.ready)
    }
    fn clear(&mut self) {
        self.pending.clear();
        self.shown.clear();
        self.ready = u32::MAX;
    }
    fn plot(&mut self, source: &[u8]) {
        self.pending.resize(VIDEO_BYTES, 0);
        self.pending[..0x80000].copy_from_slice(&source[..0x80000]);
    }
    fn exchange(&mut self) {
        self.ready = u32::MAX;
        if !self.pending.is_empty() {
            std::mem::swap(&mut self.pending, &mut self.shown);
            self.pending.clear();
        } else {
            self.shown.clear();
        }
    }
}
// A map resource may contain its own SH-2 module. The directory stores
// big-endian byte offsets and lengths, including unaligned file sections.
// Admit the code section only when both entry pointers target work RAM
// and it contains multiple routine boundaries.
fn map_section(header: &[u8], size: u32) -> Option<(u32, u32)> {
    let dir = header.get(..80)?;
    let start = be(&dir[72..]);
    let len = be(&dir[76..]);
    (start >= 512
        && start & 1 == 0
        && (64..=16384).contains(&len)
        && start.checked_add(len)? <= size)
        .then_some((start, len))
}
fn executable_section(data: &[u8]) -> bool {
    if data.len() < 64 {
        return false;
    }
    let entry =
        |p: usize| code(be(&data[p..])).is_some_and(|pc| (LOW..END).contains(&pc) && pc & 1 == 0);
    entry(0)
        && entry(4)
        && data
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|w| matches!(u16::from_be_bytes(**w), 0x4f22 | 0x2fe6 | 0xb))
            .take(3)
            .count()
            == 3
}
#[test]
fn map_section_rejects_short_overflow_and_non_code() {
    let mut header = [0; 80];
    header[72..76].copy_from_slice(&2012u32.to_be_bytes());
    header[76..].copy_from_slice(&128u32.to_be_bytes());
    assert_eq!(map_section(&header, 2140), Some((2012, 128)));
    assert_eq!(map_section(&header, 2139), None);
    header[72..76].copy_from_slice(&0xfffffff0u32.to_be_bytes());
    assert_eq!(map_section(&header, u32::MAX), None);
    assert!(!executable_section(&header));
    header[..8].copy_from_slice(&[6, 0, 0, 10, 6, 0, 0, 12]);
    header[10..16].copy_from_slice(&[0x4f, 0x22, 0x2f, 0xe6, 0, 11]);
    assert!(executable_section(&header));
}

impl Machine {
    pub fn take_plot_dirty(&mut self) -> u32 {
        self.plots.take_dirty()
    }
    pub fn plot_ptr(&self) -> *const u8 {
        if self.plots.shown.is_empty() {
            self.ram[VIDEO..].as_ptr()
        } else {
            self.plots.shown.as_ptr()
        }
    }
    // Native buffers can be filled directly from the completed draw list
    // and live framebuffer, backgrounds and registers. Avoid staging the
    // latter in the Wasm-compatible contiguous view first.
    #[cfg(all(target_arch = "aarch64", unix))]
    pub(crate) fn copy_video(&self, out: &mut [u8]) {
        let live = &self.ram[VIDEO..VIDEO + VIDEO_BYTES];
        if self.plots.shown.is_empty() {
            out.copy_from_slice(live);
            return;
        }
        let (list, rest) = out.split_at_mut(0x80000);
        list.copy_from_slice(&self.plots.shown[..0x80000]);
        rest.copy_from_slice(&live[0x80000..]);
    }
    #[cfg(all(target_arch = "aarch64", unix))]
    pub(crate) fn publish(&self, out: &mut [u8], plot: u32, bg: u32) {
        let live = &self.ram[VIDEO..VIDEO + VIDEO_BYTES];
        let shown = if self.plots.shown.is_empty() {
            live
        } else {
            &self.plots.shown
        };
        page_runs(plot, |span| out[span.clone()].copy_from_slice(&shown[span]));
        page_runs(bg, |span| {
            let dst = 0x100000 + span.start..0x100000 + span.end;
            out[dst.clone()].copy_from_slice(&live[dst]);
        });
        // Palette, registers and per-line colors always travel together.
        out[0x180000..].copy_from_slice(&live[0x180000..]);
        out[0x1813f9] = 1;
    }
    pub fn video_ptr(&mut self) -> *const u8 {
        if self.plots.shown.is_empty() {
            return self.ram[VIDEO..].as_ptr();
        }
        let frame = &mut self.plots.shown;
        frame[0x80000..].copy_from_slice(&self.ram[VIDEO + 0x80000..VIDEO + VIDEO_BYTES]);
        frame.as_ptr()
    }
}
#[inline(always)]
fn get(b: &[u8], i: usize, s: u32) -> u32 {
    match s {
        1 => b[i] as i8 as u32,
        2 => i16::from_be_bytes([b[i], b[i + 1]]) as u32,
        _ => be(&b[i..]),
    }
}
#[inline(always)]
fn set(b: &mut [u8], i: usize, v: u32, s: u32) {
    match s {
        1 => b[i] = v as u8,
        2 => b[i..i + 2].copy_from_slice(&(v as u16).to_be_bytes()),
        4 => b[i..i + 4].copy_from_slice(&v.to_be_bytes()),
        _ => b[i..i + s as usize].copy_from_slice(&v.to_be_bytes()[4 - s as usize..]),
    }
}
// PRS has no magic number. Alongside the common vector-table layout,
// inspect a bounded expansion for a cluster of SH-2 function boundaries.
// Require both prologues and returns to reject compressed graphics.
fn prs_code_probe(bytes: &[u8], declared: bool) -> Option<Vec<u8>> {
    let vector_header = bytes.len() >= 3 && bytes[0] & 15 == 15 && bytes[1] == 6 && bytes[2] < 16;
    let probe = prs(bytes, 1024)?;
    if probe.len() < 1024 {
        return None;
    }
    if declared || vector_header {
        return Some(probe);
    }
    let mut setup = 0;
    let mut returns = 0;
    for pair in probe.as_chunks::<2>().0 {
        match u16::from_be_bytes(*pair) {
            0x4f22 | 0x4f26 | 0x2fe6 | 0x6ef3 | 0x2f86 | 0x6ef6 => setup += 1,
            0x000b => returns += 1,
            _ => (),
        }
    }
    if setup >= 5 && returns >= 2 {
        return Some(probe);
    }
    None
}

#[test]
fn compressed_code_without_vector_header() {
    // Literal groups followed by a PRS terminator.
    let literal = |group: [u8; 8]| {
        let mut bytes = vec![];
        for _ in 0..128 {
            bytes.push(255);
            bytes.extend(group);
        }
        bytes.extend([2, 0, 0]);
        bytes
    };
    assert!(prs_code_probe(&literal([0x4f, 0x22, 0x4f, 0x26, 0, 11, 0, 9]), false).is_some());
    assert!(prs_code_probe(&literal([0, 11, 0, 11, 0, 11, 0, 11]), false).is_none());
}
/// Loader output is considered for linking only during an isolated, input-free
/// boot pass. Never map an unknown instruction in the running player.
#[derive(Default)]
pub struct BootUnits {
    code: Vec<Vec<u8>>,
    drivers: Vec<Vec<u8>>,
    dsp: Vec<crate::dsp::Image>,
    effects: Vec<Vec<u8>>,
}
impl BootUnits {
    fn code_segment(region: &[u8], pc: usize) -> Option<Vec<u8>> {
        // Require a page with several plausible SH-2 routines. Do not accept
        // short patches or a single unknown branch as an executable module.
        let page = pc & !4095;
        let header = region.get(page..page + 4096)?;
        let score = header
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_be_bytes)
            .filter(|n| matches!(n, 0x4f22 | 0x4f26 | 0x2fe6 | 0x000b))
            .count();
        if score < 6 || pc & 1 != 0 {
            return None;
        }
        let mut start = page;
        while start > (page & !65535) && region[start - 4096..start].iter().any(|&v| v != 0) {
            start -= 4096
        }
        let mut end = page + 4096;
        while end < region.len().min(start + 0x60000)
            && region[end..end + 4096].iter().any(|&v| v != 0)
        {
            end += 4096
        }
        Some(region[start..end].to_vec())
    }
    pub fn collect_effects(&mut self, m: &Machine) -> usize {
        let fx = crate::fx::image(&m.ram);
        if m.boot.is_none()
            && self.effects.len() < 6
            && fx.as_chunks::<8>().0.iter().any(|step| step[4] & 16 != 0)
            && !self.effects.iter().any(|p| p == fx)
        {
            self.effects.push(fx.to_vec());
            if self.effects.len() == 1 && crate::fx::has_external_input(fx) {
                for bank in crate::fx::packed_banks(&m.ram[SOUND..SOUND + 65536], fx) {
                    if self.effects.len() < 6 && !self.effects.contains(&bank) {
                        self.effects.push(bank);
                    }
                }
            }
        }
        self.effects.len()
    }
    pub fn collect(&mut self, m: &Machine) -> bool {
        let mut changed = self.collect_sh2(m);
        self.collect_effects(m);
        changed |= self.effects.iter().any(|v| {
            !m.p.effects
                .iter()
                .any(|old| crate::fx::same_pipeline(v, old))
        });
        for image in &m.dsp.unknown {
            if self.dsp.len() < 8 && !self.dsp.contains(image) {
                self.dsp.push(*image);
                changed = true;
            }
        }
        if m.boot.is_none() && m.fault68 == 1 && self.drivers.len() < 2 {
            let sound = &m.ram[SOUND..SOUND + 0x10000];
            let pc = be(&sound[4..]) as usize;
            if (0x100..0xfff0).contains(&pc)
                && pc & 1 == 0
                && (1024..=0x80000).contains(&be(sound))
                && (pc >= 0x1000 || changed)
                && !self
                    .drivers
                    .iter()
                    .any(|d| d[pc..pc + 16] == sound[pc..pc + 16] && d[4..8] == sound[4..8])
            {
                self.drivers.push(sound.to_vec());
                changed = true;
            }
        }
        changed
    }
    fn collect_sh2(&mut self, m: &Machine) -> bool {
        if m.error != 2 || m.active > 1 || m.boot.is_some() || self.code.len() >= 3 {
            return false;
        }
        let Some(pos) = code(m.cpus[m.active].pc()) else {
            return false;
        };
        if !(LOW..END).contains(&pos) {
            return false;
        }
        let base = if pos >= HIGH { HIGH } else { LOW };
        let Some(unit) = Self::code_segment(&m.ram[base..base + 0x100000], pos - base) else {
            return false;
        };
        if self.code.contains(&unit) {
            return false;
        }
        self.code.push(unit);
        true
    }
}

impl Machine {
    pub fn new(disc: Disc, bios: &[u8], mode: u32) -> Result<Self, &'static str> {
        Self::with_units(disc, bios, mode, &BootUnits::default())
    }
    pub fn with_units(
        mut disc: Disc,
        bios: &[u8],
        mode: u32,
        units: &BootUnits,
    ) -> Result<Self, &'static str> {
        let reset = mode != 0;
        let img = disc.boot()?;
        let total = img
            .files
            .iter()
            .map(|f| f.1.saturating_add(f.2.div_ceil(2048)))
            .max()
            .unwrap_or(0)
            .min(450000);
        let base = code(img.load)
            .filter(|a| *a >= LOW && a + img.main.len() <= END)
            .ok_or("load")?;
        if (!bios.is_empty() && bios.len() != 524288) || (reset && bios.is_empty()) {
            return Err("BIOS");
        }
        let mut ram = vec![0; TOTAL + 8];
        ram[..bios.len()].copy_from_slice(bios);
        let resident = if bios.len() == 524288 {
            &bios[0x600..0x1800]
        } else {
            &[]
        };
        let mut drivers = vec![];
        for (name, at, n) in &img.files {
            let name = name.to_ascii_uppercase();
            if !(512..=131072).contains(n)
                || !["SOUND", "SDDR", "SND", "DRV", "68K", ".TSK", ".M68"]
                    .iter()
                    .any(|s| name.contains(s))
            {
                continue;
            }
            if let Ok(bytes) = disc.region(*at, *n) {
                let sp = be(&bytes);
                let pc = be(&bytes[4..]);
                if (4096..=0x80000).contains(&sp) && pc >= 0x100 && pc < *n && pc & 1 == 0 {
                    drivers.push(bytes);
                    break;
                }
            }
        }
        // Large resource archives may hold a sector-aligned 68k program.
        // Inspect a bounded prefix for a plausible stack, reset and exception table.
        if drivers.is_empty() {
            for (_, at, _) in img
                .files
                .iter()
                .filter(|(name, _, n)| *n > 1048576 && name.to_ascii_uppercase().ends_with(".DAT"))
                .take(4)
            {
                if let Ok(prefix) = disc.region(*at, 1024 * 1024) {
                    if let Some(data) =
                        prefix
                            .as_chunks::<2048>()
                            .0
                            .iter()
                            .enumerate()
                            .find_map(|(i, sector)| {
                                let sp = be(sector);
                                let pc = be(&sector[4..]) as usize;
                                let bytes = &prefix[i * 2048..];
                                if (4096..=65536).contains(&sp)
                                    && sp & 1 == 0
                                    && (256..32768).contains(&pc)
                                    && pc & 1 == 0
                                    && (2..8).all(|j| (256..32768).contains(&be(&bytes[j * 4..])))
                                    && bytes.get(pc..pc + 4) == Some(&[0x46, 0xfc, 0x27, 0])
                                {
                                    Some(&bytes[..bytes.len().min(sp as usize)])
                                } else {
                                    None
                                }
                            })
                    {
                        drivers.push(data.to_vec());
                    }
                }
                if !drivers.is_empty() {
                    break;
                }
            }
        }
        let mut parts = vec![
            (BIOS, bios),
            (HIGH, resident),
            (HIGH + 0x2000, &img.ip),
            (base, &img.main),
        ];
        let mut unpacked = vec![];
        for off in (0..bios.len()).step_by(16) {
            if bios[off..].starts_with(&[16, 1]) {
                if let Some(v) = unpack(&bios[off..]) {
                    if v.len() >= 256 && unpacked.len() < 8 {
                        unpacked.push(v)
                    }
                }
            }
        }
        // Rank possible overlay files by SH-2 prologues, returns and delay slots.
        let mut candidates = vec![];
        // Some archives store independent, sector-aligned modules prefixed by
        // an 8.3 name. Admit only slices with a plausible SH-2 entry sequence.
        let mut archives = img
            .files
            .iter()
            .filter(|(name, _, n)| *n > 1048576 && name.to_ascii_uppercase().ends_with(".BIN"))
            .collect::<Vec<_>>();
        archives.sort_by_key(|f| f.1);
        for (_, at, n) in archives.into_iter().take(8) {
            let mut previous: Option<usize> = None;
            let mut scanned = 0;
            for i in (0..(*n / 2048).min(4096)).step_by(512) {
                let size = (*n - i * 2048).min(1048576);
                let Some(lba) = at.checked_add(i) else { break };
                let Ok(data) = disc.region(lba, size) else {
                    break;
                };
                for (j, sector) in data.as_chunks::<2048>().0.iter().enumerate() {
                    if !sector[..12]
                        .windows(4)
                        .any(|s| s == b".BIN" || s == b".PRG" || s == b".OVL")
                    {
                        continue;
                    }
                    if !sector[12..76].as_chunks::<2>().0.iter().any(|s| {
                        matches!(
                            u16::from_be_bytes([s[0], s[1]]),
                            0x4f22 | 0x2fe6 | 0x402b | 0x2f86
                        )
                    }) {
                        continue;
                    }
                    let delta = i + j as u32;
                    let Some(start) = at.checked_add(delta) else {
                        continue;
                    };
                    if let Some(index) = previous {
                        let (_, base, len, _): &mut (usize, u32, u32, bool) =
                            &mut candidates[index];
                        *len = (*len).min((start - *base) * 2048);
                    }
                    previous = Some(candidates.len());
                    candidates.push((4800, start, (*n - delta * 2048).min(131072), false));
                    scanned += 1
                }
                if scanned >= 24 || i == 0 && scanned == 0 {
                    break;
                }
            }
        }
        for (name, at, n) in img
            .files
            .iter()
            .skip(1)
            .filter(|(name, _, n)| {
                let name = name.to_ascii_uppercase();
                (64..=0x100000).contains(n)
                    && [
                        ".SUB", ".OBJ", ".BIN", ".PRG", ".EXE", ".OVL", ".O", ".ABS", ".X", ".DAT",
                        ".PRS",
                    ]
                    .iter()
                    .any(|e| name.ends_with(e))
            })
            .take(1536)
        {
            if let Ok(head) = disc.region(*at, (*n).min(2048)) {
                let packed = prs_code_probe(&head, name.to_ascii_uppercase().ends_with(".PRS"));
                let head = packed.as_deref().unwrap_or(&head);
                let score = head
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|x| u16::from_be_bytes([x[0], x[1]]))
                    .map(|op| match op {
                        0x4f22 | 0x4f26 | 0x2fe6 | 0x6ef3 | 0x2f86 | 0x6ef6 => 5,
                        0x000b | 0x0009 => 1,
                        _ => 0,
                    })
                    .sum::<usize>();
                let jump = head.starts_with(&[0xd0, 1, 0x40, 0x2b])
                    || head.starts_with(&[0x2f, 0x86, 0x2f]);
                let vectors = head
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .take(16)
                    .filter(|s| s[0] == 6 && s[1] < 16 && s[3] & 1 == 0)
                    .count();
                let table = head.starts_with(&[0xd0, 1, 0x40, 0x2b, 0, 9]);
                let score = score
                    + if jump { 350 } else { 0 }
                    + if *n < 65536 && score > 20 { 180 } else { 0 }
                    + if table && *n < 65536 { 1800 } else { 0 }
                    + if vectors >= 3 { 1000 } else { 0 };

                if score >= 44 || name.to_ascii_uppercase().ends_with(".SUB") {
                    let rank = if table {
                        5000 + if *n <= 40960 { 1000 } else { 0 }
                    } else {
                        score
                    };
                    candidates.push((rank, *at, *n, packed.is_some()))
                }
            }
        }
        candidates.sort_by_key(|v| std::cmp::Reverse(v.0));
        let mut budget = 3 * 1024 * 1024;
        for (_, at, n, packed) in candidates {
            if n > budget {
                continue;
            }
            if let Ok(bytes) = disc.region(at, n) {
                let bytes = if packed {
                    let Some(raw) = prs(&bytes, 1048576) else {
                        continue;
                    };
                    raw
                } else {
                    bytes
                };
                if bytes.len() > budget as usize || unpacked.contains(&bytes) {
                    continue;
                }
                budget -= bytes.len() as u32;
                unpacked.push(bytes)
            }
        }
        let mut map_budget = 1024 * 1024;
        for (_, at, n) in img
            .files
            .iter()
            .filter(|(name, _, n)| *n >= 512 && name.to_ascii_uppercase().ends_with(".MDT"))
            .take(512)
        {
            let Ok(header) = disc.region(*at, 80) else {
                continue;
            };
            let Some((offset, len)) = map_section(&header, *n) else {
                continue;
            };
            if len > map_budget {
                continue;
            }
            map_budget -= len;
            let Some(sector) = at.checked_add(offset / 2048) else {
                continue;
            };
            let skip = offset % 2048;
            let Ok(data) = disc.region(sector, skip + len) else {
                continue;
            };
            let code = &data[skip as usize..];
            if executable_section(code) && !unpacked.iter().any(|v| v == code) {
                unpacked.push(code.to_vec());
            }
        }
        // Locate embedded 68k vector tables within program files too.
        for b in std::iter::once(&img.main).chain(unpacked.iter()) {
            if drivers.len() >= 4 {
                break;
            }
            for (i, first) in b.windows(8).enumerate().step_by(2) {
                if first[..4] != [0, 0, 0xa0, 0] || first[4..] != [0, 0, 0x10, 0] {
                    continue;
                }
                let data = &b[i..b.len().min(i + 32768)];
                if data.len() >= 4200
                    && data[4096..4100] == [0x46, 0xfc, 0x27, 0]
                    && !drivers
                        .iter()
                        .any(|d| d.len() > 4200 && d[4096..4200] == data[4096..4200])
                {
                    drivers.push(data.to_vec());
                    break;
                }
            }
        }
        drivers.splice(0..0, units.drivers.iter().rev().cloned());
        let mut temp = CODE_END;
        for v in unpacked.iter().chain(&units.code) {
            parts.push((temp, v.as_slice()));
            temp += (v.len() + 1) & !1
        }
        let mut banks = vec![];
        for (_, start, n) in img
            .files
            .iter()
            .filter(|(name, _, n)| {
                let name = name.to_ascii_uppercase();
                *n >= 1088
                    && [".CRT", ".EXB", ".DSP"]
                        .iter()
                        .any(|ext| name.ends_with(ext))
            })
            .take(48)
        {
            if let Ok(data) = disc.region(*start, (*n).min(2048)) {
                if let Some(bank) = crate::fx::bank(&data) {
                    if !banks.iter().any(|v: &Vec<u8>| v == bank) {
                        banks.push(bank.to_vec());
                    }
                }
            }
        }
        // Limit additional reads on local media. One extra sector covers
        // a record split across two chunks.
        let mut remaining = 8 * 1024 * 1024;
        for (name, start, len) in &img.files {
            let name = name.to_ascii_uppercase();
            if !name.ends_with(".BIN")
                || !["BGM", "SND", "SOUND"]
                    .iter()
                    .any(|part| name.contains(part))
            {
                continue;
            }
            let span = (*len).min(remaining);
            remaining -= span;
            for off in (0..span).step_by(1 << 20) {
                let Some(lba) = start.checked_add(off / 2048) else {
                    break;
                };
                let Ok(data) = disc.region(lba, (span - off).min((1 << 20) + 2048)) else {
                    break;
                };
                crate::fx::embedded_banks(&data, &mut banks);
            }
        }
        let effects = crate::fx::with_banks(&units.effects, banks);
        let p = Program::new(&parts, drivers, &units.dsp, &effects);
        let mut cpus = std::array::from_fn(|_| Cpu::default());
        let r = &mut cpus[0].r;
        r[SR as usize] = 0xf0;
        if reset {
            r[PC as usize] = be(bios);
            r[15] = be(&bios[4..]);
        } else {
            ram[HIGH + 0x2000..HIGH + 0x2000 + img.ip.len()].copy_from_slice(&img.ip);
            ram[base..base + img.main.len()].copy_from_slice(&img.main);
            r[PC as usize] = if img.ip.len() > 0xe21 && img.ip[0xe00..0xe20].iter().all(|x| *x == 0)
            {
                0x06002e20
            } else {
                0x06002e00
            };
            r[15] = be(&img.ip[232..]);
            if r[15] == 0 {
                r[15] = 0x6002000
            }
            r[VBR as usize] = 0x6000000;
            set(&mut ram, VREG, 0x8000, 2);
            set(&mut ram, SCU + 0xa0, 0xbfff, 4);
        }
        for i in (BUP..BUP + 65536).step_by(2) {
            ram[i] = 255
        }
        for (i, &x) in b"BackUpRam Format".iter().cycle().take(64).enumerate() {
            ram[BUP + i * 2 + 1] = x
        }
        ram[SMPC + 0x75] = 1;
        ram[SMPC + 0x21] = 0x80;
        ram[SMPC + 0x7d] = 0x10;
        for (i, v) in [0xffff, 0xffff, 0, 0].iter().enumerate() {
            set(&mut ram, CD + 8 + 4 * i, *v, 2)
        }
        for (i, v) in [0x0043, 0x4442, 0x4c4f, 0x434b].iter().enumerate() {
            set(&mut ram, CD + 0x18 + 4 * i, *v, 2)
        }
        let mut drive = crate::cd::Drive::new(total);
        drive.set_tracks(std::mem::take(&mut disc.tracks));
        Ok(Self::assemble(
            disc,
            drive,
            ram,
            p,
            cpus,
            if mode == 1 { Some(img) } else { None },
        ))
    }
    pub(crate) fn sound_unit(blocks: usize) -> Self {
        let mut m = Self::assemble(
            Disc::disconnected(),
            Default::default(),
            vec![0; TOTAL + 8],
            Program::default(),
            Default::default(),
            None,
        );
        m.port.worker = true;
        m.port.blocks = blocks;
        m
    }
    fn assemble(
        disc: Disc,
        drive: crate::cd::Drive,
        ram: Vec<u8>,
        p: Program,
        cpus: [Cpu; 3],
        boot: Option<Image>,
    ) -> Self {
        Self {
            port: Default::default(),
            dsp: Default::default(),
            revision: 0,
            slot: Default::default(),
            start: SliceStart::default(),
            low_timing: std::array::from_fn(|_| LowRamTiming([[0; 4]; 64])),
            line_credit: 0,
            dirty_bg: u32::MAX,
            driver: 0,
            done: [0; 3],
            audio: Default::default(),
            sound: false,
            fault68: 0,
            watch: 0,
            draw_wait: 0,
            plots: PlotBuffers::default(),
            dma: false,
            nmi: false,
            irq: 0,
            boot,
            disc,
            p,
            ram,
            cpus,
            active: 0,
            slave: false,
            error: 0,
            field: 0,
            line: 0,
            pad: 0,
            second_pad: false,
            last_read: 0,
            last_write: 0,
            last_cmd: 0,
            cmds: 0,
            output: vec![],
            drive,
            trace: [0; 128],
            ti: 0,
            tracing: false,
        }
    }
    pub fn grant_slice(&mut self, budget: i32, line: u32) {
        // Both SH-2s share the same scanline. The scheduler grants either
        // one long slice or a series of short, interleaved pairs.
        if self.active == 0 {
            if line < 263 {
                self.line_credit = 0;
            }
            self.line_credit += budget;
        }
        let cpu = &mut self.cpus[self.active];
        cpu.budget = budget + cpu.budget.min(0);
        self.begin_slice();
    }
    fn line_cycle(&self) -> u32 {
        (self.line_credit - self.cpus[self.active].budget).clamp(0, 1699) as u32
    }
    fn begin_slice(&mut self) {
        let track = self.active < 2 && !self.tracing && self.watch == 0 && self.boot.is_none();
        let cpu = &mut self.cpus[self.active];
        // The Wasm guards use 32-bit addresses into fixed allocations.
        // Native blocks receive the machine directly from orbit_slice.
        #[cfg(target_arch = "wasm32")]
        {
            let base = if self.active == 2 { SOUND } else { HIGH };
            cpu.ram_base = self.ram.as_mut_ptr().wrapping_add(base) as u32;
            if track {
                cpu.pages = self.p.validated.as_mut_ptr().wrapping_add(HIGH / 256) as u32;
                cpu.records = self.p.entries.as_ptr().wrapping_add(HIGH / 2) as u32;
                cpu.credit = std::ptr::addr_of_mut!(self.start.credit) as u32;
                cpu.fault = std::ptr::addr_of!(self.error) as u32;
                cpu.initial = cpu.pc();
            } else {
                cpu.pages = 0;
            }
        }
        if track {
            self.start.begin(cpu);
        } else {
            self.start.cancel();
        }
    }
    fn offset(&self, a: u32) -> Option<usize> {
        if self.active < 2 && (0xc0000000..0xc0001000).contains(&a) {
            return Some(CACHE + self.active * 4096 + (a as usize & 4095));
        }
        if (0x40000000..0xfffffe00).contains(&a) {
            return None;
        }
        if a >= 0xfffffe00 {
            return Some(IO + self.active * 512 + (a as usize & 511));
        }
        let x = a as usize & 0x7ffffff;
        Some(match x {
            0x100000..=0x17ffff => SMPC + (x & 127),
            0x180000..=0x1fffff => BUP + (x & 65535),
            0x5800000..=0x58fffff => CD + (x & 255),
            0x5a00000..=0x5afffff => SOUND + (x & 0x7ffff),
            0x5b00000..=0x5bfffff => SOUND + 0x80000 + (x & 0xfff),
            0x5c00000..=0x5c7ffff => VIDEO + (x & 0x7ffff),
            0x5c80000..=0x5cfffff => VIDEO + 0x80000 + (x & 0x3ffff),
            0x5d00000..=0x5dfffff => V1REG + (x & 31),
            0x5e00000..=0x5efffff => VDP2 + (x & 0x7ffff),
            0x5f00000..=0x5f7ffff => CRAM + (x & 4095),
            0x5f80000..=0x5fdffff => VREG + (x & 511),
            0x5fe0000..=0x5feffff => SCU + (x & 255),
            _ => return code(a),
        })
    }
    fn visible(&self) -> u32 {
        [224, 240, 256, 224][self.ram[VREG + 1] as usize >> 4 & 3]
    }
    #[inline(always)]
    pub fn read(&mut self, a: u32, s: u32) -> u32 {
        if let Some(o) = work_ram(a) {
            if o < HIGH && self.active < 2 && !self.dma {
                let ccr = self.ram[IO + self.active * 512 + 0x92];
                self.cpus[self.active].budget -= self.low_timing[self.active].read(a, s, ccr);
            }
            return get(&self.ram, o, s);
        }
        self.bus_read(a, s)
    }
    fn bus_read(&mut self, a: u32, s: u32) -> u32 {
        // The input-capture flag can be set by the other SH-2 between
        // slices. The free-running counter itself must still be sampled.
        if a != 0xfffffe11 || s != 1 {
            self.start.cancel();
        }
        let Some(o) = self.offset(a) else {
            let physical = a & 0x7ff_ffff;
            if a < 0x4000_0000 && (0x0200_0000..0x0500_0000).contains(&physical) {
                return self.slot.read(physical, s);
            }
            return 0xffffffff;
        };
        if o >= CACHE {
            if (a & 4095) + s > 4096 {
                return u32::MAX;
            }
            return get(&self.ram, o, s);
        }
        if self.port.width != 0 {
            if (SOUND..SCU).contains(&o) {
                if self.active < 2 && !self.dma {
                    self.cpus[self.active].budget -= if s == 4 { 48 } else { 24 };
                }
                if self.active != 3 {
                    self.last_read = a;
                }
                return self.sound_access(BUS_READ, o - SOUND, s, 0);
            }
            if (SCU + 0xa1..SCU + 0xa8).contains(&o) {
                self.sound_status()
            }
        }
        if self.active == 3 {
            if o == CD || o == CD + 128 {
                return self.drive.data(s);
            }
            return get(&self.ram, o, s);
        }
        // The B-bus fetches at most 16 bits per SCSP transfer. A polling
        // loop must spend this time while the sound processor keeps running.
        if self.active < 2 && !self.dma && (SOUND..SCU).contains(&o) {
            self.cpus[self.active].budget -= if s == 4 { 48 } else { 24 };
        }
        if s == 4 {
            if o == SCU + 128 {
                return self.dsp.status();
            }
            if o == SCU + 140 {
                return *self.dsp.data();
            }
        }
        if a == 0xfffffe04 {
            return 0x84;
        }
        if a == 0xfffffe12 {
            // Reading FRCH also latches FRCL across a scheduler boundary.
            let div = [8, 32, 128, 1][self.ram[IO + self.active * 512 + 0x16] as usize & 3];
            let ticks = ((self.field as u64 * 263 + self.line as u64) * 1700
                + u64::from(self.line_cycle()))
                / div;
            set(&mut self.ram, o - (a as usize & 1), ticks as u32, 2);
        }
        if o >= VREG {
            self.last_read = a
        }
        if (CD..CD + 256).contains(&o) {
            match o - CD {
                0 | 0x80 => return self.drive.data(s),
                8 => return self.drive.hirq as i16 as u32,
                0x18 | 0x1c | 0x20 | 0x24 => {
                    return self.drive.regs[(o - CD - 24) / 4] as i16 as u32
                }
                _ => (),
            }
        }
        match o {
            x if x & !1 == VREG + 4 => {
                let v = if self.line >= self.visible() { 8 } else { 0 }
                    | ((self.field & 1) << 1)
                    | if self.line_cycle() > 1400 { 4 } else { 0 };
                set(&mut self.ram, o & !1, v, 2)
            }
            x if x & !1 == VREG + 10 => set(&mut self.ram, o & !1, self.line, 2),
            x if x == VREG + 8 => set(
                &mut self.ram,
                o,
                (self.cpus[self.active].budget as u32) & 0x3ff,
                2,
            ),
            x if x & !1 == V1REG + 16 => set(&mut self.ram, o & !1, 3, 2),
            _ => (),
        }
        get(&self.ram, o, s)
    }
    #[inline(always)]
    pub fn write(&mut self, a: u32, v: u32, s: u32) {
        self.start.cancel();
        if let Some(o) = work_ram(a) {
            self.p.invalidate(o, s as usize);
            if self.watch == 0 && o + s as usize <= END {
                set(&mut self.ram, o, v, s);
                return;
            }
        }
        self.bus_write(a, v, s)
    }
    fn bus_write(&mut self, a: u32, v: u32, s: u32) {
        match a & 0x7ffffff {
            0x1000000..=0x17fffff => {
                self.ram[IO + 512 + 17] |= 128;
                let tick = get(&self.ram, IO + 512 + 18, 2);
                set(&mut self.ram, IO + 512 + 24, tick, 2);
                return;
            }
            0x1800000..=0x1ffffff => {
                self.ram[IO + 17] |= 128;
                let tick = get(&self.ram, IO + 18, 2);
                set(&mut self.ram, IO + 24, tick, 2);
                return;
            }
            _ => (),
        }
        let Some(o) = self.offset(a) else {
            let physical = a & 0x7ff_ffff;
            if a < 0x4000_0000 && (0x0200_0000..0x0500_0000).contains(&physical) {
                self.slot.write(physical, s, v);
            }
            return;
        };
        if o >= CACHE {
            if (a & 4095) + s > 4096 {
                return;
            }
            set(&mut self.ram, o, v, s);
            return;
        }
        if self.port.width != 0 {
            if (SOUND..SCU).contains(&o) {
                if self.active != 3 && o < SOUND + 0x80000 {
                    self.cpus[self.active].budget -= if s == 4 { 18 } else { 9 };
                    self.last_write = a;
                }
                self.sound_access(
                    if self.active == 3 {
                        DSP_WRITE
                    } else {
                        BUS_WRITE
                    },
                    o - SOUND,
                    s,
                    v,
                );
                return;
            }
            if (SCU + 0xa1..SCU + 0xa8).contains(&o) {
                self.sound_status()
            }
        }
        // Track every bus writer, including both DMA controllers and the
        // DSP. The producer consumes these bits only for published fields.
        if (VIDEO - 3..VIDEO + 0x80000).contains(&o) {
            let offset = o.saturating_sub(VIDEO);
            let last = (offset + s as usize - 1) >> 14;
            self.plots.writes |= (1 << (offset >> 14)) | (1 << last.min(31));
        }
        if (VDP2..CRAM).contains(&o) {
            let first = (o - VDP2) >> 14;
            let last = (o - VDP2 + s as usize - 1) >> 14;
            self.dirty_bg |= (1 << first) | (1 << last.min(31));
        }
        if self.watch == 0 && (VIDEO..VREG).contains(&o) {
            set(&mut self.ram, o, v, s);
            return;
        }
        if self.active == 3 {
            if (LOW..SCU).contains(&o) {
                set(&mut self.ram, o, v, s)
            }
            return;
        }
        if o < LOW {
            return;
        }
        // Only byte accesses to the odd SMPC port addresses can issue commands.
        if (SMPC..BUP).contains(&o) && (s != 1 || o & 1 == 0) {
            return;
        }
        if (BUP..IO).contains(&o) && self.boot.is_none() && get(&self.ram, o, s) != v {
            self.revision = self.revision.wrapping_add(1)
        }
        if (SOUND + 0x80000..SCU).contains(&o) {
            self.scsp_write(o, v, s);
            return;
        }
        // B-bus transfers cross a 16-bit peripheral bus.
        if (SOUND..SOUND + 0x80000).contains(&o) {
            self.cpus[self.active].budget -= if s == 4 { 18 } else { 9 }
        }

        if self.watch != 0 && a & 0x7ffffff <= self.watch && (a & 0x7ffffff) + s > self.watch {
            self.trace[self.ti & 127] = self.cpus[self.active].pc();
            self.trace[(self.ti + 1) & 127] = v;
            self.ti += 2
        }
        if o >= VREG {
            self.last_write = a
        }
        if o == CD + 8 {
            self.drive.hirq &= v as u16;
            return;
        }
        if s == 4 {
            match o.checked_sub(SCU) {
                Some(128) => self.dsp.control(v, &self.p.dsp),
                Some(132) => self.dsp.upload(v),
                Some(136) => self.dsp.address(v),
                Some(140) => *self.dsp.data() = v,
                _ => (),
            }
        }
        if self.watch == 16 && (SCU + 0x80..=SCU + 0x8c).contains(&o) && o != SCU + 0x84 {
            for value in [self.field, (o - SCU) as u32, v] {
                self.trace[self.ti & 127] = value;
                self.ti += 1
            }
        }
        if o == SCU + 0xa4 {
            self.irq &= v;
            let old = get(&self.ram, o, s);
            set(&mut self.ram, o, v & old, s);
            return;
        }
        let was_manual = self.ram[V1REG + 3] & 2 != 0;
        set(&mut self.ram, o, v, s);
        if (SCU..SCU + 0x60).contains(&o)
            && o & 31 == 16
            && v & 1 != 0
            && !self.dma
            && self.ram[o + 7] & 7 == 7
        {
            self.transfer((o - SCU) / 32)
        }
        if o <= V1REG + 3 && o + s as usize > V1REG + 3 {
            let mode = self.ram[V1REG + 3];
            // A parity-only write must not discard an automatic plot.
            if (mode & 2 != 0) != was_manual || mode & 8 != 0 {
                self.plots.clear();
            } else if mode & 3 == 3 {
                self.plots.exchange();
            }
            if mode & 3 == 3 {
                let epoch = be(&self.ram[V1REG + 0x1f4..]).wrapping_add(1);
                set(&mut self.ram, V1REG + 0x1f4, epoch, 4)
            }
        }
        if o <= V1REG + 5 && o + s as usize > V1REG + 5 && self.ram[V1REG + 5] & 3 == 1 {
            if self.ram[V1REG + 3] & 10 == 2 {
                self.plots.plot(&self.ram[VIDEO..]);
            }
            self.draw_wait = 2
        }
        if o == SMPC + 1 && self.ram[SMPC + 0x61] & 0x20 != 0 {
            if v & 64 != 0 {
                self.ram[SMPC + 0x61] = 0
            } else if v & 128 != 0 {
                self.peripheral()
            }
        }
        if o == SMPC + 31 {
            self.smpc(v as u8)
        }
        if (CD + 24..=CD + 36).contains(&o) && (o - CD).is_multiple_of(4) {
            self.drive.input[(o - CD - 24) / 4] = v as u16;
            if o == CD + 0x24 {
                self.cmds += 1;
                self.last_cmd = (self.drive.input[0] >> 8) as u32;
                if self.watch == 12 && self.last_cmd == 6 {
                    for v in [
                        self.field,
                        self.drive.head as u32,
                        self.drive.fifo.get(..4).map(be).unwrap_or(0),
                    ] {
                        self.trace[self.ti & 127] = v;
                        self.ti += 1
                    }
                }
                if (self.watch == 10
                    && matches!(self.last_cmd, 0x10 | 0x11 | 0x30 | 0x40 | 0x44 | 0x46))
                    || (self.watch == 9 && !matches!(self.last_cmd, 0 | 0x51))
                {
                    self.trace[self.ti & 127] =
                        (self.drive.input[0] as u32) << 16 | self.drive.input[1] as u32;
                    self.trace[(self.ti + 1) & 127] =
                        (self.drive.input[2] as u32) << 16 | self.drive.input[3] as u32;
                    self.ti += 2
                }
                if !self.drive.command(&mut self.disc) {
                    self.error = 9
                }
            }
        }
        if (IO..CD).contains(&o) {
            self.internal((o - IO) & 511)
        }
    }
    fn internal(&mut self, off: usize) {
        let io = IO + self.active * 512;
        if off == 0x92 && self.ram[io + 0x92] & 16 != 0 {
            self.low_timing[self.active].0.fill([0; 4]);
            self.ram[io + 0x92] &= !16;
        }
        if off == 0x104 || off == 0x114 || off == 0x11c {
            let divisor = be(&self.ram[io + 0x100..]) as i32 as i64;
            let n = if off == 0x114 || off == 0x11c {
                i64::from_be_bytes(self.ram[io + 0x110..io + 0x118].try_into().unwrap())
            } else {
                be(&self.ram[io + 0x104..]) as i32 as i64
            };
            let q = n
                .checked_div(divisor)
                .unwrap_or(i64::MAX)
                .clamp(i32::MIN as i64, i32::MAX as i64);
            for k in [0x104, 0x114, 0x11c] {
                set(&mut self.ram, io + k, q as u32, 4)
            }
            for k in [0x110, 0x118] {
                set(
                    &mut self.ram,
                    io + k,
                    n.checked_rem(divisor).unwrap_or(0) as u32,
                    4,
                )
            }
        }
        if !self.dma && matches!(off, 0x18c | 0x19c | 0x1b0) && self.ram[io + 0x1b3] & 1 != 0 {
            for k in [io + 0x180, io + 0x190] {
                let c = be(&self.ram[k + 12..]);
                if c & 3 != 1 {
                    continue;
                }
                let (mut src, mut dst) = (be(&self.ram[k..]), be(&self.ram[k + 4..]));
                let n = be(&self.ram[k + 8..]) & 0xffffff;
                let sz = (1 << ((c >> 10) & 3)).min(4);
                if n > 0x100000 {
                    self.error = 7;
                    return;
                }
                if self.watch == 14 && (0x200000..0x300000).contains(&(dst & 0x7ffffff)) {
                    for v in [self.field, src, dst, n, c] {
                        self.trace[self.ti & 127] = v;
                        self.ti += 1
                    }
                }
                let inc = |x| match x {
                    1 => sz,
                    2 => 0u32.wrapping_sub(sz),
                    _ => 0,
                };
                self.dma = true;
                if self.watch == 15 && (0x5e00000..0x5f80000).contains(&(dst & 0x7ffffff)) {
                    for v in [self.field, src, dst, n, c] {
                        self.trace[self.ti & 127] = v;
                        self.ti += 1
                    }
                }
                set(&mut self.ram, k + 12, c | 2, 4);
                if self.watch == 11 && src & 0x7f00000 == 0x5800000 {
                    for v in [
                        self.field,
                        src,
                        dst,
                        n,
                        c,
                        self.drive.fifo.len() as u32,
                        self.drive.head as u32,
                    ] {
                        self.trace[self.ti & 127] = v;
                        self.ti += 1
                    }
                }
                let bytes = n * sz;
                if (c >> 12) & 15 == 5 && self.video_dma(src, dst, bytes) {
                    src += bytes;
                    dst += bytes;
                } else {
                    for _ in 0..n {
                        let value = self.read(src, sz);
                        self.write(dst, value, sz);
                        src = src.wrapping_add(inc(c >> 12 & 3));
                        dst = dst.wrapping_add(inc(c >> 14 & 3));
                    }
                }
                self.dma = false;
                set(&mut self.ram, k, src, 4);
                set(&mut self.ram, k + 4, dst, 4);
                set(&mut self.ram, k + 8, 0, 4);
            }
        }
    }
    // Both DMA controllers can stream work RAM into a single VRAM bank.
    // No device reads, overlapping ranges, wraparound, or per-word events
    // are possible here. Keep the controller's original completion timing.
    fn video_dma(&mut self, src: u32, dst: u32, bytes: u32) -> bool {
        if self.watch != 0 || dst >= 0x40000000 || bytes < 16 {
            return false;
        }
        let Some(from) = work_ram(src) else {
            return false;
        };
        if (from - LOW) % 0x100000 + bytes as usize > 0x100000 {
            return false;
        }
        let (base, dirty) = match dst & 0x7ffffff {
            0x5c00000..=0x5c7ffff => (VIDEO, &mut self.plots.writes),
            0x5e00000..=0x5efffff => (VDP2, &mut self.dirty_bg),
            _ => return false,
        };
        let offset = (dst & 0x7ffff) as usize;
        let end = offset + bytes as usize;
        if end > 0x80000 {
            return false;
        }
        *dirty |= (u32::MAX << (offset >> 14)) & (u32::MAX >> (31 - ((end - 1) >> 14)));
        self.start.cancel();
        self.ram
            .copy_within(from..from + bytes as usize, base + offset);
        true
    }
    fn trigger_dma(&mut self, events: u32) {
        if events == 0 || self.dma {
            return;
        }
        for ch in 0..3 {
            let reg = SCU + ch * 32;
            if self.ram[reg + 18] & 1 == 0 {
                continue;
            }
            let factor = self.ram[reg + 23] as usize & 7;
            let signal = [1, 2, 4, 8, 16, 64, 1 << 13, 0][factor];
            if signal & events != 0 {
                self.transfer(ch)
            }
        }
    }
    fn transfer(&mut self, ch: usize) {
        self.dma = true;
        let reg = SCU + ch * 32;
        let add = be(&self.ram[reg + 12..]);
        let mode = be(&self.ram[reg + 20..]);
        let mut desc = be(&self.ram[reg + 4..]);
        let mut budget = 0x200000;
        for _ in 0..4096 {
            let (n, mut src, mut dst) = if mode & 0x1000000 == 0 {
                (be(&self.ram[reg + 8..]), be(&self.ram[reg..]), desc)
            } else {
                let n = self.read(desc, 4);
                let dst = self.read(desc.wrapping_add(4), 4);
                let src = self.read(desc.wrapping_add(8), 4);
                desc = desc.wrapping_add(12);
                (n, src, dst)
            };
            if self.watch == 14 && (0x200000..0x300000).contains(&dst) {
                for v in [self.field, src, dst, n, add] {
                    self.trace[self.ti & 127] = v;
                    self.ti += 1
                }
            }
            if self.watch == 11 && src & 0x7f00000 == 0x5800000 {
                for v in [self.field, src, dst, n, add] {
                    self.trace[self.ti & 127] = v;
                    self.ti += 1
                }
            }
            let last = src >> 31 != 0 || mode & 0x1000000 == 0;
            src &= 0x7ffffff;
            dst &= 0x7ffffff;
            let limit = if ch == 0 { 0x100000 } else { 0x1000 };
            let mut left = if n == 0 { limit } else { n };
            if left > budget {
                self.error = 8;
                break;
            }
            budget -= left;
            if self.watch == 15 && (0x5e00000..0x5f80000).contains(&dst) {
                for v in [self.field, src, dst, n, add] {
                    self.trace[self.ti & 127] = v;
                    self.ti += 1;
                }
            }
            let step = if add & 7 == 0 { 0 } else { 1 << (add & 7) };
            if step == 2
                && add & 0x100 != 0
                && left.is_multiple_of(4)
                && self.video_dma(src, dst, left)
            {
                src += left;
                dst += left;
                left = 0;
            }
            while left > 0 {
                let width = if left >= 4 {
                    4
                } else if left >= 2 {
                    2
                } else {
                    1
                };
                let val = self.read(src, width);
                if width == 4 && (0x5a00000..0x5fe0000).contains(&dst) {
                    self.write(dst, val >> 16, 2);
                    self.write(dst.wrapping_add(step), val, 2);
                    dst = dst.wrapping_add(2 * step)
                } else {
                    self.write(dst, val, width);
                    dst = dst.wrapping_add(step)
                }
                if add & 0x100 != 0 {
                    src = src.wrapping_add(width)
                }
                left -= width;
            }
            if mode & 0x10000 != 0 {
                set(&mut self.ram, reg, src, 4)
            }
            if mode & 0x100 != 0 {
                set(
                    &mut self.ram,
                    reg + 4,
                    if mode & 0x1000000 != 0 { desc } else { dst },
                    4,
                )
            }
            if last {
                break;
            }
        }
        set(&mut self.ram, reg + 16, 0, 4);
        self.done[ch] = 2 + (0x200000 - budget) / 2048;
        self.dma = false;
    }
    fn peripheral(&mut self) {
        self.irq |= 128;
        // First and only peripheral block. PDL marks its start, NPE is clear.
        self.ram[SMPC + 0x61] = 0xc0 | (self.ram[SMPC + 3] >> 4);
        let pad = !self.pad;
        let mut packet = [0xf1, 0x02, (pad >> 8) as u8, pad as u8, 0xf0, 0, 0, 0];
        if self.second_pad {
            packet[4..].copy_from_slice(&[0xf1, 0x02, (pad >> 24) as u8, (pad >> 16) as u8]);
        }
        let size = if self.second_pad { 8 } else { 5 };
        for (i, v) in packet[..size].iter().enumerate() {
            self.ram[SMPC + 33 + 2 * i] = *v
        }
    }
    pub(crate) fn reset_sound(&mut self) {
        self.driver = self
            .p
            .drivers
            .iter()
            .position(|d| {
                let entry = be(&d.image[4..]) as usize;
                entry + 6 <= d.image.len()
                    && d.image[4..8] == self.ram[SOUND + 4..SOUND + 8]
                    && d.image[entry..entry + 6] == self.ram[SOUND + entry..SOUND + entry + 6]
            })
            .unwrap_or(0);
        self.sound = true;
        self.fault68 = 0;
        let c = &mut self.cpus[2];
        *c = Cpu::default();
        c.r[15] = be(&self.ram[SOUND..]);
        c.r[22] = be(&self.ram[SOUND + 4..]);
        c.r[16] = 0x2700
    }
    fn smpc(&mut self, cmd: u8) {
        self.ram[SMPC + 0x63] = 0;
        self.ram[SMPC + 0x5f] = cmd;
        match cmd {
            2 => {
                self.slave = true;
                // The slave starts at the BIOS hand-off vector. Saturn
                // dual-CPU documentation specifies FRT input capture at
                // priority 15 and vector 0x64 for this hand-off.
                let io = IO + 512;
                self.ram[io + 0x10] = 0x81;
                self.ram[io + 0x11] = 0;
                self.ram[io + 0x60] = 0x0f;
                self.ram[io + 0x66] = 0x64;
                self.cpus[1].asleep = false;
                let r = &mut self.cpus[1].r;
                r[15] = 0x6001000;
                r[PC as usize] = be(&self.ram[HIGH + 0x250..]);
                r[SR as usize] = 0xf0;
                r[VBR as usize] = 0x6000400
            }
            3 => self.slave = false,
            6 | 7 if self.port.width != 0 => {
                self.sound = cmd == 6;
                self.sound_access(POWER, 0, 0, cmd as u32);
            }
            6 => self.reset_sound(),
            7 => self.sound = false,
            14 | 15 => self.nmi = true,
            0x10 => {
                if self.ram[SMPC + 1] & 1 == 0 {
                    self.peripheral();
                    return;
                }
                if self.port.width != 0 {
                    self.sound = self.sound_access(RUNNING, 0, 0, 0) != 0
                }
                self.irq |= 128;
                self.ram[SMPC + 0x61] = if self.ram[SMPC + 3] & 8 != 0 {
                    0x60
                } else {
                    0x40
                };
                for (i, v) in [
                    0x80,
                    0x20,
                    0x26,
                    0x1c,
                    0x30,
                    0x12,
                    0,
                    0,
                    0,
                    1,
                    0x34 | (!self.sound) as u8,
                    0,
                ]
                .iter()
                .enumerate()
                {
                    self.ram[SMPC + 33 + 2 * i] = *v
                }
            }
            _ => (),
        }
    }
    fn interrupt(&mut self, vector: u32, level: u32) {
        let c = &mut self.cpus[self.active];
        c.asleep = false;
        let pc = c.pc();
        let sr = c.r[16];
        c.r[15] = c.r[15].wrapping_sub(8);
        let sp = c.r[15];
        let vbr = c.r[18];
        c.r[16] = (sr & !240) | (level << 4);
        self.write(sp, pc, 4);
        self.write(sp.wrapping_add(4), sr, 4);
        let dest = self.read(vbr.wrapping_add(vector * 4), 4);
        self.cpus[self.active].r[22] = dest;
    }
    // SH7604 FRT input capture. Setting ICF alone wakes polling software,
    // but SLEEP also needs the interrupt routed through IPRB and VCRC.
    pub fn timer_state(&self, k: usize) -> u32 {
        get(&self.ram, IO + 512 + [0x10, 0x60, 0x64, 0x66, 0x68][k], 2) & 65535
    }
    pub fn capture_irq(&mut self) {
        let io = IO + 512 * self.active;
        if self.ram[io + 0x10] & self.ram[io + 0x11] & 0x80 == 0 {
            return;
        }
        let level = u32::from(self.ram[io + 0x60] & 15);
        if level > (self.cpus[self.active].r[16] >> 4 & 15) {
            let vector = u32::from(self.ram[io + 0x66] & 127);
            self.interrupt(vector, level);
        }
    }
    pub fn event(&mut self) {
        if self.active != 0 {
            return;
        }
        // Capture the two color-offset banks and their routing at the
        // start of each visible line. Timer handlers can change these
        // during HBlank, including a final fade at the bottom of the field.
        if self.line < 256 {
            let dst = LINE_COLORS + self.line as usize * 16;
            self.ram.copy_within(VREG + 0x110..VREG + 0x120, dst);
            if self.line == 0 {
                self.ram[V1REG + 0x1fa] = 0;
            } else if self.line < self.visible()
                && self.ram[dst..dst + 16] != self.ram[LINE_COLORS..LINE_COLORS + 16]
            {
                self.ram[V1REG + 0x1fa] = 1;
            }
        }
        if self.port.width != 0 {
            self.sound_event()
        }
        self.drive.tick();
        for ch in 0..3 {
            if self.done[ch] != 0 {
                self.done[ch] -= 1;
                if self.done[ch] == 0 {
                    self.irq |= 1 << (11 - ch)
                }
            }
        }
        if self.nmi {
            self.nmi = false;
            self.interrupt(11, 15);
            return;
        }
        if self.boot.is_some() {
            return;
        }
        let visible = self.visible();
        let mut event = 0;
        if self.line == visible {
            event |= 1
        }
        if self.line == 0 {
            // Reserved sideband in the snapshot, outside the visible registers.
            set(&mut self.ram, V1REG + 0x1f0, self.field, 4);
            event |= 2
        }
        if self.line < visible {
            event |= 4
        }
        let timer = be(&self.ram[SCU + 0x90..]) & 1023;
        if self.line == timer && be(&self.ram[SCU + 0x98..]) & 1 != 0 {
            event |= 8
        }
        if self.line == 0 && self.ram[V1REG + 5] & 3 == 2 {
            self.draw_wait = 8
        }
        if self.draw_wait > 0 {
            self.draw_wait -= 1;
            if self.draw_wait == 0 {
                event |= 1 << 13
            }
        }
        // SCU DMA channels can be armed for a peripheral event even when
        // the corresponding CPU interrupt is masked.
        self.trigger_dma(event | (self.irq & 64));
        // Take the automatic plot after any VBlank-out DMA has populated
        // the list. During the next VBlank the SH-2 can replace its contents.
        if self.line == 0 && self.ram[V1REG + 3] & 10 == 0 && self.ram[V1REG + 5] & 3 == 2 {
            self.plots.automatic(&self.ram[VIDEO..]);
        }
        let mask = be(&self.ram[SCU + 0xa0..]);
        self.port.latch = self.line;
        let status = be(&self.ram[SCU + 0xa4..]) | event | self.irq;
        set(&mut self.ram, SCU + 0xa4, status, 4);
        self.irq |= event & !mask;
        let pending = self.irq & !mask;
        if pending != 0 {
            let i = pending.trailing_zeros();
            let level = [15, 14, 13, 12, 11, 10, 9, 8, 8, 6, 6, 5, 3, 2, 1, 1][i as usize];
            if level > (self.cpus[0].r[16] >> 4 & 15) {
                self.irq &= !(1 << i);
                set(&mut self.ram, SCU + 0xa4, status & !(1 << i), 4);
                self.interrupt(64 + i, level)
            }
        }
    }
    fn launch(&mut self) {
        self.p.invalidate_all();
        let img = self.boot.take().unwrap();
        let base = code(img.load).unwrap();
        self.ram[HIGH + 0x2000..HIGH + 0x2000 + img.ip.len()].copy_from_slice(&img.ip);
        self.ram[base..base + img.main.len()].copy_from_slice(&img.main);
        self.cpus[0] = Cpu::default();
        let r = &mut self.cpus[0].r;
        r[PC as usize] = if img.ip.len() > 0xe21 && img.ip[0xe00..0xe20].iter().all(|x| *x == 0) {
            0x06002e20
        } else {
            0x06002e00
        };
        r[15] = be(&img.ip[232..]);
        if r[15] == 0 {
            r[15] = 0x6002000
        }
        r[VBR as usize] = 0x6000000;
        r[SR as usize] = 0;
        set(&mut self.ram, VREG, 0x8000, 2);
        set(&mut self.ram, SCU + 0xa0, 0xbfff, 4);
    }
    pub fn link(&mut self) -> i32 {
        if self.active == 3 {
            let target = self
                .dsp
                .link(self.p.count() + self.p.audio_bytes / 2 + 1, &mut self.irq);
            if target < 0 {
                self.active = self.dsp.previous;
            }
            return target;
        }
        if self.active == 0
            && self.boot.is_some()
            && matches!(self.cpus[0].pc() & 0x7ffffff, 0x6002000..=0x60fffff)
        {
            self.launch();
            return -1;
        }
        let cpu = &mut self.cpus[self.active];
        if cpu.budget <= 0 || self.error != 0 || cpu.asleep {
            return -1;
        }
        let pc = cpu.pc();
        if self.active == 2 {
            let blocks = self.p.count() + self.port.blocks;
            let off = (pc & 0xffffff) as usize;
            let Some(driver) = self.p.drivers.get(self.driver) else {
                self.fault68 = 1;
                self.sound = false;
                return -1;
            };
            let (size, alternate) = driver.layout.get(off / 2).copied().unwrap_or_default();
            let n = (off + size as usize).min(driver.image.len());
            if off & 1 == 0
                && alternate
                && self.ram[SOUND + off..SOUND + off + 4] == [0x4e, 0x71, 0x4e, 0x71]
            {
                cpu.budget -= 8;
                cpu.count += 2;
                return (blocks + self.p.audio_bytes / 2) as i32;
            }
            let compare_end = if n == off + 4 && get(&driver.image, off, 2) & 0xf1ff == 0x303c {
                off + 2
            } else {
                n
            };
            if off + 2 > n
                || !off.is_multiple_of(2)
                || !same_bytes(
                    &driver.image[off..compare_end],
                    &self.ram[SOUND + off..SOUND + compare_end],
                )
            {
                self.fault68 = 1;
                self.sound = false;
                return -1;
            }
            cpu.budget -= 10;
            cpu.count += 1;
            return (blocks + driver.base + off / 2) as i32;
        }
        if self.watch & 0x80000000 != 0 && pc == self.watch & 0x7ffffff {
            for i in [21, 0, 4, 5, 6, 7, 8, 9] {
                self.trace[self.ti & 127] = cpu.r[i];
                self.ti += 1
            }
        }
        if self.tracing && self.active == 0 {
            self.trace[self.ti & 127] = pc;
            self.ti += 1
        }
        if pc & 1 != 0 {
            self.error = 1;
            return -1;
        }
        self.start.repeat(cpu);
        let Some(rec) = code(pc).and_then(|pos| self.p.link(pos, &self.ram)) else {
            self.error = 2;
            return -1;
        };
        let spin = self.p.spins[(rec >> 10) as usize];
        if spin != Spin::None && !self.tracing && self.watch == 0 {
            if cpu.reduce_wait::<true>(spin, rec & 31, &self.ram, self.active, &mut self.last_read)
            {
                // The branch returned to the same PC. Preserve dispatch
                // state and the overrun for the next CPU grant.
                cpu.r[ENTRY as usize] = (rec >> 5) & 31;
                return -1;
            }
            cpu.fold(spin, rec & 31, &self.ram, self.active);
        }
        cpu.r[ENTRY as usize] = (rec >> 5) & 31;
        cpu.count += (rec & 31) as u64;
        cpu.budget -= (rec & 31) as i32 + 1;
        (rec >> 10) as i32
    }
    pub fn trap(&mut self, pc: u32, n: u32) -> u32 {
        if n == 257 {
            self.error = 3;
            return pc;
        }
        if n == 256 {
            self.cpus[self.active].asleep = true;
            return pc;
        }
        let r = &mut self.cpus[self.active].r;
        let sp = r[15].wrapping_sub(8);
        r[15] = sp;
        let sr = r[SR as usize];
        let addr = r[VBR as usize].wrapping_add(4 * n);
        self.write(sp, pc, 4);
        self.write(sp.wrapping_add(4), sr, 4);
        self.read(addr, 4)
    }
}

#[test]
fn low_ram_timing_distinguishes_line_fills_and_uncached_access() {
    let mut t = LowRamTiming([[0; 4]; 64]);
    assert_eq!(t.read(0x200000, 2, 1), 56);
    assert_eq!(t.read(0x20000e, 2, 1), 0);
    assert_eq!(t.read(0x20200010, 4, 1), 14);
    assert_eq!(t.read(0x200010, 2, 0), 7);
    assert_eq!(t.read(0x200010, 2, 5), 56);
    assert_eq!(t.read(0x200010, 2, 1), 56);
    assert_eq!(t.read(0x200010, 2, 1), 0);
}
#[test]
fn masked_poll_keeps_the_terminal_iteration_and_device_reads() {
    let mut ram = vec![0; TOTAL];
    ram[IO + 17] = 0x80;
    ram[HIGH + 1] = 0x81;
    for (cpu, addr, stable) in [
        (0, 0xfffffe11, false),
        (1, 0xfffffe11, true),
        (1, 0xfffffe12, false),
        (1, 0x00200000, false),
        (1, 0x06000001, false),
        (1, 0x26000000, true),
        (1, 0x46000000, false),
    ] {
        for budget in 1..=106 {
            let mut c = Cpu {
                budget,
                ..Default::default()
            };
            c.r[7] = addr;
            c.fold(Spin::MaskedPoll { addr: 7, mask: 128 }, 4, &ram, cpu);
            let skipped = if stable { (budget - 1) / 5 } else { 0 };
            assert_eq!(c.budget, budget - 5 * skipped);
            assert_eq!(c.count, 4 * skipped as u64);
            assert_eq!(c.r[7], addr);
        }
    }
}

#[test]
fn spin_slices_match_single_steps() {
    for credit in 1..=106 {
        for count in [0, 1, 2, 20, 42, u32::MAX] {
            let mut cpu = Cpu {
                budget: credit,
                ..Cpu::default()
            };
            cpu.r[5] = count;
            cpu.fold(Spin::Count(5), 2, &[], 0);
            let mut n = count;
            let mut left = credit;
            while left > 3 && n != 1 {
                n = n.wrapping_sub(1);
                left -= 3;
            }
            assert_eq!(
                (cpu.budget, cpu.r[5], cpu.count),
                (left, n, ((credit - left) / 3 * 2) as u64)
            );
        }
    }
    let mut cpu = Cpu {
        budget: 106,
        ..Cpu::default()
    };
    let mut ram = vec![0; END];
    for addr in [0x05f80000, 0xfffffe10, 0x46000000] {
        cpu.r[GBR as usize] = addr;
        cpu.fold(Spin::Poll(0), 3, &ram, 0);
        assert_eq!(cpu.budget, 106);
    }
    cpu.r[GBR as usize] = 0x26000000;
    ram[HIGH + 4] = 0x80;
    cpu.fold(Spin::Poll(4), 3, &ram, 0);
    cpu.fold(Spin::Poll(3), 4, &ram, 0);
    assert_eq!(cpu.budget, 106);
    cpu.fold(Spin::Poll(3), 3, &ram, 0);
    assert_eq!((cpu.budget, cpu.count), (2, 78));
}

#[test]
fn repeated_read_only_laps_preserve_cycle_debt() {
    for credit in 1..=106 {
        let mut c = Cpu {
            budget: credit,
            count: 100,
            ..Cpu::default()
        };
        c.r[PC as usize] = 0x6004000;
        let mut start = SliceStart::default();
        start.begin(&c);
        start.repeat(&mut c);
        assert_eq!(c.budget, credit);
        c.count += 6;
        c.budget -= 8;
        if c.budget <= 0 {
            continue;
        }
        let mut altered = c.clone();
        altered.r[16] ^= 1;
        start.repeat(&mut altered);
        assert_eq!(altered.budget, c.budget);
        start.begin(&c);
        start.cancel();
        altered = c.clone();
        altered.budget -= 1;
        start.repeat(&mut altered);
        assert_eq!(altered.budget, c.budget - 1);
        c.budget = credit;
        c.count = 100;
        start.begin(&c);
        c.r[ENTRY as usize] = 4;
        c.budget -= 8;
        c.count += 6;
        start.repeat(&mut c);
        let laps = (credit - 1) / 8;
        assert_eq!(c.budget, credit - laps * 8);
        assert_eq!(c.count, 100 + laps as u64 * 6);
    }
}
#[test]
fn only_work_ram_aliases_use_direct_access() {
    for a in (0u32..=u32::MAX).step_by(0x80000) {
        let expected = code(a).filter(|p| a < 0x40000000 && (LOW..END).contains(p));
        assert_eq!(work_ram(a), expected);
    }
}

#[cfg(all(target_arch = "aarch64", unix))]
#[test]
fn native_snapshot_joins_the_display_list_with_live_video_memory() {
    let mut m = Machine::sound_unit(0);
    let mut dst = vec![0; VIDEO_BYTES];
    let live = &mut m.ram[VIDEO..VIDEO + VIDEO_BYTES];
    live.fill(7);
    m.copy_video(&mut dst);
    assert!(dst.iter().all(|&byte| byte == 7));
    m.plots.automatic(&m.ram[VIDEO..VIDEO + 0x80000]);
    m.ram[VIDEO..VIDEO + VIDEO_BYTES].fill(9);
    m.copy_video(&mut dst);
    assert!(dst[..0x80000].iter().all(|&byte| byte == 7));
    assert!(dst[0x80000..].iter().all(|&byte| byte == 9));
}

#[test]
fn plot_pages_follow_display_ownership() {
    let mut plots = PlotBuffers::default();
    let mut vram = vec![0; 0x80000];
    plots.automatic(&vram);
    assert_eq!(plots.take_dirty(), u32::MAX);
    for page in [1, 2, 31, 0] {
        plots.writes |= 1 << page;
        vram[page << 14] += 1;
        plots.automatic(&vram);
    }
    assert_eq!(plots.shown[..0x80000], vram);
    plots.writes |= 8;
    vram[3 << 14] = 1;
    assert_eq!(plots.take_dirty(), 0x80000007);
    assert_eq!(plots.take_dirty(), 0);
    assert_eq!(plots.shown[3 << 14], 0);
    plots.automatic(&vram);
    assert_eq!(plots.take_dirty(), 8);
    plots.clear();
    assert_eq!(plots.take_dirty(), u32::MAX);
    plots.plot(&vram);
    vram[0] += 1;
    plots.writes |= 1;
    plots.exchange();
    assert_eq!(plots.take_dirty(), u32::MAX);
    assert_ne!(plots.shown[0], vram[0]);
    plots.exchange();
    assert_eq!(plots.take_dirty(), u32::MAX);
}

#[test]
fn input_capture_poll_preserves_the_delay_slot() {
    let kind = Spin::TestAdd {
        value: 3,
        addr: 4,
        mask: 5,
        counter: 6,
        delta: -1,
    };
    let mut ram = vec![0; TOTAL];
    ram[IO + 17] = 0x80;
    for (cpu, addr, repeats) in [
        (0, 0xfffffe11, false),
        (1, 0xfffffe11, true),
        (0, 0xfffffe12, false),
        (1, 0x06000000, true),
    ] {
        let mut c = Cpu {
            budget: 106,
            ..Cpu::default()
        };
        c.r[4] = addr;
        c.r[5] = 0x80;
        c.fold(kind, 4, &ram, cpu);
        assert_eq!(
            (c.budget, c.count, c.r[6]),
            if repeats {
                (1, 84, 0u32.wrapping_sub(21))
            } else {
                (106, 0, 0)
            }
        );
    }
}

#[test]
fn complete_count_wait_stops_before_the_exit_lap() {
    for budget in 1..=1700 {
        let n = (budget as u32).div_ceil(3);
        for initial in [0, 1, n, n + 1, u32::MAX] {
            let mut c = Cpu {
                budget,
                count: 10,
                ..Default::default()
            };
            c.r[SR as usize] = 0xf1;
            c.r[5] = initial;
            let ok = c.reduce_wait::<true>(Spin::Count(5), 2, &[], 0, &mut 0);
            let mut reference = initial;
            let mut credit = budget;
            while credit > 0 {
                reference = reference.wrapping_sub(1);
                credit -= 3;
                if reference == 0 {
                    break;
                }
            }
            assert_eq!(ok, reference != 0);
            if ok {
                assert_eq!(
                    (c.r[5], c.budget, c.count, c.r[SR as usize]),
                    (reference, credit, 10 + 2 * n as u64, 0xf0)
                );
            } else {
                assert_eq!(
                    (c.r[5], c.budget, c.count, c.r[SR as usize]),
                    (initial, budget, 10, 0xf1)
                );
            }
        }
    }
}
#[test]
fn full_wait_samples_each_cpu_at_the_current_boundary() {
    let mut ram = vec![0; TOTAL];
    let mut last;
    let kind = Spin::TestAdd {
        value: 3,
        addr: 4,
        mask: 5,
        counter: 6,
        delta: -1,
    };
    ram[IO + 17] = 0x80;
    ram[IO + 512 + 17] = 0x81;
    for budget in 1..=106 {
        let mut c = Cpu {
            budget,
            ..Default::default()
        };
        c.r[3] = 77;
        c.r[4] = 0xfffffe11;
        c.r[5] = 1;
        c.r[6] = 2;
        c.r[SR as usize] = 0xf0;
        last = 123;
        assert!(!c.reduce_wait::<true>(kind, 4, &ram, 1, &mut last));
        assert_eq!(
            (last, c.r[3], c.r[6], c.budget, c.count),
            (123, 77, 2, budget, 0)
        );
        assert!(!c.reduce_wait::<true>(kind, 3, &ram, 0, &mut last));
        assert!(c.reduce_wait::<true>(kind, 4, &ram, 0, &mut last));
        let n = (budget as u32).div_ceil(5);
        assert_eq!(
            (last, c.r[3], c.r[6], c.r[SR as usize]),
            (0xfffffe11, 0xffffff80, 2u32.wrapping_sub(n), 0xf1)
        );
        assert_eq!((c.budget, c.count), (budget - 5 * n as i32, 4 * n as u64));
    }
    let mut c = Cpu {
        budget: 106,
        ..Default::default()
    };
    last = 123;
    for a in [0x00200000, 0x20200000, 0x46000000, 0xfffffe12, 0x25f80004] {
        c.r[4] = a;
        assert!(!c.reduce_wait::<true>(kind, 4, &ram, 1, &mut last));
    }
    c.r[4] = 0x26000000;
    c.r[0] = 0x55;
    let masked = Spin::MaskedPoll { addr: 4, mask: 128 };
    assert!(c.reduce_wait::<true>(masked, 4, &ram, 0, &mut last));
    assert_eq!(
        (last, c.r[0], c.r[SR as usize], c.count, c.budget),
        (123, 0, 1, 88, -4)
    );
    ram[HIGH] = 0x80;
    c.budget += 106;
    assert!(!c.reduce_wait::<true>(masked, 4, &ram, 0, &mut last));
    c.r[GBR as usize] = 0x06000000;
    ram[HIGH + 7] = 0x7f;
    assert!(c.reduce_wait::<true>(Spin::Poll(7), 3, &ram, 0, &mut last));
    assert_eq!((c.r[0], c.budget, last), (0x7f, -2, 123));
}
