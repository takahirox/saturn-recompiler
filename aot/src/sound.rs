//! SCSP sample slots, direct and effects sends, stereo output and timers.
use crate::machine::{Machine, SOUND};
const BASE: usize = SOUND + 0x80000;
const REG: usize = BASE + 0x400;
const FULL: u32 = 1 << 28;
#[derive(Default, Clone, Copy, PartialEq, Debug)]
enum Stage {
    #[default]
    Attack,
    Decay1,
    Decay2,
    Release,
}
fn speed(setting: u16, key: i32, attack: bool) -> u32 {
    if setting == 0 {
        return 0;
    }
    let rate = (i32::from(setting) * 2 + key).clamp(0, 63);
    if attack && rate >= 62 {
        return FULL;
    }
    // Fixed point slope approximation. A four-step increase roughly halves
    // the segment duration. The exact chip's stepped counter is not modeled.
    let factor = [1024, 1218, 1448, 1722][rate as usize & 3];
    let base = if attack { 518 } else { 36 };
    ((base * factor) >> 10) << (rate / 4)
}
fn attenuation(level: u32) -> i32 {
    // 16 steps per 6 dB, Q15 gain. Use the same curve for TL and pan.
    const FRACTIONS: [i32; 16] = [
        32768, 31379, 30048, 28774, 27554, 26386, 25268, 24196, 23170, 22188, 21247, 20347, 19484,
        18658, 17867, 17109,
    ];
    FRACTIONS[(level & 15) as usize] >> (level / 16).min(16)
}
// SCSP output levels are in 6 dB steps. The low four pan bits
// attenuate one side only. 15 disconnects that side completely.
fn return_gains(ctrl: u16) -> [i32; 2] {
    let level = (ctrl >> 5) & 7;
    if level == 0 {
        return [0; 2];
    }
    let loud = 32768 >> (7 - level);
    let mut soft = loud >> ((ctrl & 15) >> 1);
    if ctrl & 1 != 0 {
        soft -= soft >> 2
    }
    if ctrl & 15 == 15 {
        soft = 0
    }
    if ctrl & 16 != 0 {
        [loud, soft]
    } else {
        [soft, loud]
    }
}
fn master_gain(control: u16) -> i32 {
    let mv = control & 15;
    if mv == 0 {
        return 0;
    }
    let unit = 2 << (mv >> 1);
    let gain = if mv & 1 == 0 {
        unit - (unit >> 2)
    } else {
        unit
    };
    // D18 selects the two additional low output bits. Preserve digital
    // headroom for the final limiter when bringing this to a 16-bit sink.
    if control & 256 != 0 {
        gain * 4
    } else {
        gain
    }
}
fn sample_index(t: u64, start: u64, end: u64, mode: u16) -> Option<usize> {
    if t < start.min(end) {
        return Some(t as usize);
    }
    if end <= start || mode == 0 {
        return (t < end).then_some(t as usize);
    }
    let length = end - start;
    let elapsed = t - start;
    let rel = elapsed % length;
    let idx = match mode {
        1 => start + rel,
        2 => {
            if rel == 0 {
                start
            } else {
                end - rel
            }
        }
        _ => {
            if (elapsed / length) & 1 == 0 {
                start + rel
            } else {
                end - rel
            }
        }
    };
    Some(idx as usize)
}
#[derive(Default, Clone, Copy)]
pub struct Voice {
    on: bool,
    exhausted: bool,
    phase: u64,
    stage: Stage,
    level: u32,
}
impl Voice {
    fn key(&mut self, enabled: bool) {
        if !enabled {
            self.stage = Stage::Release
        } else if !self.on || self.stage == Stage::Release {
            *self = Self {
                on: true,
                ..Default::default()
            }
        }
    }
    fn position(&mut self, start: u64, end: u64, mode: u16) -> Option<usize> {
        if self.exhausted {
            return None;
        }
        let index = sample_index(self.phase >> 16, start, end, mode);
        // Reaching LEA stops waveform access. Keep the key latch until
        // key-off so a KYONEX for an unrelated slot cannot restart it.
        self.exhausted = index.is_none();
        index
    }
    fn envelope(&mut self, rates: u16, ctrl: u16, key: i32, looping: bool) -> i32 {
        if self.stage == Stage::Attack {
            self.level = self
                .level
                .saturating_add(speed(rates & 31, key, true))
                .min(FULL);
            if if ctrl & 0x4000 != 0 {
                looping
            } else {
                self.level == FULL
            } {
                self.stage = Stage::Decay1
            }
            if rates & 32 != 0 {
                return 32768;
            }
        } else {
            let setting = match self.stage {
                Stage::Decay1 => rates >> 6 & 31,
                Stage::Decay2 => rates >> 11,
                _ => ctrl & 31,
            };
            self.level = self.level.saturating_sub(speed(setting, key, false));
            if self.stage == Stage::Decay1 && (FULL - self.level) >> 23 >= u32::from(ctrl >> 5 & 31)
            {
                self.stage = Stage::Decay2
            }
            if self.level == 0 && self.stage == Stage::Release {
                self.on = false
            }
        }
        if self.level == 0 {
            0
        } else {
            attenuation((FULL - self.level) >> 20)
        }
    }
}

#[derive(Default)]
pub struct Audio {
    voices: [Voice; 32],
    selected: u8,
    sample_clock: usize,
    reload: [Option<u8>; 3],
    pub fx: crate::fx::Effects,
    pub pcm: Vec<i16>,
    pub peak: u32,
    pub direct_peak: u32,
    pub starts: u32,
    pub interrupts: u32,
}
impl Audio {
    // SCSP MSLC selects a slot. CA reports the current waveform sample
    // relative to SA in units of 4096 samples, including loop wrap.
    fn monitor(&self, r: &mut [u8]) {
        let slot = usize::from(self.selected);
        let base = BASE + 32 * slot;
        let voice = &self.voices[slot];
        let position = if voice.on && !voice.exhausted {
            sample_index(
                voice.phase >> 16,
                u64::from(word(r, base + 4)),
                u64::from(word(r, base + 6)),
                (word(r, base) >> 5) & 3,
            )
            .unwrap_or_default()
        } else {
            0
        };
        // MSLC is a write selector. Readback exposes CA, envelope
        // phase and attenuation. An inactive slot is fully released.
        let state = if voice.on {
            let held = voice.stage == Stage::Attack && word(r, base + 8) & 32 != 0;
            let level = if held {
                0
            } else {
                ((FULL - voice.level) >> 23).min(31) as u16
            };
            ((voice.stage as u16) << 5) | level
        } else {
            127
        };
        store(r, REG + 8, ((position >> 12) as u16 & 15) << 7 | state);
    }
}
fn word(r: &[u8], p: usize) -> u16 {
    u16::from_be_bytes([r[p], r[p + 1]])
}
fn store(r: &mut [u8], p: usize, v: u16) {
    r[p..p + 2].copy_from_slice(&v.to_be_bytes())
}
impl Machine {
    pub fn scsp_write(&mut self, p: usize, v: u32, s: u32) {
        if s == 4 {
            // Both the 68000 and the B-bus perform two ordered word writes.
            self.scsp_write(p, v >> 16, 2);
            self.scsp_write(p + 2, v, 2);
            return;
        }
        let n = s as usize;
        self.ram[p..p + n].copy_from_slice(&v.to_be_bytes()[4 - n..]);
        if p < REG && p % 32 <= 1 && word(&self.ram, p & !1) & 0x1000 != 0 {
            for i in 0..32 {
                let reg = BASE + 32 * i;
                let key = word(&self.ram, reg);
                let slot = &mut self.audio.voices[i];
                let enabled = key & 0x800 != 0;
                if enabled && (!slot.on || slot.stage == Stage::Release) {
                    self.audio.starts += 1;
                }
                slot.key(enabled);
                store(&mut self.ram, reg, key & !0x1000)
            }
        }
        if p >= REG {
            match (p - REG) & !1 {
                // CA is read-only. A driver may select MSLC and poll CA
                // in the same slice, before the next sample clock.
                0x08 => {
                    if p == REG + 8 {
                        self.audio.selected = self.ram[p] >> 3;
                    }
                    self.audio.monitor(&mut self.ram)
                }
                0x16 if word(&self.ram, REG + 0x16) & 0x1000 != 0 => self.scsp_dma(),
                0x18 | 0x1a | 0x1c if s == 2 || p & 1 != 0 => {
                    self.audio.reload[(p - REG - 24) / 2] = Some(v as u8)
                }
                0x22 | 0x2e => {
                    let i = (p & !1) - 2;
                    let x = word(&self.ram, i) & !word(&self.ram, i + 2);
                    store(&mut self.ram, i, x)
                }
                _ => (),
            }
        }
    }
    // SCSP DMA is local to the sound chip. Latch the parameters before
    // transferring. The hardware forbids targeting the DMA registers.
    // Approximation: signal completion synchronously, without bus stalls.
    fn scsp_dma(&mut self) {
        let ctl = word(&self.ram, REG + 0x16);
        let high = word(&self.ram, REG + 0x14) as usize;
        let addr = ((high & 0xf000) << 4) | (word(&self.ram, REG + 0x12) as usize & 0xfffe);
        let offset = high & 0xffe;
        let clear = ctl & 0x4000 != 0;
        for i in (0..usize::from(ctl & 0xffe)).step_by(2) {
            let mem = SOUND + ((addr + i) & 0x7fffe);
            let reg = BASE + ((offset + i) & 0xffe);
            if (REG + 0x12..REG + 0x18).contains(&reg) {
                continue;
            }
            if ctl & 0x2000 != 0 {
                let value = if clear { 0 } else { word(&self.ram, reg) };
                store(&mut self.ram, mem, value);
            } else {
                let value = if clear { 0 } else { word(&self.ram, mem) };
                self.scsp_write(reg, u32::from(value), 2);
            }
        }
        store(&mut self.ram, REG + 0x16, ctl & !0x1000);
        for off in [0x20, 0x2c] {
            let pending = word(&self.ram, REG + off);
            store(&mut self.ram, REG + off, pending | 16);
        }
    }
    pub fn audio_tick(&mut self, line: u32) {
        let count = (((line + 1) * 735) / 263 - line * 735 / 263) as usize;
        if line == 0 {
            self.audio.pcm.clear()
        }
        let r = &mut self.ram;
        // The dividers share the sample clock. Counter writes take effect
        // on a clock edge. Reaching FF signals an event, not a stopped timer.
        let mut events = 0u16;
        for (j, reload) in self.audio.reload.iter_mut().enumerate() {
            let reg = REG + 24 + j * 2;
            let current = word(r, reg);
            let mask = (1 << ((current >> 8) & 7)) - 1;
            let mut counter = current as u8;
            for phase in self.audio.sample_clock..self.audio.sample_clock + count {
                if phase & mask == 0 {
                    counter = reload.take().unwrap_or_else(|| counter.wrapping_add(1));
                    if counter == 255 {
                        events |= 0x40 << j;
                    }
                }
            }
            store(r, reg, (current & 0x700) | u16::from(counter))
        }
        self.audio.sample_clock = (self.audio.sample_clock + count) & 127;
        for off in [0x20, 0x2c] {
            let pending = word(r, REG + off);
            store(r, REG + off, pending | events | 0x400);
        }
        if word(r, REG + 0x2a) & word(r, REG + 0x2c) != 0 {
            self.irq |= 64;
            if self.port.worker {
                self.port.irq = (self.port.irq << 16) | (line + 1);
            }
        }
        let pending = word(r, REG + 0x1e) & word(r, REG + 0x20);
        if pending != 0 {
            let bit = 1 << pending.trailing_zeros().min(7);
            let mut level = 0u32;
            for i in 0..3 {
                if word(r, REG + 0x24 + 2 * i) & bit != 0 {
                    level |= 1 << i
                }
            }
            let c = &mut self.cpus[2];
            if level > (c.r[16] >> 8 & 7) {
                let sp = c.r[15].wrapping_sub(6) & 0x7ffff;
                let pos = SOUND + sp as usize;
                store(r, pos, c.r[16] as u16);
                r[pos + 2..pos + 6].copy_from_slice(&c.pc().to_be_bytes());
                c.r[15] = sp;
                c.r[16] = c.r[16] & !0x700 | (level << 8) | 0x2000;
                c.r[22] = crate::disc::be(&r[SOUND + 96 + level as usize * 4..]);
                self.audio.interrupts += 1;
            }
        }
        let mut mix = [[0i32; 2]; 3];
        self.audio.fx.inputs = [[0; 16]; 3];
        for (i, voice) in self.audio.voices.iter_mut().enumerate() {
            if !voice.on {
                continue;
            }
            let a = BASE + 32 * i;
            let settings = word(r, a);
            let address = ((settings as usize & 15) << 16) | word(r, a + 2) as usize;
            let start = word(r, a + 4) as u64;
            let end = word(r, a + 6) as u64;
            let step = word(r, a + 16);
            let octave = ((step as i16) << 1) >> 12;
            let rate = ((1024 + (step & 1023) as u64) << ((octave + 8) as usize)) >> 2;
            let out = word(r, a + 22);
            let send = out >> 13;
            let effect = word(r, a + 20);
            let level = effect & 7;
            let bus = (effect as usize >> 3) & 15;
            let pan = out >> 8 & 31;
            let eg = word(r, a + 8);
            let ctrl = word(r, a + 10);
            let scaling = (ctrl >> 10) & 15;
            let key = if scaling == 15 {
                0
            } else {
                2 * (i32::from(octave) + i32::from(scaling)) + i32::from(step >> 9 & 1)
            };
            let direct = word(r, a + 12) & 0x100 != 0;
            let gain = if send == 0 {
                0
            } else {
                attenuation(
                    u32::from(7 - send) * 16 + if direct { 0 } else { u32::from(r[a + 13]) },
                )
            };
            let pan_gain = if pan & 15 == 15 {
                0
            } else {
                attenuation(u32::from(pan & 15) * 8)
            };
            let mode = settings >> 5 & 3;
            let fetch = |ix: usize| {
                let mut value = if settings & 16 != 0 {
                    (r[SOUND + ((address + ix) & 0x7ffff)] as u16) << 8
                } else {
                    word(r, SOUND + ((address + ix * 2) & 0x7fffe))
                };
                if settings & 0x200 != 0 {
                    value ^= 0x7fff
                }
                if settings & 0x400 != 0 {
                    value ^= 0x8000
                }
                value as i16 as i32
            };
            for (j, sample) in mix[..count].iter_mut().enumerate() {
                let t = voice.phase >> 16;
                let Some(ix) = voice.position(start, end, mode) else {
                    voice.envelope(eg, ctrl, key, t >= start);
                    if !voice.on {
                        break;
                    }
                    continue;
                };
                let v0 = fetch(ix);
                let v1 = sample_index(t + 1, start, end, mode)
                    .map(fetch)
                    .unwrap_or(v0);
                let frac = (voice.phase & 65535) as i32;
                let value = v0 + (((v1 - v0) as i64 * frac as i64) >> 16) as i32;
                let env = voice.envelope(eg, ctrl, key, t >= start);
                let v = if direct { value } else { (value * env) >> 15 };
                if level != 0 {
                    let tl = if direct { 0 } else { u32::from(r[a + 13]) };
                    let scale = attenuation((7 - level) as u32 * 16 + tl);
                    self.audio.fx.inputs[j][bus] += (v * scale) >> 11;
                }
                let v = (v * gain) >> 15;
                let quiet = (v * pan_gain) >> 15;
                sample[0] += if pan & 16 != 0 { v } else { quiet };
                sample[1] += if pan & 16 != 0 { quiet } else { v };
                voice.phase = voice.phase.wrapping_add(rate);
                if !voice.on {
                    break;
                }
            }
        }

        self.audio.monitor(r);
        // Measure the dry slot mix before CD-DA or DSP returns can mask a silent driver.
        for value in mix[..count].iter().flatten() {
            self.audio.direct_peak = self.audio.direct_peak.max(value.unsigned_abs());
        }
        let fx = &mut self.audio.fx;
        fx.cd = [[0; 2]; 3];
        let cd_active = if self.port.worker {
            if let Some(data) = self.port.cd.take() {
                fx.cd = data;
                true
            } else {
                false
            }
        } else {
            self.drive.playing
        };
        if !self.port.worker
            && cd_active
            && !self.drive.read_audio(&mut self.disc, &mut fx.cd[..count])
        {
            self.error = 9;
        }
        if cd_active {
            // The two external inputs can be routed to both the DSP and the
            // direct mixer. EFSDL16/17 are independent of the voice sends.
            for k in 0..2 {
                let [l, rr] = return_gains(word(r, BASE + 32 * (16 + k) + 22));
                for (sample, pair) in mix[..count].iter_mut().zip(&fx.cd) {
                    let v = i32::from(pair[k]);
                    sample[0] += (v * l) >> 15;
                    sample[1] += (v * rr) >> 15;
                }
            }
        }
        if fx.prepare(r, &self.p, count, cd_active) {
            self.audio.fx.direct = mix;
            return;
        }
        self.push_mix(&mix[..count])
    }
    pub fn finish_fx(&mut self) {
        if !self.audio.fx.pending {
            return;
        }
        let fx = &mut self.audio.fx;
        fx.pending = false;
        let count = fx.cells[crate::fx::COUNT as usize] as usize;
        fx.samples += count as u64;
        let mut mix = fx.direct;
        for i in 0..16 {
            let ctrl = word(&self.ram, BASE + 32 * i + 22) & 255;
            let [l, r] = return_gains(ctrl);
            if l | r == 0 {
                continue;
            }
            for (j, sample) in mix[..count].iter_mut().enumerate() {
                let v = fx.cells[crate::fx::OUTPUT as usize + 16 * j + i];
                sample[0] += (v * l) >> 15;
                sample[1] += (v * r) >> 15;
            }
        }
        self.push_mix(&mix[..count])
    }
    fn push_mix(&mut self, mix: &[[i32; 2]]) {
        let gain = master_gain(word(&self.ram, REG));
        for sample in mix {
            for &v in sample {
                let v = (v * gain) >> 8;
                // Preserve quiet slots and soft-limit peaks in a many-slot mix.
                let amplitude = v.abs();
                let value = if amplitude <= 16384 {
                    v as i16
                } else {
                    (v.signum() * (32767 - 268435456 / amplitude)) as i16
                };
                self.audio.peak = self.audio.peak.max(value.unsigned_abs() as u32);
                self.audio.pcm.push(value)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_shot_needs_a_new_key_edge() {
        let mut voice = Voice::default();
        voice.key(true);
        voice.phase = 10 << 16;
        assert_eq!(voice.position(0, 10, 0), None);
        voice.key(true);
        assert_eq!(voice.position(0, 16, 0), None);
        voice.key(false);
        voice.key(true);
        assert_eq!(voice.position(0, 16, 0), Some(0));
    }
    #[test]
    fn cd_controls_and_final_output() {
        assert_eq!(return_gains(0x60ff), [32768, 0]);
        assert_eq!(return_gains(0xef), [0, 32768]);
        assert_eq!(return_gains(0xc1), [12288, 16384]);
        assert_eq!(return_gains(0xe000), [0; 2]);
        assert_eq!(master_gain(0x300), 0);
        assert_eq!(master_gain(0x20d), 128);
        assert_eq!(master_gain(0x20e), 192);
        assert_eq!(master_gain(0x20f), 256);
        assert_eq!(master_gain(0x30f), 1024);
    }
    #[test]
    fn slot_monitor_tracks_four_k_boundaries_and_loops() {
        let mut r = vec![0; REG + 10];
        let mut audio = Audio::default();
        let slot = BASE + 32 * 4;
        store(&mut r, slot, 32);
        store(&mut r, slot + 6, 8192);
        audio.selected = 4;
        audio.voices[4].level = FULL;
        audio.voices[4].on = true;
        for (pos, current) in [(4095, 0), (4096, 1), (8191, 1), (8192, 0), (12288, 1)] {
            audio.voices[4].phase = (pos as u64) << 16;
            audio.monitor(&mut r);
            assert_eq!(word(&r, REG + 8), current << 7);
        }
        audio.voices[4].stage = Stage::Decay2;
        audio.voices[4].level = FULL / 2;
        audio.monitor(&mut r);
        assert_eq!(word(&r, REG + 8), 128 + 64 + 16);
        audio.selected = 5;
        audio.monitor(&mut r);
        assert_eq!(word(&r, REG + 8), 127);
    }
    #[test]
    fn envelope_release_and_retrigger() {
        let mut v = Voice::default();
        v.key(true);
        assert_eq!(v.envelope(31, 31, 0, false), 32768);
        assert_eq!(v.stage, Stage::Decay1);
        v.phase = 200;
        v.key(true);
        assert_eq!(v.phase, 200);
        v.key(false);
        let a = v.envelope(31, 31, 0, false);
        for _ in 0..100 {
            v.envelope(31, 31, 0, false);
        }
        assert!(v.envelope(31, 31, 0, false) < a);
        v.key(true);
        assert_eq!(v.phase, 0);
        assert_eq!(v.envelope(0, 0, 0, false), 0);
        assert_eq!(v.envelope(32, 0, 0, false), 32768);
    }
    #[test]
    fn sample_directions_and_gain() {
        let seq = |m| {
            (0..9)
                .map(|n| sample_index(n, 2, 5, m).unwrap_or(99))
                .collect::<Vec<_>>()
        };
        assert_eq!(seq(0), [0, 1, 2, 3, 4, 99, 99, 99, 99]);
        assert_eq!(seq(1), [0, 1, 2, 3, 4, 2, 3, 4, 2]);
        assert_eq!(seq(2), [0, 1, 2, 4, 3, 2, 4, 3, 2]);
        assert_eq!(seq(3), [0, 1, 2, 3, 4, 5, 4, 3, 2]);
        assert_eq!(attenuation(16), 16384);
        assert!(attenuation(8) < attenuation(7));
    }
}
