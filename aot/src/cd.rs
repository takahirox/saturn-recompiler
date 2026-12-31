//! CD data and audio block. FAD is LBA + 150. Buffered transfers are consumed
//! through the data port by both CPU and SCU DMA.
use crate::disc::{Disc, Track};
use std::collections::VecDeque;
#[derive(Default, Clone, Copy)]
struct Selector {
    start: u32,
    length: u32,
    mode: u16,
    accept: u8,
    reject: u8,
}
impl Selector {
    fn new(i: usize) -> Self {
        Self {
            accept: i as u8,
            reject: 255,
            ..Self::default()
        }
    }
}
struct BufferedSector {
    fad: u32,
    meta: Option<[u8; 4]>,
}
impl BufferedSector {
    fn subheader(&mut self, disc: &mut Disc) -> Result<[u8; 4], &'static str> {
        if let Some(meta) = self.meta {
            return Ok(meta);
        }
        let meta = disc.read_data(self.fad.saturating_sub(150), &mut [])?;
        self.meta = Some(meta);
        Ok(meta)
    }
}

#[derive(Default)]
pub struct Drive {
    pub tracks: Vec<Track>,
    pub playing: bool,
    pub cd_peak: u32,
    pub played: u32,
    sample: usize,
    samples: Vec<[i16; 2]>,
    origin: u32,
    until: u32,
    repeat_limit: u8,
    loops: u8,
    files: Vec<crate::disc::Record>,
    file_mode: bool,
    pub hirq: u16,
    pub regs: [u16; 4],
    pub input: [u16; 4],
    pos: u32,
    words: usize,
    left: u32,
    pub fifo: Vec<u8>,
    pub head: usize,
    period: u32,
    response_age: u32,
    filter: u16,
    selectors: [Selector; 24],
    sectors: [VecDeque<BufferedSector>; 24],
    dest: u16,
    used: usize,
    sector_mode: bool,
    size: u32,
}
impl Drive {
    pub fn new(size: u32) -> Self {
        Self {
            samples: vec![[0; 2]; 588],
            selectors: std::array::from_fn(Selector::new),
            hirq: 0xfc1,
            regs: [0x43, 0x4442, 0x4c4f, 0x434b],
            pos: 150,
            size,
            ..Self::default()
        }
    }
    pub fn set_tracks(&mut self, tracks: Vec<Track>) {
        if let Some(last) = tracks.last() {
            self.size = last.end.saturating_sub(150);
            self.tracks = tracks;
        }
    }
    fn track(&self, fad: u32) -> usize {
        self.tracks
            .partition_point(|t| t.start <= fad)
            .saturating_sub(1)
    }
    fn position(&self, fad: u32, by_fad: bool) -> u32 {
        if fad == 0x7fffff {
            return self.pos;
        }
        if by_fad {
            return fad;
        }
        let id = (fad >> 8) & 255;
        self.tracks
            .get(id.wrapping_sub(1) as usize)
            .map_or(150, |t| t.start)
    }
    fn stop_audio(&mut self) {
        self.playing = false;
        self.sample = 0;
    }
    fn play(&mut self, start: u32, end: u32, count: u8) {
        self.stop_audio();
        self.file_mode = false;
        self.pos = start;
        self.left = end.saturating_sub(start);
        self.loops = count;
        self.repeat_limit = count;
        self.origin = start;
        self.until = end;
        self.playing = self.left > 0
            && self
                .tracks
                .get(self.track(start))
                .is_some_and(|t| t.audio && start >= t.start && start < t.end);
    }
    pub fn read_audio(&mut self, disc: &mut Disc, out: &mut [[i16; 2]]) -> bool {
        if !self.playing {
            return true;
        }
        for dst in out {
            if self.sample == 0 {
                let t = self.tracks[self.track(self.pos)];
                if self.pos >= t.end || !t.audio {
                    self.samples.fill([0, 0]);
                } else if disc
                    .audio(t.source + (self.pos - t.start), &mut self.samples)
                    .is_err()
                {
                    self.stop_audio();
                    self.left = 0;
                    return false;
                }
            }
            let pair = self.samples[self.sample];
            for ch in 0..2 {
                self.cd_peak = self.cd_peak.max(pair[ch].unsigned_abs() as u32);
                dst[ch] = pair[ch];
            }
            self.sample += 1;
            self.played = self.played.wrapping_add(1);
            if self.sample == 588 {
                self.sample = 0;
                self.pos += 1;
                self.left = self.left.saturating_sub(1);
                if self.left == 0 {
                    if self.loops != 0 {
                        if self.loops != 15 {
                            self.loops -= 1
                        }
                        self.pos = self.origin;
                        self.left = self.until - self.origin;
                    } else {
                        self.stop_audio();
                        self.hirq |= 16;
                        break;
                    }
                }
            }
        }
        true
    }

    fn status(&self) -> [u16; 4] {
        [
            if self.left == 0 { 0x100 } else { 0x300 },
            {
                let i = self.track(self.pos);
                if self.tracks.get(i).is_some_and(|t| t.audio) {
                    0x100 | ((i + 1) as u16)
                } else {
                    0x4101
                }
            },
            0x100 | (self.pos >> 16) as u16,
            self.pos as u16,
        ]
    }
    fn target(&self) -> Option<usize> {
        let mut i = (self.filter >> 8) as usize;
        for _ in 0..24 {
            let f = self.selectors.get(i)?;
            let ok = f.mode & 64 == 0 || self.pos.wrapping_sub(f.start) < f.length;
            if ok != (f.mode & 16 != 0) {
                return (f.accept < 24).then_some(f.accept as usize);
            }
            i = f.reject as usize;
        }
        None
    }
    pub fn tick(&mut self) {
        self.period += 1;
        self.response_age = self.response_age.saturating_add(1);
        if self.period.is_multiple_of(105) && self.left != 0 && !self.playing && self.used < 200 {
            if let Some(i) = self.target() {
                self.sectors[i].push_back(BufferedSector {
                    fad: self.pos,
                    meta: None,
                });
                self.dest = (i << 8) as u16;
                self.used += 1;
                self.hirq |= 4;
                if self.used == 200 {
                    self.hirq |= 8
                }
            }
            self.pos += 1;
            self.left -= 1;
            if self.left == 0 {
                self.hirq |= 16;
                if self.file_mode {
                    self.hirq |= 0x200;
                    self.file_mode = false
                }
            }
        }
        if self.period >= 210 {
            self.period = 0;
            self.hirq |= 0x400;
            // A periodic status report must not tear the response to a
            // command issued just before this line boundary. Otherwise the
            // word count in CR2 can be replaced by a track/status value.
            if self.response_age >= 4 && self.hirq & 1 != 0 && self.head >= self.fifo.len() {
                self.regs = self.status();
                self.regs[0] |= 0x2000;
            }
        }
    }
    pub fn data(&mut self, width: u32) -> u32 {
        let n = width as usize;
        if self.head + n > self.fifo.len() {
            return 0;
        }
        let mut v = 0;
        for &b in &self.fifo[self.head..self.head + n] {
            v = (v << 8) | b as u32
        }
        self.head += n;
        if self.head == self.fifo.len() {
            self.hirq &= !2
        }
        if width == 2 {
            v as i16 as u32
        } else {
            v
        }
    }
    fn start(&mut self) {
        self.head = 0;
        self.fifo.clear();
        self.hirq |= 2;
        self.sector_mode = false
    }
    pub fn command(&mut self, disc: &mut Disc) -> bool {
        self.response_age = 0;
        let [a, b, c, d] = self.input;
        let cmd = a >> 8;
        self.hirq |= 1;
        let mut r = self.status();
        let status = r[0];
        let position = ((a as u32 & 127) << 16) | b as u32;
        let total = ((c as u32 & 127) << 16) | d as u32;
        let id = ((c as usize & 255) << 16) | d as usize;
        let slot = (c >> 8) as usize;
        if slot >= 24 && matches!(cmd,0x40..=0x47|0x51|0x52|0x54|0x61..=0x63) {
            self.regs = [0xff00, 0, 0, 0];
            return true;
        }
        let addr = self.position(position, a & 128 != 0);
        if matches!(cmd, 4 | 0x11 | 0x74 | 0x75) {
            self.stop_audio()
        }
        match cmd {
            0 => (),
            1 => r = [status, 0x0201, 0, 0x0400],
            2 => {
                self.start();
                let mut toc = [u32::MAX; 102];
                toc[0] = 0x41000096;
                toc[99] = 0x41010000;
                toc[100] = 0x41010000;
                toc[101] = 0x41000000 | (self.size + 150);
                for (i, t) in self.tracks.iter().enumerate() {
                    let ctrl = if t.audio { 0x01000000 } else { 0x41000000 };
                    toc[i] = ctrl | t.start;
                    toc[100] = ctrl | (((i + 1) as u32) << 16);
                    toc[101] = ctrl | (self.size + 150);
                }
                for entry in toc {
                    self.fifo.extend_from_slice(&entry.to_be_bytes())
                }
                r = [status | 0x4000, 204, 0, 0]
            }
            3 => {
                let p = if a & 255 == 0 { self.size } else { 0 };
                r = [status, 0, 0x100 | (p >> 16) as u16, p as u16]
            }
            4 => {
                self.left = 0;
                self.sectors = Default::default();
                self.used = 0;
                self.hirq |= 0xfc0;
                r = self.status()
            }
            6 => {
                let n = if self.fifo.is_empty() {
                    0xffffff
                } else {
                    self.head / 2
                };
                r = [status | ((n >> 16) & 255) as u16, n as u16, 0, 0];
                self.fifo.clear();
                self.head = 0;
                self.hirq &= !2;
                if self.sector_mode {
                    self.hirq |= 128
                }
            }
            0x10 => {
                let end = if c & 128 != 0 && total != 0x7fffff {
                    addr.saturating_add(total)
                } else {
                    let index = ((total >> 8) & 255).wrapping_sub(1) as usize;
                    self.tracks.get(index).map_or(self.size + 150, |t| t.end)
                };
                let mode = (c >> 8) as u8;
                let repeat = if mode & 0x7f == 0x7f {
                    self.repeat_limit
                } else {
                    mode & 15
                };
                // ST-162 §8.2.2: changing the play range with bit 7 set
                // must not seek back to its start. The next unread sector
                // and the sample cursor inside an audio sector stay live.
                if mode & 0x80 != 0 && (addr..end).contains(&self.pos) {
                    self.origin = addr;
                    self.until = end;
                    self.repeat_limit = repeat;
                    self.loops = repeat;
                    self.left = end - self.pos;
                    self.file_mode = false;
                    self.playing = self
                        .tracks
                        .get(self.track(self.pos))
                        .is_some_and(|t| t.audio && self.pos >= t.start && self.pos < t.end);
                } else {
                    self.play(addr, end, repeat);
                }
                r = self.status()
            }
            0x11 => {
                self.left = 0;
                if position != 0x7fffff {
                    self.pos = addr
                }
                r = self.status()
            }
            0x20 => {
                self.start();
                self.fifo.resize(10, 0);
                r = [status | 0x4000, 5, 0, 0]
            }
            0x30 => {
                self.filter = c & 0xff00;
                self.hirq |= 64
            }
            0x31 => r = [status, 0, self.filter, 0],
            0x32 => r = [status, 0, self.dest, 0],
            0x40 => {
                let f = &mut self.selectors[slot];
                f.start = position;
                f.length = total;
                self.hirq |= 64
            }
            0x41 => {
                let f = self.selectors[slot];
                r = [
                    status | (f.start >> 16) as u16,
                    f.start as u16,
                    (f.length >> 16) as u16,
                    f.length as u16,
                ];
                self.hirq |= 64
            }
            0x44 => {
                if a & 128 != 0 {
                    self.selectors[slot] = Selector::new(slot)
                } else {
                    self.selectors[slot].mode = a & 255
                }
                self.hirq |= 64
            }
            0x45 => {
                r = [status | self.selectors[slot].mode, 0, 0, 0];
                self.hirq |= 64
            }
            0x46 => {
                let f = &mut self.selectors[slot];
                if a & 1 != 0 {
                    f.accept = (b >> 8) as u8
                }
                if a & 2 != 0 {
                    f.reject = b as u8
                }
                self.hirq |= 64
            }
            0x47 => {
                let f = self.selectors[slot];
                r = [status, u16::from_be_bytes([f.accept, f.reject]), 0, 0];
                self.hirq |= 64
            }
            0x48 => {
                self.hirq |= 64;
                for (i, queue) in self.sectors.iter_mut().enumerate() {
                    if (a & 255 == 0 && slot == i) || a & 4 != 0 {
                        self.used -= queue.len();
                        queue.clear()
                    }
                    if a & 0x10 != 0 {
                        self.selectors[i].mode = 0
                    }
                    if a & 0x20 != 0 {
                        self.selectors[i].accept = i as u8
                    }
                    if a & 0x40 != 0 {
                        self.selectors[i].reject = 255
                    }
                }
                if self.used == 0 {
                    self.hirq &= !4
                }
            }
            0x42 | 0x43 | 0x60 => self.hirq |= 64,
            0x50 => r = [status, 200 - self.used as u16, 0x1800, 200],
            0x51 => r = [status, 0, 0, self.sectors[slot].len() as u16],
            0x52 => {
                self.words = 0;
                for entry in self.sectors[slot]
                    .iter_mut()
                    .skip(b as usize)
                    .take(d as usize)
                {
                    let Ok(meta) = entry.subheader(disc) else {
                        return false;
                    };
                    self.words += if meta[2] & 32 != 0 { 1162 } else { 1024 };
                }
                self.hirq |= 64
            }
            0x53 => {
                let n = self.words;
                r = [status | (n >> 16) as u16, n as u16, 0, 0]
            }
            0x54 => {
                let list = &mut self.sectors[slot];
                let entry = if b == 65535 {
                    list.back_mut()
                } else {
                    list.get_mut(b as usize)
                };
                if let Some(entry) = entry {
                    let p = entry.fad;
                    let Ok([file, channel, mode, coding]) = entry.subheader(disc) else {
                        return false;
                    };
                    r = [
                        status | (p >> 16) as u16,
                        p as u16,
                        u16::from_be_bytes([file, channel]),
                        u16::from_be_bytes([mode, coding]),
                    ];
                } else {
                    r[0] = 0xff00;
                }
            }
            0x61..=0x63 => {
                let start = if b == 65535 {
                    self.sectors[slot].len().saturating_sub(1)
                } else {
                    b as usize
                };
                let n = (d as usize).min(self.sectors[slot].len().saturating_sub(start));
                if n == 0 {
                    r[0] |= 0x8000
                } else {
                    if cmd != 0x62 {
                        self.start();
                        self.sector_mode = true;
                        let mut buf = [0; 2324];
                        for entry in self.sectors[slot].iter().skip(start).take(n) {
                            let Ok(meta) = disc.read_data(entry.fad.saturating_sub(150), &mut buf)
                            else {
                                return false;
                            };
                            let len = if meta[2] & 32 != 0 { 2324 } else { 2048 };
                            self.fifo.extend_from_slice(&buf[..len])
                        }
                        r[0] |= 0x4000
                    } else {
                        self.hirq |= 128
                    }
                    if cmd != 0x61 {
                        self.sectors[slot].drain(start..start + n);
                        self.used -= n;
                        if self.used == 0 {
                            self.hirq &= !4
                        }
                    }
                }
            }
            0x67 => r = [status, 0, 0, 0],
            0x70 | 0x71 => {
                let dir = if id == 0xffffff {
                    Some(disc.root)
                } else {
                    self.files
                        .get(id)
                        .filter(|f| f.attr & 2 != 0)
                        .map(|f| (f.lba, f.len))
                };
                if let Some((at, n)) = dir {
                    if let Ok(records) = disc.directory(at, n) {
                        self.files = records
                    } else {
                        r[0] = 0xff00
                    }
                } else {
                    r[0] = 0xff00
                }
                self.hirq |= 0x200
            }
            0x72 => {
                r = [status, self.files.len() as u16, 0x100, 2];
                self.hirq |= 0x200
            }
            0x73 => {
                self.start();
                let range = if id == 0xffffff { 2..256 } else { id..id + 1 };
                for i in range {
                    if let Some(f) = self.files.get(i) {
                        self.fifo
                            .extend_from_slice(&f.lba.saturating_add(150).to_be_bytes());
                        self.fifo.extend_from_slice(&f.len.to_be_bytes());
                        self.fifo
                            .extend_from_slice(&[f.unit, f.gap, i as u8, f.attr])
                    } else {
                        self.fifo.extend_from_slice(&[0; 12])
                    }
                }
                r = [status | 0x4000, (self.fifo.len() / 2) as u16, 0, 0]
            }
            0x74 => {
                if let Some(f) = self.files.get(id) {
                    self.filter = c & 0xff00;
                    self.pos = f.lba.saturating_add(position + 150);
                    self.left = f.len.div_ceil(2048).saturating_sub(position);
                    self.file_mode = self.left > 0;
                    r = self.status();
                    if !self.file_mode {
                        self.hirq |= 0x200
                    }
                } else {
                    r[0] = 0xff00;
                    self.hirq |= 0x200
                }
            }
            0x75 => {
                self.left = 0;
                self.file_mode = false;
                self.hirq |= 0x200
            }

            _ => r[0] = 0xff00,
        }
        self.regs = r;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn medium() -> Disc {
        let mut d = vec![0; 6 * 2048];
        d[..15].copy_from_slice(b"SEGA SEGASATURN");
        d[2048..2052].copy_from_slice(&0x12345678u32.to_be_bytes());
        d[4096..4100].copy_from_slice(&0x9abcdef0u32.to_be_bytes());
        Disc::open(Box::new(std::io::Cursor::new(d))).unwrap()
    }
    fn send(cd: &mut Drive, d: &mut Disc, input: [u16; 4]) {
        cd.input = input;
        assert!(cd.command(d))
    }
    #[test]
    fn extend_play_without_repeating_buffered_sectors() {
        let mut d = medium();
        let mut cd = Drive::new(6);
        send(&mut cd, &mut d, [0x1080, 150, 0x0280, 3]);
        for _ in 0..210 {
            cd.tick();
        }
        send(&mut cd, &mut d, [0x1080, 150, 0xff80, 5]);
        assert_eq!((cd.pos, cd.left, cd.loops), (152, 3, 2));
        for _ in 0..315 {
            cd.tick();
        }
        assert_eq!(
            cd.sectors[0].iter().map(|s| s.fad).collect::<Vec<_>>(),
            [150, 151, 152, 153, 154]
        );
        send(&mut cd, &mut d, [0x1080, 150, 0x0080, 3]);
        assert_eq!((cd.pos, cd.left, cd.loops), (150, 3, 0));
    }
    #[test]
    fn mixed_mode_xa_headers_sizes_and_transfer() {
        let mut raw = vec![0u8; 2352 * 3];
        raw[16..31].copy_from_slice(b"SEGA SEGASATURN");
        for (i, sub) in [[7, 1, 8, 0], [8, 2, 0x64, 0x44]].iter().enumerate() {
            let p = 2352 * (1 + i);
            raw[p + 1..p + 11].fill(255);
            raw[p + 15] = 2;
            raw[p + 16..p + 20].copy_from_slice(sub);
            raw[p + 20..p + 24].copy_from_slice(sub);
            raw[p + 24..p + 2348].fill(0x70 + i as u8);
        }
        let mut d = Disc::open(Box::new(std::io::Cursor::new(raw))).unwrap();
        let mut cd = Drive::new(3);
        send(&mut cd, &mut d, [0x1080, 151, 0x80, 2]);
        for _ in 0..210 {
            cd.tick()
        }
        send(&mut cd, &mut d, [0x5400, 0, 0, 0]);
        assert_eq!(cd.regs, [0x100, 151, 0x701, 0x800]);
        send(&mut cd, &mut d, [0x5400, 0xffff, 0, 0]);
        assert_eq!(cd.regs, [0x100, 152, 0x802, 0x6444]);
        send(&mut cd, &mut d, [0x5200, 0, 0, 2]);
        send(&mut cd, &mut d, [0x5300, 0, 0, 0]);
        assert_eq!(cd.regs[1], 1024 + 1162);
        send(&mut cd, &mut d, [0x6300, 0, 0, 2]);
        for _ in 0..512 {
            assert_eq!(cd.data(4), 0x70707070)
        }
        for _ in 0..581 {
            assert_eq!(cd.data(4), 0x71717171)
        }
        assert_eq!(cd.data(2), 0);
        assert_eq!(cd.used, 0);
    }
    #[test]
    fn split_and_drain() {
        let mut d = medium();
        let mut cd = Drive::new(6);
        send(&mut cd, &mut d, [0x4000, 151, 0, 1]);
        send(&mut cd, &mut d, [0x4440, 0, 0, 0]);
        send(&mut cd, &mut d, [0x4603, 0x0201, 0, 0]);
        send(&mut cd, &mut d, [0x1080, 151, 0x80, 2]);
        for _ in 0..210 {
            cd.tick()
        }
        assert_eq!(cd.used, 2);
        for (part, value) in [(1, 0x9abcdef0), (2, 0x12345678)] {
            send(&mut cd, &mut d, [0x5100, 0, part << 8, 0]);
            assert_eq!(cd.regs[3], 1);
            send(&mut cd, &mut d, [0x6300, 0, part << 8, 1]);
            assert_eq!(cd.data(4), value);
            send(&mut cd, &mut d, [0x0600, 0, 0, 0]);
            assert_eq!(cd.regs[1], 2);
        }
        assert_eq!(cd.used, 0);
        send(&mut cd, &mut d, [0x6100, 0, 0xff00, 1]);
        assert_eq!(cd.regs[0], 0xff00);
    }
    #[test]
    fn no_infinite_filter_cycle() {
        let mut cd = Drive::new(6);
        cd.selectors[0].mode = 64;
        cd.selectors[0].reject = 0;
        assert_eq!(cd.target(), None)
    }
}
#[test]
fn command_crossing_line_boundary() {
    let mut m = vec![0u8; 2048];
    m[..15].copy_from_slice(b"SEGA SEGASATURN");
    let mut disc = Disc::open(Box::new(std::io::Cursor::new(m))).unwrap();
    let mut cd = Drive::new(1);
    cd.period = 209;
    cd.words = 2048;
    cd.input = [0x5300, 0, 0, 0];
    assert!(cd.command(&mut disc));
    cd.tick();
    assert_eq!(cd.regs[1], 2048);
    for _ in 0..210 {
        cd.tick()
    }
    assert_eq!(cd.regs[1], 0x4101)
}

#[test]
fn audio_toc_position_repeat_and_pause() {
    // A stereo impulse in a two-sector BINARY stream after one data sector.
    let mut bytes = vec![0u8; 2352 * 3];
    bytes[16..31].copy_from_slice(b"SEGA SEGASATURN");
    bytes[2352..2356].copy_from_slice(&[0x00, 0x40, 0x00, 0xc0]);
    let mut disc = Disc::open(Box::new(std::io::Cursor::new(bytes))).unwrap();
    let mut cd = Drive::new(1);
    cd.set_tracks(vec![
        Track {
            start: 150,
            end: 151,
            source: 0,
            audio: false,
        },
        Track {
            start: 151,
            end: 153,
            source: 1,
            audio: true,
        },
    ]);
    cd.input = [0x200, 0, 0, 0];
    assert!(cd.command(&mut disc));
    assert_eq!(cd.data(4), 0x41000096);
    assert_eq!(cd.data(4), 0x01000097);
    cd.input = [0x1000, 0x201, 0xf00, 0x263];
    assert!(cd.command(&mut disc));
    assert_eq!(cd.status()[1], 0x102);
    for _ in 0..500 {
        cd.tick()
    }
    assert_eq!(cd.used, 0);
    let mut pcm = vec![[0; 2]; 1177];
    assert!(cd.read_audio(&mut disc, &mut pcm));
    assert_eq!(pcm[0], [16384, -16384]);
    assert_eq!(pcm[1176], pcm[0]);
    assert_eq!(cd.pos, 151);
    cd.input = [0x1080, 151, 0xff80, 2];
    assert!(cd.command(&mut disc));
    assert_eq!((cd.sample, cd.loops), (1, 15));
    assert!(cd.read_audio(&mut disc, &mut pcm[..1]));
    assert_eq!(pcm[0], [0, 0]);
    cd.input = [0x1100, 0, 0, 0];
    assert!(cd.command(&mut disc));
    assert!(!cd.playing);
    cd.input = [0x1080, 151, 0x80, 2];
    assert!(cd.command(&mut disc));
    assert!(cd.read_audio(&mut disc, &mut pcm));
    assert_eq!(cd.pos, 153);
    assert!(!cd.playing);
    assert_ne!(cd.hirq & 16, 0);
}
