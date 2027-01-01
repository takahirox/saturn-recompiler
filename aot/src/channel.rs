//! One-way, ordered B-bus writes with explicit fences on observations.
//! Times are counts of completed audio scanlines within the current field.
use crate::{
    machine::{Machine, SCU, SOUND},
    with, SYSTEM,
};
#[derive(Default)]
pub struct Port {
    pub width: u32,
    pub worker: bool,
    pub blocks: usize,
    pub(crate) events: Vec<[u32; 4]>,
    #[cfg(all(target_arch = "aarch64", unix))]
    pub(crate) native: Option<crate::native::audio::Sound>,
    count: usize,
    cursor: usize,
    pub cd: Option<[[i16; 2]; 3]>,
    pub irq: u32,
    seen: u32,
    pub latch: u32,
    result: u32,
}
// The low byte tags transactions in a batch. Only these integer values
// cross the shared queue. Both ends use this same Rust module.
pub(crate) const BUS_READ: u32 = 1;
pub(crate) const BUS_WRITE: u32 = 2;
pub(crate) const DSP_WRITE: u32 = 3;
pub(crate) const POWER: u32 = 4;
const CD_SAMPLES: u32 = 5;
const CD_EARLY: u32 = 6;
pub(crate) const RUNNING: u32 = 7;

// Batch header codes shared with transport.mjs and sound.mjs.
const CAP: usize = 1024;
pub(crate) const ASYNC: u32 = 0;
pub(crate) const READ: u32 = 1;
const IRQ: u32 = 2;
pub(crate) const END: u32 = 3;

#[cfg(target_arch = "wasm32")]
fn publish(kind: u32, end: u32, n: usize) -> u32 {
    #[link(wasm_import_module = "env")]
    extern "C" {
        fn audio_bridge(kind: u32, end: u32, n: usize) -> u32;
    }
    unsafe { audio_bridge(kind, end, n) }
}
#[cfg(not(target_arch = "wasm32"))]
fn publish(_: u32, _: u32, _: usize) -> u32 {
    unreachable!()
}

impl Port {
    fn send(&mut self, kind: u32, end: u32) -> u32 {
        let n = std::mem::take(&mut self.count);
        #[cfg(all(target_arch = "aarch64", unix))]
        if let Some(bridge) = &mut self.native {
            return bridge.publish(kind, end, &self.events[..n]);
        }
        publish(kind, end, n)
    }
    fn push(&mut self, line: u32, kind: u32, words: [u32; 3]) {
        if self.count == CAP {
            self.send(ASYNC, line);
        }
        self.events[self.count] = [(line << 8) | kind, words[0], words[1], words[2]];
        self.count += 1;
    }
}
impl Machine {
    pub fn sound_access(&mut self, kind: u32, off: usize, size: u32, value: u32) -> u32 {
        let end = self.line + u32::from(self.active == 3);
        self.port.push(end, kind, [off as u32, size, value]);
        if kind == BUS_READ || kind == RUNNING {
            self.port.send(READ, end)
        } else {
            0
        }
    }
    pub fn send_cd(&mut self, line: u32, early: bool) {
        let n = (((line + 1) * 735) / 263 - line * 735 / 263) as usize;
        let mut pairs = [[0i16; 2]; 3];
        if !self.drive.read_audio(&mut self.disc, &mut pairs[..n]) {
            self.error = 9;
            return;
        }
        self.port.push(
            line,
            if early { CD_EARLY } else { CD_SAMPLES },
            pairs.map(|[a, b]| (a as u16 as u32) << 16 | b as u16 as u32),
        );
        if early {
            self.irq |= self.port.send(READ, line)
        }
    }
    pub fn publish_line(&mut self, line: u32) {
        if self.sound {
            if self.drive.playing {
                self.send_cd(line, false);
            }
            self.active = 2;
        }
        if (line + 1).is_multiple_of(self.port.width) && line < 262 {
            self.port.send(ASYNC, line + 1);
        }
    }
    // While masked, a sound request can only become observable through
    // IST, DMA, or a later unmask. The DSP can read IST one tick after
    // its last latch, so retain the previous assertion as well.
    fn merge_irq(&mut self, stamp: u32, end: u32) {
        let latest = stamp & 65535;
        let prev = (stamp >> 16) & 0x7fff;
        if latest > self.port.seen {
            self.irq |= 64;
            if latest <= self.port.latch || (prev > self.port.seen && prev <= self.port.latch) {
                self.ram[SCU + 0xa7] |= 64;
            }
        }
        self.port.seen = end;
    }
    fn sync_irq(&mut self, end: u32) {
        if end > self.port.seen {
            let stamp = self.port.send(IRQ, end);
            self.merge_irq(stamp, end)
        }
    }
    pub fn sound_status(&mut self) {
        self.sync_irq(self.line + u32::from(self.active == 3))
    }
    pub fn sound_event(&mut self) {
        if self.line == 0 {
            self.port.seen = 0;
            self.port.latch = 0;
            return;
        }
        let can_interrupt = self.ram[SCU + 0xa3] & 64 == 0;
        if self.nmi
            || (self.boot.is_none()
                && (can_interrupt
                    || (0..3).any(|c| {
                        self.ram[SCU + 32 * c + 18] & 1 != 0 && self.ram[SCU + 32 * c + 23] & 7 == 5
                    })))
        {
            self.sync_irq(self.line)
        }
    }
    pub fn consume(&mut self, end: u32) {
        while self.port.cursor < self.port.count {
            let [tag, off, size, v] = self.port.events[self.port.cursor];
            let line = tag >> 8;
            if line > end {
                break;
            }
            self.port.cursor += 1;
            let kind = tag & 255;
            // CD packets use all three payload words as stereo pairs.
            let p = if kind <= DSP_WRITE {
                SOUND + off as usize
            } else {
                0
            };
            match kind {
                BUS_READ => {
                    self.port.result = match size {
                        1 => self.ram[p] as i8 as u32,
                        2 => i16::from_be_bytes([self.ram[p], self.ram[p + 1]]) as u32,
                        _ => crate::disc::be(&self.ram[p..]),
                    }
                }
                BUS_WRITE if off >= 0x80000 => self.scsp_write(p, v, size),
                BUS_WRITE | DSP_WRITE => self.ram[p..p + size as usize]
                    .copy_from_slice(&v.to_be_bytes()[4 - size as usize..]),
                POWER if v == 6 => self.reset_sound(),
                POWER => self.sound = false,
                RUNNING => self.port.result = self.sound as u32,
                CD_SAMPLES | CD_EARLY => {
                    self.port.cd = Some([off, size, v].map(|x| [(x >> 16) as i16, x as i16]));
                    if kind == CD_EARLY {
                        let old = self.port.irq;
                        self.irq = 0;
                        self.audio_tick(line);
                        self.port.result = self.irq;
                        self.port.irq = old;
                    }
                }
                _ => unreachable!(),
            }
        }
    }
}

// Only the immutable driver images and effects tables cross at boot.
// Never copy Rust pointers, game RAM, loader data or the heap snapshot.
#[no_mangle]
pub fn sound_image(kind: u32, index: usize) -> usize {
    with(|m| {
        let image = if kind == 0 {
            m.p.drivers.get(index).map(|d| &d.image)
        } else {
            m.p.effects.get(index)
        };
        m.output = image.cloned().unwrap_or_default();
        m.output.len()
    })
}
#[no_mangle]
pub fn sound_create(blocks: usize) {
    SYSTEM.with_borrow_mut(|s| *s = Some(Box::new(Machine::sound_unit(blocks))))
}
#[no_mangle]
pub fn sound_buffer(size: usize) -> *mut u8 {
    with(|m| {
        m.output.resize(size, 0);
        m.output.as_mut_ptr()
    })
}
#[no_mangle]
pub fn sound_add(kind: u32) {
    with(|m| {
        let image = std::mem::take(&mut m.output);
        if kind == 0 {
            m.p.add_driver(image)
        } else {
            m.p.effects.push(image)
        }
    })
}
#[no_mangle]
pub fn sound_connect(width: u32) -> *mut [u32; 4] {
    with(|m| {
        if m.port.worker {
            let effects = std::mem::take(&mut m.p.effects);
            m.p.add_effects(&effects)
        }
        m.port.width = width;
        m.port.events = vec![[0; 4]; CAP];
        m.port.events.as_mut_ptr()
    })
}
#[no_mangle]
pub fn sound_packet(n: usize, first: bool) {
    with(|m| {
        if first {
            m.audio.direct_peak = 0;
            m.audio.starts = 0;
            m.audio.pcm.clear();
            m.port.irq = 0;
        }
        m.port.cursor = 0;
        m.port.count = n;
    })
}
#[no_mangle]
pub fn sound_result(end: u32, read: bool) -> u32 {
    with(|m| {
        m.consume(end);
        if read {
            m.port.result
        } else {
            m.port.irq | (u32::from(!m.sound) << 31)
        }
    })
}
#[no_mangle]
pub fn sound_finish() {
    with(|m| {
        // The low and high halves hold the last two assertion times.
        // The top bit also reports a stopped sound processor.
        let stamp = m.port.send(END, 263);
        m.merge_irq(stamp, 263);
        m.sound = stamp >> 31 == 0;
        // External bus transactions before the next field precede line 0.
        m.line = 0;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguish_pending_irq_from_visible_status() {
        let mut m = Machine::sound_unit(0);
        m.port.latch = 100;
        m.merge_irq(101, 101);
        assert_eq!(m.irq, 64);
        assert_eq!(m.ram[SCU + 0xa7], 0);
        m.irq = 0;
        m.port.latch = 104;
        m.merge_irq(101, 104);
        assert_eq!(m.irq, 0);
        // The DSP can see an earlier assertion even if a later request
        // is still waiting for the next SCU status latch.
        m.port.latch = 109;
        m.merge_irq((106 << 16) | 110 | (1 << 31), 110);
        assert_eq!(m.irq, 64);
        assert_eq!(m.ram[SCU + 0xa7], 64);
    }

    #[test]
    fn ordered_writes_and_packed_cd_samples() {
        let mut m = Machine::sound_unit(17);
        m.port.events = vec![[0; 4]; CAP];
        m.port.push(2, BUS_WRITE, [20, 2, 0x8765]);
        m.port.push(3, BUS_READ, [20, 2, 0]);
        m.port.push(3, BUS_WRITE, [20, 2, 0x1234]);
        m.port
            .push(3, CD_SAMPLES, [0xffffffff, 0x80007fff, 0x0001fffe]);
        m.consume(1);
        assert_eq!(m.ram[SOUND + 20], 0);
        m.consume(2);
        assert_eq!(m.ram[SOUND + 20], 0x87);
        m.consume(3);
        assert_eq!(m.port.result, 0xffff8765);
        assert_eq!(m.ram[SOUND + 20], 0x12);
        assert_eq!(m.port.cd, Some([[-1, -1], [-32768, 32767], [1, -2]]));
        m.audio_tick(3);
        assert!(m.port.cd.is_none());
        assert_eq!(m.audio.pcm.len(), 6);
    }
}
