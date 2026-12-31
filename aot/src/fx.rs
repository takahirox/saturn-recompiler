//! SCSP effects use a different instruction set from the SCU DSP.
//! This file handles sample data and register boundaries only. The program
//! must have been translated into a Wasm function before the player starts.
use crate::machine::SOUND;
const BASE: usize = SOUND + 0x80000;
pub const MPRO: usize = BASE + 0x800;
pub const SIZE: usize = 1024;
// Word offsets in a private, bounded DSP data area.
pub const COUNT: u32 = 0;
pub const DEC: u32 = 1;
pub const MASK: u32 = 2;
pub const PROGRAM: u32 = 3;
pub const COEF: u32 = EXTS + 3 * 16;
pub const MADRS: u32 = 68;
pub const TEMP: u32 = 100;
pub const MEMS: u32 = 228;
pub const MIXS: u32 = 260;
pub const OUTPUT: u32 = 308;
pub const EXTS: u32 = 356;
pub const RING: u32 = COEF + 128;
#[derive(Default)]
pub struct Effects {
    pub cells: Vec<i32>,
    linked: Vec<u8>,
    program: Option<usize>,
    pub cd: [[i16; 2]; 3],
    pub inputs: [[i32; 16]; 3],
    pub direct: [[i32; 2]; 3],
    pub pending: bool,
    pub missing: bool,
    pub samples: u64,
    pub tail: usize,
}
pub fn image(r: &[u8]) -> &[u8] {
    &r[MPRO..MPRO + SIZE]
}
pub fn has_external_input(code: &[u8]) -> bool {
    code.as_chunks::<8>()
        .0
        .iter()
        .any(|s| matches!(u16::from_be_bytes([s[2], s[3]]) >> 6 & 63, 48 | 49))
}
// Some sound drivers store a sequence of packed register images in
// sound RAM. Each expands to COEF, MADRS, padding and 128 MPRO steps.
// Keep dictionary references separate until the driver's own table can
// be verified against the program uploaded during boot inspection.
struct Packed {
    code: Vec<u8>,
    refs: Vec<(usize, usize)>,
}
impl Packed {
    fn decode(src: &[u8]) -> Option<Self> {
        let mut data = src.iter().copied();
        let mut code = Vec::with_capacity(256 + SIZE);
        let mut refs = Vec::new();
        loop {
            let token = data.next()?;
            let n = token & 15;
            let word = match token {
                0..=127 => [token, data.next()?],
                0x80..=0x8f => {
                    let count = if n == 15 { data.next()? } else { n };
                    let end = code.len() + 2 * (1 + usize::from(count));
                    if end > 256 + SIZE {
                        return None;
                    }
                    code.resize(end, 0);
                    continue;
                }
                0x90..=0x9f => [0, n],
                0xa0..=0xaf => [16 + n, 0],
                0xb0..=0xbf => [32, n],
                0xc0..=0xc3 => {
                    code.extend([32, 0, 0, 1 + (n & 1) + ((n & 2) << 3)]);
                    [data.next()?, 0]
                }
                0xd0..=0xdf => {
                    if code.len() >= 256 {
                        refs.push((code.len() - 256, usize::from(n) * 2));
                    }
                    [0, 0]
                }
                0xe0 => [data.next()?, data.next()?],
                0xff if data.len() <= 1 && code.len() == 256 + SIZE => break,
                _ => return None,
            };
            if code.len() >= 256 + SIZE {
                return None;
            }
            code.extend(word);
        }
        code.drain(..256);
        Some(Self { code, refs })
    }
    fn resolve(&self, table: &[u8]) -> Vec<u8> {
        let mut bytes = self.code.clone();
        for &(p, k) in &self.refs {
            bytes[p..p + 2].copy_from_slice(&table[k..k + 2]);
        }
        bytes
    }
}
pub fn packed_banks(sound: &[u8], uploaded: &[u8]) -> Vec<Vec<u8>> {
    if uploaded.len() != SIZE {
        return vec![];
    }
    let mut candidates = Vec::new();
    for i in (0..sound.len().saturating_sub(2)).step_by(2) {
        let len = usize::from(u16::from_be_bytes([sound[i], sound[i + 1]]));
        if !(32..=1924).contains(&len) || i + len > sound.len() {
            continue;
        }
        let payload = &sound[i + 2..i + len];
        if payload[payload.len() - 2..].contains(&0xff) {
            if let Some(bank) = Packed::decode(payload) {
                candidates.push(bank);
                if candidates.len() == 16 {
                    break;
                }
            }
        }
    }
    for packed in &candidates {
        if packed.refs.len() < 4 {
            continue;
        }
        let mut expected = [0; 32];
        let mut used = [false; 16];
        for &(p, k) in &packed.refs {
            expected[k..k + 2].copy_from_slice(&uploaded[p..p + 2]);
            used[k / 2] = true;
        }
        if packed.resolve(&expected) != uploaded {
            continue;
        }
        let table = sound.windows(32).step_by(2).find(|dict| {
            used.iter().enumerate().all(|(i, &present)| {
                !present || dict[2 * i..2 * i + 2] == expected[2 * i..2 * i + 2]
            })
        });
        if let Some(dict) = table {
            return candidates.iter().map(|b| b.resolve(dict)).collect();
        }
    }
    vec![]
}

// Effect banks hold a 64-byte header before 128 eight-byte steps.
// A sound archive can prefix the bank with a 256-byte directory.
pub fn bank(bytes: &[u8]) -> Option<&[u8]> {
    for offset in [64, 320] {
        let Some(code) = bytes.get(offset..offset + SIZE) else {
            continue;
        };
        let steps = code.as_chunks::<8>().0;
        if steps
            .iter()
            .all(|w| w[0] & 128 == 0 && w[2] & 16 == 0 && w[6] & 1 == 0 && w[7] & 128 == 0)
            && steps.iter().any(|w| w[4] & 16 != 0)
            && steps.iter().any(|w| matches!(w[2] >> 2 & 15, 8..=12))
            && steps.iter().filter(|w| w.iter().any(|&x| x != 0)).count() >= 16
        {
            return Some(code);
        }
    }
    None
}
// Embedded EXB records carry a NUL-terminated name and a 256-byte
// directory entry. Check the same instruction constraints as loose files.
pub fn embedded_banks(bytes: &[u8], banks: &mut Vec<Vec<u8>>) {
    for (end, sep) in bytes.iter().enumerate() {
        if banks.len() >= 16 {
            break;
        }
        if *sep != b'.'
            || !bytes
                .get(end..end + 5)
                .is_some_and(|s| s.eq_ignore_ascii_case(b".EXB\0"))
        {
            continue;
        }
        let mut start = end;
        while start > 0 && end - start < 12 && bytes[start - 1].is_ascii_graphic() {
            start -= 1;
        }
        if start == end {
            continue;
        }
        if let Some(bank) = bytes.get(start + 256..).and_then(bank) {
            if !banks.iter().any(|v| v == bank) {
                banks.push(bank.to_vec());
            }
        }
    }
}
// A coefficient index is a live mixer parameter when the Y input
// selects COEF. All other bits, including the Y source, must match the
// statically emitted pipeline. Each step gets a distinct parameter slot.
pub fn same_pipeline(a: &[u8], b: &[u8]) -> bool {
    a.len() == SIZE
        && b.len() == SIZE
        && a.as_chunks::<8>()
            .0
            .iter()
            .zip(b.as_chunks::<8>().0)
            .all(|(x, y)| {
                let mask = if x[2] & 0x60 == 0x20 { 0x7e00 } else { 0 };
                (u64::from_be_bytes(*x) ^ u64::from_be_bytes(*y)) & !mask == 0
            })
}
pub fn with_banks(observed: &[Vec<u8>], banks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = vec![];
    for bank in observed.iter().chain(&banks) {
        if out.len() >= 16 {
            break;
        }
        if !out.iter().any(|existing| same_pipeline(existing, bank)) {
            out.push(bank.clone());
        }
    }
    out
}
#[test]
fn packed_program_requires_a_matching_dictionary_and_literals() {
    let mut sound: Vec<u8> = (1..=32).collect();
    let mut bank = vec![0, 0, 0x8f, 127];
    bank.extend(0xd0..=0xdf);
    bank.extend([0x91; 10]);
    bank.extend([0x8f, 255, 0x8f, 229, 0xff, 0]);
    let len = bank.len() as u8;
    bank[1] = len;
    sound.extend(&bank);
    bank[4] = 0xd1;
    sound.extend(bank);
    let mut image = sound[..32].to_vec();
    image.extend([0, 1].repeat(10));
    image.resize(SIZE, 0);
    let banks = packed_banks(&sound, &image);
    assert_eq!(banks.len(), 2);
    assert_eq!(banks[0], image);
    assert_eq!(banks[1][..2], [3, 4]);
    image[33] = 2;
    assert!(packed_banks(&sound, &image).is_empty());
    image[33] = 1;
    sound[0] = 0;
    assert!(packed_banks(&sound, &image).is_empty());
    assert!(Packed::decode(&[0x8f, 255, 0x8f, 255, 0x8f, 255, 0xff]).is_none());
}
#[test]
fn embedded_programs_are_validated_and_deduplicated() {
    let mut data = vec![0; 512];
    data[192..201].copy_from_slice(b"TEST.EXB\0");
    let code = [0, 0, 0x20, 0, 16, 0, 0, 0].repeat(128);
    data.extend_from_slice(&code);
    let mut banks = vec![];
    embedded_banks(&data, &mut banks);
    embedded_banks(&data, &mut banks);
    assert_eq!(banks, vec![code]);
    data[512] = 128;
    embedded_banks(&data, &mut banks);
    assert_eq!(banks.len(), 1);
}

#[test]
fn mixer_parameters_cannot_change_the_pipeline() {
    let mut sound = vec![0; 2048];
    sound[..320].fill(0xff);
    for step in sound[320..320 + SIZE].as_chunks_mut::<8>().0 {
        step[2] = 0xa8;
        step[4] = 0x10;
        step[6] = 6;
    }
    let bank = bank(&sound).unwrap().to_vec();
    let mut base = bank.clone();
    base[0] = 1;
    let mut select = base.clone();
    select[6] = 8;
    let mut altered = base.clone();
    altered[4] = 0;
    altered[14] = 10;
    assert!(same_pipeline(&base, &select));
    assert!(!same_pipeline(&base, &altered));
    select[6] |= 1;
    assert!(!same_pipeline(&base, &select));
    select[6] = 8;
    let out = with_banks(&[base, select, altered], vec![bank.clone()]);
    assert_eq!(out.len(), 3);
    assert!(out.contains(&bank));
}

impl Effects {
    pub fn prepare(
        &mut self,
        r: &[u8],
        compiled: &crate::program::Program,
        n: usize,
        cd_active: bool,
    ) -> bool {
        let send = self.inputs[..n].iter().flatten().any(|&v| v != 0);
        if self.tail == 0 && !send && !(cd_active && compiled.external.iter().any(|&v| v)) {
            return false;
        }
        let current = image(r);
        if self.linked != current {
            self.program = compiled
                .effects
                .iter()
                .position(|bytes| same_pipeline(bytes, current));
            self.linked.clear();
            self.linked.extend_from_slice(current);
        }
        let Some(program) = self.program else {
            // A stopped or replaced program cannot finish the previous echo.
            // Don't report a missing program solely because a tail was active.
            self.tail = 0;
            self.missing |= send || (cd_active && has_external_input(image(r)));
            return false;
        };
        if send || (cd_active && compiled.external[program]) {
            self.tail = 65536;
        }
        if self.tail == 0 {
            return false;
        }
        self.tail = self.tail.saturating_sub(n);
        let reg = |p: usize| u16::from_be_bytes([r[BASE + p], r[BASE + p + 1]]);
        let c = &mut self.cells;
        if c.is_empty() {
            c.resize(RING as usize + 65536, 0)
        }
        c[COUNT as usize] = n as i32;
        c[PROGRAM as usize] = program as i32;
        c[MASK as usize] = (8192 << ((reg(0x402) >> 7) & 3)) - 1;
        for &step in &compiled.coefficients[program] {
            let i = usize::from(step);
            let index = usize::from(current[i * 8 + 6] & 0x7e);
            c[COEF as usize + i] = (reg(0x700 + index) as i16 >> 3) as i32
        }
        for i in 0..32 {
            c[MADRS as usize + i] = i32::from(reg(0x780 + i * 2))
        }
        c[MIXS as usize..OUTPUT as usize].copy_from_slice(self.inputs.as_flattened());
        c[OUTPUT as usize..EXTS as usize].fill(0);
        for (i, pair) in self.cd[..n].iter().enumerate() {
            let start = EXTS as usize + 16 * i;
            c[start] = i32::from(pair[0]);
            c[start + 1] = i32::from(pair[1]);
        }
        self.pending = true;
        true
    }
}
