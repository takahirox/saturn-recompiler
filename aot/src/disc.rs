use chd::Chd;
use std::io::{BufReader, Read, Seek, SeekFrom};

pub trait Media: Read + Seek {}
impl<T: Read + Seek> Media for T {}
// CHD seeks to an absolute offset for each compressed hunk. A regular
// BufReader::seek discards the remaining buffer even on contiguous seeks.
// Retain the same bounded read-ahead for compressed and raw media.
struct Source(BufReader<Box<dyn Media>>);
impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // The CHD reader requests a full hunk in a single read. A hunk
        // that straddles a buffer boundary must not look like a short file.
        let mut filled = 0;
        while filled < buf.len() {
            match self.0.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if filled == 0 => return Err(e),
                Err(_) => break,
            }
        }
        Ok(filled)
    }
}
impl Seek for Source {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        if let SeekFrom::Start(target) = pos {
            let current = self.0.stream_position()?;
            if let Ok(delta) = i64::try_from(i128::from(target) - i128::from(current)) {
                self.0.seek_relative(delta)?;
                return Ok(target);
            }
        }
        self.0.seek(pos)
    }
    fn stream_position(&mut self) -> std::io::Result<u64> {
        self.0.stream_position()
    }
}
enum Data {
    Raw(Source, u64, u64),
    Compressed(Box<Chd<Source>>, u32, Vec<u8>, Vec<u8>),
}
pub struct Disc {
    pub tracks: Vec<Track>,
    data: Data,
    pub root: (u32, u32),
}
#[derive(Copy, Clone)]
pub struct Record {
    pub lba: u32,
    pub len: u32,
    pub unit: u8,
    pub gap: u8,
    pub attr: u8,
}

pub struct Image {
    pub ip: Vec<u8>,
    pub main: Vec<u8>,
    pub load: u32,
    pub files: Vec<(String, u32, u32)>,
}
type Res<T> = Result<T, &'static str>;
pub fn be(b: &[u8]) -> u32 {
    u32::from_be_bytes(b[..4].try_into().unwrap())
}
impl Disc {
    pub(crate) fn disconnected() -> Self {
        let empty = std::io::Cursor::new(Vec::<u8>::new());
        Self {
            tracks: Vec::new(),
            root: (0, 0),
            data: Data::Raw(Source(BufReader::new(Box::new(empty))), 2048, 0),
        }
    }
    pub fn open(file: Box<dyn Media>) -> Res<Self> {
        let mut f = Source(BufReader::with_capacity(131072, file));
        let mut b = [0; 40];
        f.read_exact(&mut b).map_err(|_| "header")?;
        let mut tracks = Vec::new();
        let data = if &b[..8] == b"MComprHD" {
            f.rewind().map_err(|_| "seek")?;
            let mut c = Chd::open(f, None).map_err(|_| "CHD")?;
            let n = c.header().hunk_size() as usize;
            if !(2048..=1 << 20).contains(&n)
                || !matches!(c.header().unit_bytes(), 2048 | 2352 | 2448)
                || !n.is_multiple_of(c.header().unit_bytes() as usize)
            {
                return Err("hunk");
            }
            tracks = chd_tracks(&mut c)?;
            Data::Compressed(Box::new(c), u32::MAX, vec![0; n], vec![])
        } else if &b[..15] == b"SEGA SEGASATURN" {
            Data::Raw(f, 2048, 0)
        } else if &b[16..31] == b"SEGA SEGASATURN" {
            Data::Raw(f, 2352, 16)
        } else if &b[24..39] == b"SEGA SEGASATURN" {
            Data::Raw(f, 2352, 24)
        } else {
            return Err("not Saturn");
        };
        Ok(Self {
            data,
            tracks,
            root: (0, 0),
        })
    }
    pub fn sector(&mut self, lba: u32, out: &mut [u8; 2048]) -> Res<()> {
        self.read_data(lba, out).map(|_| ())
    }
    // Filesystem reads use 2048 bytes. CD block data transfers can also
    // request an entire XA Form 2 payload and the four-byte subheader.
    pub(crate) fn read_data(&mut self, lba: u32, out: &mut [u8]) -> Res<[u8; 4]> {
        let mut raw = [0u8; 2352];
        let (sector, default_offset) = match &mut self.data {
            Data::Raw(f, size, offset) => {
                f.seek(SeekFrom::Start(lba as u64 * *size))
                    .and_then(|_| f.read_exact(&mut raw[..*size as usize]))
                    .map_err(|_| "sector")?;
                (&raw[..*size as usize], *offset as usize)
            }
            Data::Compressed(c, last, buf, scratch) => {
                let size = c.header().unit_bytes() as usize;
                let per = buf.len() / size;
                let h = lba / per as u32;
                if *last != h {
                    *last = u32::MAX;
                    c.hunk(h)
                        .and_then(|mut k| k.read_hunk_in(scratch, buf))
                        .map_err(|_| "decompress")?;
                    *last = h;
                }
                let i = (lba as usize % per) * size;
                (&buf[i..i + size], 0)
            }
        };
        let offset = if sector.len() >= 2352 && sector.starts_with(&[0, 255, 255, 255]) {
            if sector[15] == 2 {
                24
            } else {
                16
            }
        } else {
            default_offset
        };
        let sub = if offset == 24 {
            sector[16..20].try_into().unwrap()
        } else {
            [0; 4]
        };
        let len = out.len().min(if sub[2] & 32 != 0 { 2324 } else { 2048 });
        out[..len].copy_from_slice(&sector[offset..offset + len]);
        Ok(sub)
    }
    pub fn region(&mut self, at: u32, n: u32) -> Res<Vec<u8>> {
        if n > 2097152 {
            return Err("size");
        }
        let mut out = vec![];
        let mut s = [0; 2048];
        for i in 0..n.div_ceil(2048) {
            self.sector(at.checked_add(i).ok_or("range")?, &mut s)?;
            out.extend_from_slice(&s)
        }
        out.truncate(n as usize);
        Ok(out)
    }
    pub fn directory(&mut self, at: u32, n: u32) -> Res<Vec<Record>> {
        let data = self.region(at, n)?;
        let mut entries = Vec::new();
        for mut sector in data.chunks(2048) {
            while !sector.is_empty() && sector[0] >= 34 && sector[0] as usize <= sector.len() {
                let (r, rest) = sector.split_at(sector[0] as usize);
                sector = rest;
                entries.push(Record {
                    lba: be(&r[6..]),
                    len: be(&r[14..]),
                    unit: r[26],
                    gap: r[27],
                    attr: r[25],
                });
                if entries.len() >= 256 {
                    return Ok(entries);
                }
            }
        }
        Ok(entries)
    }
    pub fn boot(&mut self) -> Res<Image> {
        let header = self.region(0, 256)?;
        if &header[..15] != b"SEGA SEGASATURN" {
            return Err("signature");
        }
        let size = be(&header[224..]);
        if !(0xe02..=0x8000).contains(&size) {
            return Err("IP size");
        }
        let ip = self.region(0, size)?;
        let load = be(&ip[240..]);
        let pvd = self.region(16, 2048)?;
        if &pvd[1..6] != b"CD001" {
            return Err("ISO9660");
        }
        self.root = (be(&pvd[162..]), be(&pvd[170..]));
        let mut dirs = std::collections::VecDeque::from([self.root]);
        let mut seen = std::collections::BTreeSet::new();
        let mut files = vec![];
        let mut remaining = 4 * 1024 * 1024;
        while let Some((at, n)) = dirs.pop_front() {
            if !seen.insert(at) || n > remaining {
                continue;
            }
            remaining -= n;
            let dir = self.region(at, n)?;
            for sector in dir.chunks(2048) {
                let mut s = sector;
                while !s.is_empty() && s[0] >= 34 && s[0] as usize <= s.len() {
                    let r = &s[..s[0] as usize];
                    s = &s[r.len()..];
                    if r[25] & 2 != 0 && r[32] > 0 && r[33] > 1 && seen.len() + dirs.len() < 256 {
                        dirs.push_back((be(&r[6..]), be(&r[14..])));
                    }
                    if r[25] & 2 == 0 && 33 + r[32] as usize <= r.len() && files.len() < 16384 {
                        files.push((
                            String::from_utf8_lossy(&r[33..33 + r[32] as usize])
                                .split(';')
                                .next()
                                .unwrap()
                                .to_string(),
                            be(&r[6..]),
                            be(&r[14..]),
                        ));
                    }
                }
            }
        }
        let (_, at, n) = *files.first().ok_or("root")?;
        let main = self.region(at, n)?;
        Ok(Image {
            ip,
            load,
            main,
            files,
        })
    }
}

#[test]
fn sequential_raw_reads_keep_read_ahead() {
    use std::{cell::Cell, io::Cursor, rc::Rc};
    struct Counted(Cursor<Vec<u8>>, Rc<Cell<usize>>);
    impl Read for Counted {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.1.set(self.1.get() + 1);
            self.0.read(b)
        }
    }
    impl Seek for Counted {
        fn seek(&mut self, s: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(s)
        }
    }
    let reads = Rc::new(Cell::new(0));
    let mut data = vec![0; 2352 * 128];
    data[16..31].copy_from_slice(b"SEGA SEGASATURN");
    for i in 0..128 {
        data[2352 * i + 40] = i as u8;
    }
    let mut d = Disc::open(Box::new(Counted(Cursor::new(data), reads.clone()))).unwrap();
    let mut buf = [0; 2048];
    for i in 0..120 {
        d.sector(i, &mut buf).unwrap();
        assert_eq!(buf[24], i as u8);
    }
    assert_eq!(reads.get(), 3);
    d.sector(5, &mut buf).unwrap();
    assert_eq!(buf[24], 5);
    assert!(d.sector(128, &mut buf).is_err());
}
#[test]
fn absolute_hunk_seek_can_cross_a_buffer_boundary() {
    let data: Vec<u8> = (0..100).collect();
    let mut source = Source(BufReader::with_capacity(
        16,
        Box::new(std::io::Cursor::new(data)),
    ));
    let mut buf = [0; 10];
    for pos in [0, 10, 15, 4, 48, 51, 94, 100, 110, 5] {
        source.seek(SeekFrom::Start(pos)).unwrap();
        let n = source.read(&mut buf).unwrap();
        assert_eq!(n, 100usize.saturating_sub(pos as usize).min(10));
        assert_eq!(source.stream_position().unwrap(), pos + n as u64);
        for (i, b) in buf[..n].iter().enumerate() {
            assert_eq!(*b, pos as u8 + i as u8);
        }
    }
}

#[test]
fn bad_input() {
    assert!(Disc::open(Box::new(std::io::Cursor::new(vec![0; 39]))).is_err());
    let mut b = vec![0; 2048];
    b[..15].copy_from_slice(b"SEGA SEGASATURN");
    let mut disc = Disc::open(Box::new(std::io::Cursor::new(b))).unwrap();
    assert!(disc.boot().is_err());
    assert!(disc.region(0, u32::MAX).is_err());
}
#[derive(Debug, Clone, Copy)]
pub struct Track {
    pub start: u32,
    pub end: u32,
    pub source: u32,
    pub audio: bool,
}

fn chd_tracks(c: &mut Chd<Source>) -> Res<Vec<Track>> {
    let mut tracks = Vec::new();
    let mut logical = 150u32;
    let mut physical = 0u32;
    let entries = c
        .metadata_refs()
        .take(128)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "metadata")?;
    for entry in entries {
        let meta = entry.read(c.inner()).map_err(|_| "metadata")?;
        if !matches!(&meta.metatag.to_be_bytes(), b"CHT2" | b"CHTR") {
            continue;
        }
        let s = std::str::from_utf8(&meta.value)
            .map_err(|_| "metadata")?
            .trim_end_matches(char::from(0));
        let key = |k: &str| {
            s.split_ascii_whitespace()
                .find_map(|pair| pair.strip_prefix(k))
        };
        let number = |k| key(k).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
        let length = number("FRAMES:");
        let gap = number("PREGAP:");
        let post = number("POSTGAP:");
        if number("TRACK:") != tracks.len() as u32 + 1
            || tracks.len() >= 99
            || length == 0
            || length > 450000
            || gap > 450000
            || post > 450000
        {
            return Err("track");
        }
        let stored = key("PGTYPE:").is_some_and(|v| v.starts_with('V'));
        let before = if stored { gap } else { 0 };
        if before >= length {
            return Err("pregap");
        }
        let start = logical + gap;
        let end = start + length - before;
        tracks.push(Track {
            start,
            end,
            source: physical + before,
            audio: key("TYPE:") == Some("AUDIO"),
        });
        physical += length.next_multiple_of(4);
        logical = end + post;
    }
    Ok(tracks)
}

impl Disc {
    // Return exactly 588 stereo pairs. CHD stores CD audio in disc byte order,
    // whereas a CUE BINARY source contains little-endian signed samples.
    pub fn audio(&mut self, sector: u32, out: &mut [[i16; 2]]) -> Res<()> {
        let mut raw = [0u8; 2352];
        let big = match &mut self.data {
            Data::Raw(f, 2352, _) => {
                f.seek(SeekFrom::Start(u64::from(sector) * 2352))
                    .and_then(|_| f.read_exact(&mut raw))
                    .map_err(|_| "audio sector")?;
                false
            }
            Data::Raw(..) => return Err("audio sector"),
            Data::Compressed(c, last, buf, scratch) => {
                let size = c.header().unit_bytes() as usize;
                if size < 2352 {
                    return Err("audio unit");
                }
                let count = buf.len() / size;
                let h = sector / count as u32;
                if *last != h {
                    *last = u32::MAX;
                    c.hunk(h)
                        .and_then(|mut k| k.read_hunk_in(scratch, buf))
                        .map_err(|_| "audio decompress")?;
                    *last = h;
                }
                let at = (sector as usize % count) * size;
                raw.copy_from_slice(&buf[at..at + 2352]);
                true
            }
        };
        for (dst, b) in out.iter_mut().zip(raw.as_chunks::<4>().0) {
            for i in 0..2 {
                let bytes = [b[2 * i], b[2 * i + 1]];
                dst[i] = if big {
                    i16::from_be_bytes(bytes)
                } else {
                    i16::from_le_bytes(bytes)
                };
            }
        }
        Ok(())
    }
}
