mod cartridge;
mod cd;
mod channel;
pub mod disc;
mod dsp;
mod emit;
mod fx;
mod machine;
mod program;
mod sound;
mod timing;
use machine::*;
/// Host-independent analysis result. Code is only emitted by an explicit
/// compile call. The caller owns the returned bytes and any local cache.
pub struct StaticImage(program::Program);

impl StaticImage {
    pub fn analyze(source: Box<dyn disc::Media>, rom: &[u8]) -> Result<Self, &'static str> {
        let disc = disc::Disc::open(source)?;
        let machine = Machine::new(disc, rom, u32::from(!rom.is_empty()))?;
        Ok(Self(machine.p))
    }
    pub fn key(&self) -> [u8; 32] {
        self.0.key
    }
    pub fn block_count(&self) -> usize {
        self.0.count()
    }
    pub fn compile(&self) -> Vec<u8> {
        self.0.compile()
    }
}

#[cfg(target_arch = "wasm32")]
use std::io::{self, Read, Seek, SeekFrom};

#[cfg(target_arch = "wasm32")]
struct LocalFile {
    size: u32,
    at: u32,
}
#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    fn read_at(off: u32, dst: *mut u8, len: u32) -> u32;
}
#[cfg(target_arch = "wasm32")]
impl Read for LocalFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.size.saturating_sub(self.at).min(buf.len() as u32);
        #[cfg(target_arch = "wasm32")]
        if n > 0 && unsafe { read_at(self.at, buf.as_mut_ptr(), n) } != n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.at += n;
        Ok(n as usize)
    }
}
#[cfg(target_arch = "wasm32")]
impl Seek for LocalFile {
    fn seek(&mut self, s: SeekFrom) -> io::Result<u64> {
        let pos = match s {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(n) => self.size as i128 + n as i128,
            SeekFrom::Current(n) => self.at as i128 + n as i128,
        };
        self.at = pos.try_into().map_err(|_| io::ErrorKind::InvalidInput)?;
        Ok(pos as u64)
    }
}
// One machine per isolated Wasm worker. Only the generated module calls the
// bus exports; none of these functions calls back into generated code.
thread_local! {
 static SYSTEM:std::cell::RefCell<Option<Box<Machine>>>=const{std::cell::RefCell::new(None)};
 static UNITS:std::cell::RefCell<BootUnits>=Default::default();
 static ROM:std::cell::RefCell<Vec<u8>>=const{std::cell::RefCell::new(Vec::new())};
}
fn with<T>(f: impl FnOnce(&mut Machine) -> T) -> T {
    SYSTEM.with_borrow_mut(|s| f(s.as_mut().unwrap()))
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn bios() -> *mut u8 {
    ROM.with_borrow_mut(|b| {
        b.resize(524288, 0);
        b.as_mut_ptr()
    })
}
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub fn open_image(len: u32, mode: u32) -> u32 {
    SYSTEM.with_borrow_mut(|s| *s = None);
    if mode & 256 == 0 {
        UNITS.with_borrow_mut(|units| *units = BootUnits::default())
    }
    let mode = mode & 255;
    let file = Box::new(LocalFile { size: len, at: 0 });
    let m = disc::Disc::open(file).and_then(|d| {
        ROM.with_borrow(|b| {
            UNITS.with_borrow(|units| {
                Machine::with_units(d, if mode == 0 { &[] } else { b }, mode, units)
            })
        })
    });
    match m {
        Ok(m) => {
            SYSTEM.with_borrow_mut(|s| *s = Some(Box::new(m)));
            0
        }
        Err(_) => 1,
    }
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn key() -> *const u8 {
    with(|m| m.p.key.as_ptr())
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn program_id() -> *const u8 {
    with(|m| m.p.program_id.as_ptr())
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn compile() -> usize {
    with(|m| {
        m.output = m.p.compile();
        m.output.len()
    })
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn output() -> *const u8 {
    with(|m| m.output.as_ptr())
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn release() {
    with(|m| m.output = Vec::new())
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn read(a: u32, s: u32) -> u32 {
    with(|m| m.read(a, s))
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn write(a: u32, v: u32, s: u32) {
    with(|m| m.write(a, v, s))
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn take_plot_dirty() -> u32 {
    with(Machine::take_plot_dirty)
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn take_bg_dirty() -> u32 {
    with(|m| std::mem::take(&mut m.dirty_bg))
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn select_cartridge(kind: u32) -> u32 {
    with(|m| m.slot.select(kind) as u32)
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn link(_: u32) -> i32 {
    with(|m| m.link())
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn trap(_: u32, pc: u32, n: u32) -> u32 {
    with(|m| m.trap(pc, n))
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn div1(_: u32, n: usize, v: u32) {
    with(|m| div1_on(m, n, v))
}
fn div1_on(m: &mut Machine, n: usize, v: u32) {
    let r = &mut m.cpus[m.active].r;
    let sr = r[16];
    let x = r[n];
    let y = x << 1 | sr & 1;
    let bit = sr >> 9 & 1;
    let sub = sr >> 8 & 1 == bit;
    let (z, carry) = if sub {
        y.overflowing_sub(v)
    } else {
        y.overflowing_add(v)
    };
    let q = (x >> 31) ^ (carry as u32) ^ bit;
    r[n] = z;
    r[16] = (sr & !257) | (q << 8) | ((q == bit) as u32)
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn mac(_: u32, a: usize, b: usize, size: u32) {
    with(|m| mac_on(m, a, b, size))
}
fn mac_on(m: &mut Machine, a: usize, b: usize, size: u32) {
    let idx = m.active;
    let x = m.cpus[idx].r[a];
    m.cpus[idx].r[a] = x.wrapping_add(size);
    let y = m.cpus[idx].r[b];
    m.cpus[idx].r[b] = y.wrapping_add(size);
    let prod = m.read(x, size) as i32 as i64 * m.read(y, size) as i32 as i64;
    let r = &mut m.cpus[idx].r;
    if r[16] & 2 != 0 && size == 2 {
        r[20] = (r[20] as i32 as i64 + prod).clamp(i32::MIN as i64, i32::MAX as i64) as u32;
        return;
    }
    let mut z = ((r[19] as i64) << 32 | r[20] as i64).wrapping_add(prod);
    if r[16] & 2 != 0 {
        z = z.clamp(-(1 << 47), (1 << 47) - 1)
    }
    r[19] = (z >> 32) as u32;
    r[20] = z as u32
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn prepare(cpu: usize, budget: i32, line: u32, field: u32) -> usize {
    with(|m| prepare_on(m, cpu, budget, line, field))
}
fn prepare_on(m: &mut Machine, cpu: usize, budget: i32, line: u32, field: u32) -> usize {
    if cpu == 2 {
        if m.port.width != 0 {
            m.publish_line(line);
            return 0;
        }
        if m.port.worker {
            m.consume(line);
            // A driver fault can stop CPU2 before the producer receives
            // its next status reply. Consume each queued CD packet once.
            if !m.sound && m.port.cd.is_some() {
                m.audio_tick(line);
            }
        }
    }
    if m.error != 0 || cpu == 1 && !m.slave || cpu == 2 && !m.sound {
        return 0;
    }
    if cpu == 3 {
        if !m.dsp.running {
            return 0;
        }
        m.dsp.previous = m.active;
        m.active = 3;
        m.dsp.budget = budget;
        return m.dsp.r.as_mut_ptr() as usize;
    }
    m.active = cpu;
    if cpu == 0 && line == 0 {
        m.audio.direct_peak = 0;
        m.audio.starts = 0;
        m.audio.pcm.clear()
    }
    if cpu == 2 || (cpu == 0 && line < timing::LINES && !m.sound && m.drive.playing) {
        if m.port.width != 0 {
            m.send_cd(line, true);
        } else {
            m.audio_tick(line)
        }
    }
    if cpu < 2 && line < timing::LINES {
        m.line = line;
        m.field = field;
        m.event();
        m.capture_irq();
    }
    m.grant_slice(budget, line);
    m.cpus[cpu].r.as_mut_ptr() as usize
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn effect_ptr() -> usize {
    with(|m| {
        if m.audio.fx.pending {
            m.audio.fx.cells.as_mut_ptr() as usize
        } else {
            0
        }
    })
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn finish_fx() {
    with(|m| m.finish_fx())
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn stat(n: usize) -> u32 {
    with(|m| match n {
        0 => m.error,
        253 => m.ram.as_ptr().wrapping_add(SOUND) as u32,
        254 => m.irq,
        1 => m.cpus[0].pc(),
        2 => m.cpus[1].pc(),
        3 => m.cpus[0].count as u32,
        4 => m.cpus[1].count as u32,
        5 => m.last_read,
        6 => m.last_write,
        7 => m.last_cmd,
        8 => m.cmds,
        9 => m.p.count() as u32,
        10 => m.slave as u32,
        11 => m.video_ptr() as u32,
        12 => VIDEO_BYTES as u32,
        13 => m.active as u32,
        14 => m.ti as u32,
        16..=39 => m.cpus[0].r[n - 16],
        40..=63 => m.cpus[1].r[n - 40],
        192 => m.cpus[2].pc(),
        193 => m.fault68,
        194 => m.cpus[2].count as u32,
        195 => m.p.audio_bytes as u32,
        196 => m.sound as u32,
        197 => m.audio.interrupts,
        198 => m.audio.peak,
        199 => m.audio.pcm.as_ptr() as u32,
        227 => m.drive.tracks.len() as u32,
        228 => m.drive.played,
        229 => m.drive.cd_peak,
        231..=235 => m.timer_state(n - 231),
        236 => m.dsp.running as u32,
        237 => m.dsp.count as u32,
        238 => m.dsp.missing as u32,
        239 => m.p.dsp.len() as u32,
        244 => m.audio.fx.samples as u32,
        245 => m.audio.fx.missing as u32,
        246 => m.p.effects.len() as u32,
        247 => m.audio.direct_peak,
        248 => m.audio.starts,
        249 => m.plot_ptr() as u32,
        250 => m.ram[VIDEO + 0x80000..].as_ptr() as u32,
        240 => m.dsp.index as u32,
        241 => m.dsp.r[6],
        242 => m.dsp.r[7],
        243 => m.dsp.r[10],
        230 => m.drive.playing as u32,
        251 => m.slot.data.as_ptr() as u32,
        252 => m.slot.writes,
        225 => m.ram[BUP..].as_ptr() as u32,
        226 => m.revision,
        224 => m.audio.pcm.len() as u32,
        200..=223 => m.cpus[2].r[n - 200],
        64..=191 => m.trace[(m.ti + n - 64) & 127],
        _ => 0,
    })
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn connect_second_pad(connected: u32) {
    with(|m| m.second_pad = connected != 0);
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn input(pad: u32, trace: u32) {
    with(|m| {
        m.pad = pad;
        m.tracing = trace == 1;
        m.watch = trace & !1 | if trace > 1 { trace & 1 } else { 0 }
    })
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn bad68(pc: u32) -> u32 {
    with(|m| bad68_on(m, pc))
}
fn bad68_on(m: &mut Machine, pc: u32) -> u32 {
    m.fault68 = 2;
    m.sound = false;
    m.cpus[2].budget = 0;
    pc
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn mread(addr: u32, s: u32) -> u32 {
    with(|m| mread_on(m, addr, s))
}
fn mread_on(m: &mut Machine, addr: u32, s: u32) -> u32 {
    let a = addr & 0xffffff;
    if a >= 0x101000 {
        return 0;
    }
    let x = SOUND
        + if a >= 0x100000 {
            0x80000 + (a & 4095) as usize
        } else {
            (a & 0x7ffff) as usize
        };
    match s {
        1 => m.ram[x] as u32,
        2 => u16::from_be_bytes([m.ram[x], m.ram[x + 1]]) as u32,
        _ => disc::be(&m.ram[x..]),
    }
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn mwrite(addr: u32, v: u32, s: u32) {
    with(|m| mwrite_on(m, addr, v, s))
}
fn mwrite_on(m: &mut Machine, addr: u32, v: u32, s: u32) {
    let a = addr & 0xffffff;
    if a >= 0x101000 {
        return;
    }
    let x = SOUND
        + if a >= 0x100000 {
            0x80000 + (a & 4095) as usize
        } else {
            (a & 0x7ffff) as usize
        };
    if a >= 0x100000 {
        m.scsp_write(x, v, s);
        return;
    }
    let n = s as usize;
    m.ram[x..x + n].copy_from_slice(&v.to_be_bytes()[4 - n..])
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn cc(sr: u32, a: u32, b: u32, r: u32, info: u32) -> u32 {
    let sign = 1 << ((info & 15) * 8 - 1);
    let mask = (sign - 1) | sign;
    let r = r & mask;
    let mut out = (sr & !15)
        | if r == 0 {
            4
        } else if r & sign != 0 {
            8
        } else {
            0
        };
    let mode = info >> 4;
    if mode != 0 {
        let carry = if mode == 1 {
            r < (a & mask)
        } else {
            (a & mask) < (b & mask)
        };
        let overflow = ((a ^ r) & (a ^ b ^ if mode == 1 { mask } else { 0 }) & sign) != 0;
        if mode != 3 {
            out = (out & !16) | ((carry as u32) << 4)
        }
        out |= carry as u32 | ((overflow as u32) << 1)
    }
    out
}
pub mod video;

/// Attach an ordered, zero-copy BIN track descriptor before CPU boot.
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn add_track(start: u32, end: u32, source: u32, audio: u32) -> u32 {
    with(|m| {
        let tracks = &m.drive.tracks;
        if tracks.len() >= 99
            || end > 450150
            || source > 450000
            || start < 150
            || start >= end
            || tracks.last().is_some_and(|t| t.end > start)
            || tracks.is_empty() != (audio == 0)
        {
            return 0;
        }
        let mut tracks = std::mem::take(&mut m.drive.tracks);
        tracks.push(disc::Track {
            start,
            end,
            source,
            audio: audio != 0,
        });
        m.drive.set_tracks(tracks);
        1
    })
}

#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn inspect_effects() -> usize {
    UNITS.with_borrow_mut(|units| with(|m| units.collect_effects(m)))
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn inspect_loader() -> bool {
    UNITS.with_borrow_mut(|units| with(|m| units.collect(m)))
}
#[cfg_attr(target_arch = "wasm32", no_mangle)]
pub fn finish_loader() {
    UNITS.with_borrow_mut(|units| *units = BootUnits::default());
}

#[cfg(all(target_arch = "aarch64", unix))]
mod arm64;
#[cfg(all(target_arch = "aarch64", unix))]
pub mod native;
