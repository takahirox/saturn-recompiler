use crate::emit;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

pub struct Driver {
    pub image: Vec<u8>,
    pub layout: Vec<(u8, bool)>,
    pub base: usize,
}
#[derive(Default)]
pub struct Program {
    pub drivers: Vec<Driver>,
    pub audio_bytes: usize,
    pub dsp: Vec<crate::dsp::Image>,
    pub effects: Vec<Vec<u8>>,
    pub external: Vec<bool>,
    pub coefficients: Vec<Vec<u8>>,
    pub spins: Vec<Spin>,
    pub(crate) blocks: Vec<(Vec<u16>, usize)>,
    variants: HashMap<usize, (u32, usize, u16)>,
    copies: HashMap<usize, Vec<(usize, usize)>>,
    pub(crate) entries: Vec<u32>,
    pub(crate) validated: Vec<u8>,
    aliases: Vec<u32>,
    originals: Vec<u8>,
    reverse: Vec<Vec<u32>>,
    pub program_id: [u8; 32],
    pub key: [u8; 32],
}
// Only the indicated suffix of an already verified block can be folded.
// Record every output register needed to finish a full turn without
// executing its final iteration. The address and mask must be invariant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spin {
    None,
    Count(u8),
    Poll(u8),
    MaskedPoll {
        addr: u8,
        mask: u8,
    },
    TestAdd {
        value: u8,
        addr: u8,
        mask: u8,
        counter: u8,
        delta: i8,
    },
    Idle,
}
impl Spin {
    fn detect(words: &[u16]) -> Self {
        match words {
            [.., op, 0x8bfd] if op & 0xf0ff == 0x4010 => Self::Count((op >> 8 & 15) as u8),
            [.., op, 0x4011, 0x89fc] if op >> 8 == 0xc4 => Self::Poll(*op as u8),
            // MOV.B @Ra,R0 / AND #mask,R0 / TST R0,R0 / BT loop.
            // Loading through R0 would change the next iteration's address.
            [.., load, and, 0x2008, 0x89fb]
                if load & 0xff0f == 0x6000 && load & 0xf0 != 0 && and >> 8 == 0xc9 =>
            {
                Self::MaskedPoll {
                    addr: (load >> 4 & 15) as u8,
                    mask: *and as u8,
                }
            }
            // MOV.B @Ra,Rv / TST Rm,Rv / BT/S loop / ADD #k,Rc.
            // The delay slot can advance a free-running counter only if
            // neither the address nor the loop condition depends on it.
            [.., load, test, 0x8dfc, add]
                if load & 0xf00f == 0x6000 && test & 0xf00f == 0x2008 && add >> 12 == 7 =>
            {
                let addr = (load >> 4 & 15) as u8;
                let value = (load >> 8 & 15) as u8;
                let mask = (test >> 4 & 15) as u8;
                let counter = (add >> 8 & 15) as u8;
                if (test >> 8 & 15) as u8 != value
                    || [addr, mask, counter].contains(&value)
                    || counter == addr
                    || counter == mask
                {
                    Self::None
                } else {
                    Self::TestAdd {
                        value,
                        addr,
                        mask,
                        counter,
                        delta: *add as i8,
                    }
                }
            }
            [.., 0xaffe, 9] => Self::Idle,
            _ => Self::None,
        }
    }
}
pub const BIOS: usize = 0;
pub const LOW: usize = 0x80000;
pub const HIGH: usize = 0x180000;
pub const END: usize = 0x280000;
pub const CODE_END: usize = END + 0x80000;
pub fn code(a: u32) -> Option<usize> {
    let x = a as usize & 0x07ffffff;
    Some(match x {
        0..=0xfffff => x & 0x7ffff,
        0x200000..=0x2fffff => LOW + (x & 0xfffff),
        0x5c00000..=0x5c7ffff => END + (x & 0x7ffff),
        0x6000000..=0x7ffffff => HIGH + (x & 0xfffff),
        _ => return None,
    })
}
// The common path links a few words at a time. Constant-width equality
// lowers to integer loads in Wasm, including unaligned block entries.
// Never compare outside the translated suffix, which may end at a patch.
#[inline(always)]
pub fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    debug_assert_eq!(a.len(), b.len());
    let word = |v: &[u8]| u64::from_ne_bytes(v[..8].try_into().unwrap());
    match a.len() {
        2 => u16::from_ne_bytes(a.try_into().unwrap()) == u16::from_ne_bytes(b.try_into().unwrap()),
        4 => u32::from_ne_bytes(a.try_into().unwrap()) == u32::from_ne_bytes(b.try_into().unwrap()),
        6 => a[..4] == b[..4] && a[4..6] == b[4..6],
        8 => word(a) == word(b),
        n @ 9..=16 => word(a) == word(b) && word(&a[n - 8..]) == word(&b[n - 8..]),
        n @ 17..=24 => {
            word(a) == word(b)
                && word(&a[8..]) == word(&b[8..])
                && word(&a[n - 8..]) == word(&b[n - 8..])
        }
        _ => a == b,
    }
}
// Some programs install a short routine from a pointer table by copying
// consecutive longwords into a code slot. Split the destination and the
// candidate sources at analysis time so a block cannot straddle the slot.
// Only the already translated, byte-identical routines can be linked.
fn copy_boundaries(
    base: usize,
    words: &[u16],
    copies: &mut HashMap<usize, Vec<(usize, usize)>>,
) -> Vec<usize> {
    let mut cuts = Vec::new();
    if base >= CODE_END || base & 1 != 0 {
        return cuts;
    }
    let ptr = |at: usize| -> Option<usize> {
        let raw = ((*words.get(at)? as u32) << 16) | *words.get(at + 1)? as u32;
        let local = code(raw)?.checked_sub(base)?;
        (local & 1 == 0 && local / 2 < words.len()).then_some(local / 2)
    };
    let literal = |i: usize| -> Option<usize> {
        let op = words[i];
        if op >> 12 != 13 {
            return None;
        }
        let slot = ((base + 2 * i) & !3) + 4 + 4 * (op as usize & 255);
        ptr((slot - base) / 2)
    };
    for (i, &load) in words.iter().enumerate() {
        if load & 0xf00f != 0x5000 || i < 2 || i + 5 >= words.len() {
            continue;
        }
        let store = words[i + 1];
        if store & 0xf00f != 0x1000 || (load >> 8) & 15 != (store >> 4) & 15 {
            continue;
        }
        let dest = words[i - 1];
        if dest >> 12 != 13 || dest & 0xf00 != store & 0xf00 {
            continue;
        }
        let Some(dst) = literal(i - 1) else {
            continue;
        };
        let mut count = 1;
        while count < 16
            && i + count * 2 + 1 < words.len()
            && words[i + count * 2] == load | count as u16
            && words[i + count * 2 + 1] == store | count as u16
        {
            count += 1;
        }
        if count < 3 {
            continue;
        }
        let length = count * 2;
        // Look for a PC-relative table base loaded into the source register.
        let Some(table) = (i.saturating_sub(12)..i - 1)
            .rev()
            .filter(|&j| words[j] & 0xff00 == 0xd000 | ((load & 0xf0) << 4))
            .find_map(literal)
        else {
            continue;
        };
        let mark = cuts.len();
        for entry in (table..words.len()).step_by(2).take(64) {
            let Some(src) = ptr(entry) else {
                break;
            };
            if src + length > words.len() {
                break;
            }
            cuts.extend([src, src + length]);
        }
        if cuts.len() - mark < 4 {
            cuts.truncate(mark);
            continue;
        }
        if dst + length > words.len() {
            cuts.truncate(mark);
            continue;
        }
        for pair in cuts[mark..].as_chunks::<2>().0 {
            copies
                .entry(base + dst * 2)
                .or_default()
                .push((base + pair[0] * 2, length * 2));
        }
        cuts.extend([dst, dst + length]);
    }
    cuts.sort_unstable();
    cuts.dedup();
    cuts
}
#[test]
fn branch_variant_requires_pointer_and_unchanged_target() {
    let mut bytes = vec![0xe0, 7, 0x8b, 2, 0, 9, 0, 9, 6, 0, 0, 2];
    for referenced in [true, false] {
        if !referenced {
            bytes[11] = 4;
        }
        let mut p = Program::new(&[(HIGH, &bytes)], vec![], &[], &[]);
        let mut ram = vec![0; CODE_END + 40];
        ram[HIGH..HIGH + bytes.len()].copy_from_slice(&bytes);
        let original = p.resolve(HIGH, &ram).unwrap();
        ram[HIGH + 2] = 0x89;
        let alt = p.resolve(HIGH, &ram);
        assert_eq!(alt.is_some(), referenced);
        assert_ne!(alt, Some(original));
        ram[HIGH + 3] ^= 1;
        assert_eq!(p.resolve(HIGH, &ram), None);
    }
}
#[test]
fn unrolled_copy_uses_only_static_table_entries() {
    let mut words = vec![9u16; 96];
    // PC-relative literals at byte 32 and 36 identify the table and slot.
    words[..10].copy_from_slice(&[
        0xd207, 0x032e, 0xd407, 0x5020, 0x1400, 0x5021, 0x1401, 0x5022, 0x1402, 9,
    ]);
    for (at, addr) in [(16, 48), (18, 80), (24, 112), (26, 144)] {
        words[at] = 0x600;
        words[at + 1] = addr;
    }
    words[56..62].fill(0x7101);
    words[72..78].fill(0x7202);
    assert_eq!(
        copy_boundaries(HIGH, &words, &mut HashMap::new()),
        [40, 46, 56, 62, 72, 78]
    );
    let bytes: Vec<u8> = words.into_iter().flat_map(u16::to_be_bytes).collect();
    let mut p = Program::new(&[(HIGH, &bytes)], vec![], &[], &[]);
    let mut ram = vec![0; CODE_END + 40];
    ram[HIGH..HIGH + bytes.len()].copy_from_slice(&bytes);
    let dst = HIGH + 80;
    for src in [112, 144] {
        ram[dst..dst + 12].copy_from_slice(&bytes[src..src + 12]);
        assert_eq!(p.resolve(dst - 2, &ram).unwrap() & 31, 1);
        assert_eq!(p.resolve(dst, &ram).unwrap() & 31, 6);
        ram[dst + 11] ^= 1;
        assert_eq!(p.resolve(dst, &ram), None);
    }
}
// Find word copies into an instruction slot. The table is either local
// (MOVA and a masked index), or loaded from a second pointer literal.
fn patch_table(offset: usize, s: &[u8], bytes: &[u8]) -> Option<(usize, usize, usize)> {
    let relative = |at: usize| ((offset + at + 4) & !3) + 4 * usize::from(s[at + 1]);
    let pointer = |at| {
        let pos = relative(at);
        let raw = u32::from_be_bytes(bytes.get(pos..pos + 4)?.try_into().ok()?);
        code(raw).filter(|p| (LOW..END).contains(p) && p & 1 == 0)
    };
    // AND #mask,R0 / MOV R0,Ri / SHLL Ri / MOVA table,R0 /
    // MOV.W @(R0,Ri),Rv / MOV.L literal,R0 / MOV.W Rv,@R0.
    if s[0] == 0xc9
        && matches!(s[1], 1 | 3 | 7 | 15)
        && s[2] >> 4 == 6
        && s[3] == 3
        && s[4] == (0x40 | (s[2] & 15))
        && s[5] == 0
        && s[6] == 0xc7
        && s[8] >> 4 == 0
        && s[9] == ((s[2] << 4) | 13)
        && s[10] == 0xd0
        && s[12] == 0x20
        && s[13] == ((s[8] << 4) | 1)
    {
        return Some((pointer(10)?, relative(6), 2 * (1 + usize::from(s[1]))));
    }
    // MOV.L dst,Rd / MOV.L table,R0 / ADD Ri,Ri /
    // MOV.W @(R0,Ri),R0 / MOV.W R0,@Rd. Limit this form to
    // four choices, with a NOP slot at the end of the table.
    if s[0] >> 4 == 13
        && s[2] == 0xd0
        && s[4] >> 4 == 3
        && s[5] == ((s[4] << 4) | 12)
        && s[6] == 0
        && s[7] == ((s[4] << 4) | 13)
        && s[8] == (0x20 | (s[0] & 15))
        && s[9] == 1
    {
        let dst = pointer(0)?;
        let src = pointer(2)?;
        return Some((dst, src, 0));
    }
    None
}
// Compile the surrounding code for each possible table value. Relocated
// modules can be page aligned at multiple addresses. Require that the
// original word occurs in the table and use the ordinary exact linker.
fn table_patches(base: usize, bytes: &[u8], out: &mut Vec<Vec<u8>>) {
    for (offset, s) in bytes.windows(14).enumerate().step_by(2) {
        if out.len() >= 128 {
            break;
        }
        let Some((dst, start, len)) = patch_table(offset, s, bytes) else {
            continue;
        };
        let first = if base >= CODE_END {
            dst & 4095
        } else if dst >= base {
            dst - base
        } else {
            continue;
        };
        for at in (first..bytes.len().saturating_sub(1)).step_by(if base >= CODE_END {
            4096
        } else {
            bytes.len()
        }) {
            let table = if len == 0 {
                let Some(pos) = (at + start).checked_sub(dst) else {
                    continue;
                };
                let Some(words) = bytes.get(pos..pos + 8) else {
                    continue;
                };
                if !words.ends_with(&[0, 9]) {
                    continue;
                }
                words
            } else {
                let Some(words) = bytes.get(start..start + len) else {
                    continue;
                };
                words
            };
            let original = &bytes[at..at + 2];
            if !table.as_chunks::<2>().0.iter().any(|w| w == original) {
                continue;
            }
            let lo = at.saturating_sub(32);
            let hi = (at + 36).min(bytes.len()) & !1;
            for op in table.as_chunks::<2>().0 {
                if op == original {
                    continue;
                }
                let mut variant = bytes[lo..hi].to_vec();
                variant[at - lo..at - lo + 2].copy_from_slice(op);
                if !out.contains(&variant) {
                    out.push(variant);
                }
                if out.len() == 128 {
                    return;
                }
            }
        }
    }
}

#[test]
fn link_only_values_from_an_indexed_word_table() {
    let mut image = vec![0; 128];
    image[..14].copy_from_slice(&[
        0xc9, 1, 0x63, 3, 0x43, 0, 0xc7, 6, 0x04, 0x3d, 0xd0, 7, 0x20, 0x41,
    ]);
    image[32..36].copy_from_slice(&[0x61, 0x23, 0x31, 0x2c]);
    image[40..44].copy_from_slice(&0x06000044u32.to_be_bytes());
    image[64..74].copy_from_slice(&[0x60, 0x23, 0x70, 1, 0x61, 0x23, 0, 11, 0, 9]);
    for base in [HIGH, CODE_END + 2] {
        let mut p = Program::new(&[(base, &image)], vec![], &[], &[]);
        let mut ram = vec![0; CODE_END + 40];
        ram[HIGH..HIGH + 128].copy_from_slice(&image);
        let before = p.resolve(HIGH + 64, &ram).unwrap();
        ram[HIGH + 68..HIGH + 70].copy_from_slice(&image[34..36]);
        assert_ne!(before, p.resolve(HIGH + 64, &ram).unwrap());
        ram[HIGH + 69] ^= 1;
        assert_eq!(p.resolve(HIGH + 64, &ram), None);
    }
}

#[test]
fn indexed_word_copy_from_relocated_pointer_pair() {
    let mut image = vec![0; 128];
    image[..10].copy_from_slice(&[0xd2, 9, 0xd0, 10, 0x34, 0x4c, 0, 0x4d, 0x22, 1]);
    image[32..40].copy_from_slice(&[0x62, 0x73, 0x32, 0x7c, 0x22, 0x7a, 0, 9]);
    image[40..44].copy_from_slice(&0x06000044u32.to_be_bytes());
    image[44..48].copy_from_slice(&0x06000020u32.to_be_bytes());
    image[64..74].copy_from_slice(&[0x60, 0x23, 0x70, 1, 0, 9, 0, 11, 0, 9]);
    let mut patches = vec![];
    table_patches(CODE_END, &image, &mut patches);
    assert_eq!(patches.len(), 3);
    image[9] = 0;
    patches.clear();
    table_patches(CODE_END, &image, &mut patches);
    assert!(patches.is_empty());
}
#[test]
fn return_checks_delay_slot_but_not_adjacent_variables() {
    let bytes = [0, 11, 0, 9, 0, 0, 0, 0];
    let mut p = Program::new(&[(CODE_END, &bytes)], vec![], &[], &[]);
    let mut ram = vec![0; CODE_END + 40];
    ram[HIGH..HIGH + 4].copy_from_slice(&bytes[..4]);
    ram[HIGH + 4] = 1;
    assert_eq!(p.resolve(HIGH, &ram).unwrap() & 31, 2);
    ram[HIGH + 3] = 8;
    assert_eq!(p.resolve(HIGH, &ram), None);
}

impl Program {
    pub fn new(
        parts: &[(usize, &[u8])],
        drivers: Vec<Vec<u8>>,
        dsp: &[crate::dsp::Image],
        effects: &[Vec<u8>],
    ) -> Self {
        let mut size = parts
            .iter()
            .map(|(base, v)| base + v.len())
            .max()
            .unwrap_or(0)
            .max(CODE_END);
        let mut patches = vec![];
        for &(base, bytes) in parts {
            table_patches(base, bytes, &mut patches);
        }
        let mut segments = parts.to_vec();
        for patch in &patches {
            size = (size + 1) & !1;
            segments.push((size, patch));
            size += patch.len();
        }
        let mut p = Self {
            entries: vec![0; size / 2],
            validated: vec![0; END / 256 + 1],
            aliases: vec![0; CODE_END / 2],
            originals: vec![0; size + 40],
            reverse: vec![vec![]; 65536],
            ..Self::default()
        };
        let mut hash = Sha256::new();
        // Preserve the existing replay identifier across code generation
        // changes that leave the guest program and its timing intact.
        hash.update(b"orbit-rust-abi-14");
        p.add_effects(effects);
        hash.update((effects.len() as u32).to_le_bytes());
        for fx in effects {
            hash.update(fx)
        }
        p.dsp = dsp.to_vec();
        hash.update((dsp.len() as u32).to_le_bytes());
        for im in dsp {
            for n in im {
                hash.update(n.to_le_bytes())
            }
        }
        for image in drivers {
            hash.update((image.len() as u32).to_le_bytes());
            hash.update(&image);
            p.add_driver(image);
        }
        let mut known = HashMap::new();
        for (base, bytes) in segments {
            hash.update((base as u32).to_le_bytes());
            hash.update((bytes.len() as u32).to_le_bytes());
            hash.update(bytes);
            p.originals[base..base + bytes.len()].copy_from_slice(bytes);
            let words = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|x| u16::from_be_bytes([x[0], x[1]]))
                .collect::<Vec<_>>();
            let targets: HashSet<_> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|v| u32::from_be_bytes(*v))
                .filter(|addr| addr & 0xd8000001 == 0)
                .filter_map(code)
                .filter(|&addr| addr >= base && addr < base + bytes.len())
                .collect();
            let boundaries = copy_boundaries(base, &words, &mut p.copies);
            let mut next = boundaries.into_iter().peekable();
            let mut at = 0;
            while at < words.len() {
                while next.peek().is_some_and(|&i| i <= at) {
                    next.next();
                }
                let (mut n, mut full) = emit::span(&words[at..]);
                if let Some(&limit) = next.peek() {
                    if limit < at + n {
                        n = limit - at;
                        full = n;
                    }
                }
                let end = (at + full).min(words.len());
                let seq = &words[at..end];
                let id = *known.entry(seq.to_vec()).or_insert_with(|| {
                    let idx = p.blocks.len() as u32;
                    p.blocks.push((seq.to_vec(), n));
                    idx
                });
                for i in 0..n {
                    let pos = base / 2 + at + i;
                    p.entries[pos] = (id << 10) | ((i as u32) << 5) | (end - at - i) as u32;
                    if at + i + 4 <= words.len() && words[at + i] != 0 && words[at + i] != 65535 {
                        p.reverse[words[at + i] as usize].push((2 * pos) as u32)
                    }
                }
                // Emit the common variant of a disabled call with a NOP delay
                // slot. Recognition at link time is still a byte-for-byte check.
                if end - at >= 2 && seq.last() == Some(&9) && seq[seq.len() - 2] & 0xf0ff == 0x400b
                {
                    let mut nop = seq.to_vec();
                    let slot = nop.len() - 2;
                    nop[slot] = 9;
                    let last = nop.len();
                    let alt = *known.entry(nop.clone()).or_insert_with(|| {
                        let id = p.blocks.len() as u32;
                        p.blocks.push((nop, last));
                        id
                    });
                    for i in 0..last {
                        let pos = base / 2 + at + i;
                        p.variants.insert(
                            pos,
                            (
                                (alt << 10) | ((i as u32) << 5) | (last - i) as u32,
                                base + 2 * (end - 2),
                                9,
                            ),
                        );
                    }
                }
                // A pointer to the branch instruction itself permits a
                // loader to reverse a predicate (e.g. polygon winding).
                // Compile both senses now. Keep the displacement immutable.
                let branch = base + 2 * (at + n - 1);
                if matches!(seq[n - 1] >> 8, 0x89 | 0x8b) && targets.contains(&branch) {
                    let mut inverse = seq.to_vec();
                    inverse[n - 1] ^= 0x200;
                    let patch = inverse[n - 1];
                    let alt = *known.entry(inverse.clone()).or_insert_with(|| {
                        let id = p.blocks.len() as u32;
                        p.blocks.push((inverse, n));
                        id
                    });
                    for i in 0..n {
                        let pos = base / 2 + at + i;
                        let entry = (alt << 10) | ((i as u32) << 5) | (n - i) as u32;
                        p.variants.insert(pos, (entry, branch, patch));
                    }
                }
                at += n;
            }
        }
        // Aliases are word aligned. Use the low bit to indicate that
        // this entry requires variant/template checks before an alias.
        for i in p
            .variants
            .keys()
            .copied()
            .chain(p.copies.keys().map(|&p| p / 2))
        {
            if let Some(slot) = p.aliases.get_mut(i) {
                *slot = 1;
            }
        }
        p.spins = p.blocks.iter().map(|(w, _)| Spin::detect(w)).collect();
        p.program_id = hash.finalize().into();
        // The cache key also binds the generated code to the runtime ABI.
        // Version 15 adds direct access to the per-slice CPU fields.
        p.key = Sha256::new()
            .chain_update(b"orbit-rust-abi-16")
            .chain_update(p.program_id)
            .finalize()
            .into();
        p
    }
    pub(crate) fn add_effects(&mut self, effects: &[Vec<u8>]) {
        self.effects = effects.to_vec();
        self.coefficients = effects
            .iter()
            .map(|bytes| {
                bytes
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .enumerate()
                    .filter_map(|(i, word)| (word[2] & 0x60 == 0x20).then_some(i as u8))
                    .collect()
            })
            .collect();
        self.external = effects
            .iter()
            .map(|bytes| crate::fx::has_external_input(bytes))
            .collect();
    }
    pub(crate) fn add_driver(&mut self, image: Vec<u8>) {
        let layout = emit::sound_code::plan(&image);
        let base = self.audio_bytes / 2;
        self.audio_bytes += image.len() & !1;
        self.drivers.push(Driver {
            image,
            layout,
            base,
        });
    }
    pub fn count(&self) -> usize {
        self.blocks.len()
    }
    // One function may represent the same code at several addresses.
    // Record one prediction per exit only when the known targets agree.
    // A packed entry contains the block ID, entry word and suffix length.
    // Spin targets keep their specialized accounting in Machine::link.
    fn edges(&self) -> Vec<[u32; 2]> {
        let mut links = vec![[0; 2]; self.blocks.len()];
        for (pc, &rec) in self.entries[HIGH / 2..END / 2].iter().enumerate() {
            if rec & 1023 >= 32 || rec & 31 == 0 {
                continue;
            }
            let id = (rec >> 10) as usize;
            let (words, n) = &self.blocks[id];
            for (k, delta) in emit::successors(words, *n).iter().enumerate() {
                let Some(dst) = delta.and_then(|d| pc.checked_add_signed(d)) else {
                    continue;
                };
                if dst >= (END - HIGH) / 2 {
                    continue;
                }
                let next = self.entries[HIGH / 2 + dst];
                if next & 31 == 0 || self.spins[(next >> 10) as usize] != Spin::None {
                    continue;
                }
                let slot = &mut links[id][k];
                if *slot == 0 {
                    *slot = next;
                } else if *slot != next {
                    *slot = u32::MAX;
                }
            }
        }
        for slot in links.iter_mut().flatten() {
            if *slot == u32::MAX {
                *slot = 0;
            }
        }
        links
    }
    pub fn compile(&self) -> Vec<u8> {
        emit::compile(
            &self
                .blocks
                .iter()
                .map(|(words, n)| (words.as_slice(), *n))
                .collect::<Vec<_>>(),
            &self.edges(),
            &self.drivers,
            self.audio_bytes,
            &self.dsp,
            &self.effects,
        )
    }
    #[inline(always)]
    pub fn invalidate(&mut self, offset: usize, width: usize) {
        self.validated[offset >> 8] = 0;
        if (offset & 255) + width > 256 {
            self.validated[(offset >> 8) + 1] = 0;
        }
    }
    pub fn invalidate_all(&mut self) {
        self.validated.fill(0);
    }
    // Only ordinary work RAM participates. Check a whole page on the
    // first instruction fetch after a write. Mixed code/data pages and
    // blocks spanning a page boundary keep the exact per-entry check.
    #[inline(always)]
    pub fn link(&mut self, pos: usize, ram: &[u8]) -> Option<u32> {
        if (LOW..END).contains(&pos) {
            let page = pos >> 8;
            let state = &mut self.validated[page];
            if *state == 0 {
                let span = page * 256..(page + 1) * 256;
                *state = if self.originals[span.clone()] == ram[span] {
                    1
                } else {
                    2
                };
            }
            if *state == 1 {
                let rec = self.entries[pos / 2];
                let len = (rec & 31) as usize * 2;
                if len != 0 && (pos & 255) + len <= 256 {
                    return Some(rec);
                }
            }
        }
        self.resolve(pos, ram)
    }
    // Resolve by exact bytes, also for code copied out of ROM. Never decode
    // instructions or create a new block here.
    pub fn resolve(&mut self, pos: usize, ram: &[u8]) -> Option<u32> {
        let rec = self.entries[pos / 2];
        let len = (rec & 31) as usize * 2;
        if len > 0 && same_bytes(&self.originals[pos..pos + len], &ram[pos..pos + len]) {
            return Some(rec);
        }
        let cached = self.aliases[pos / 2];
        if cached & 1 != 0 {
            if let Some(&(alt, at, patch)) = self.variants.get(&(pos / 2)) {
                if pos <= at
                    && at + 2 <= pos + len
                    && self.originals[pos..at] == ram[pos..at]
                    && ram[at..at + 2] == patch.to_be_bytes()
                    && self.originals[at + 2..pos + len] == ram[at + 2..pos + len]
                {
                    return Some(alt);
                }
            }
            if pos < LOW {
                return None;
            }
            if let Some(templates) = self.copies.get(&pos) {
                // Select the complete template before checking shorter suffix
                // aliases. A shared NOP prefix is insufficient to identify it.
                for &(src, bytes) in templates {
                    let rec = self.entries[src / 2];
                    let size = ((rec & 31) as usize * 2).max(bytes);
                    if rec & 31 != 0 && self.originals[src..src + size] == ram[pos..pos + size] {
                        return Some(rec);
                    }
                }
                return None;
            }
        }
        if pos < LOW {
            return None;
        }
        let alias = (cached & !1) as usize;
        if alias != 0 {
            let rec = self.entries[alias / 2];
            let n = (rec & 31) as usize * 2;
            if n != 0 && same_bytes(&self.originals[alias..alias + n], &ram[pos..pos + n]) {
                return Some(rec);
            }
        }
        let first = u16::from_be_bytes([ram[pos], ram[pos + 1]]);
        for &origin in &self.reverse[first as usize] {
            let a = origin as usize;
            let rec = self.entries[a / 2];
            // A complete control transfer and its delay slot already
            // identify the whole translated suffix. The next word may
            // be a live variable. Retain the longer fingerprint for
            // fall-through fragments and never accept a lone word.
            let size = (rec & 31) as usize * 2;
            let len = if (4..8).contains(&size) && {
                let (words, n) = &self.blocks[(rec >> 10) as usize];
                emit::ends_with_transfer(words, *n)
            } {
                size
            } else {
                size.max(8)
            };
            if self.originals[a..a + len] == ram[pos..pos + len] {
                self.aliases[pos / 2] = a as u32 | (cached & 1);
                return Some(rec);
            }
        }
        None
    }
}

// Some BIOS modules are stored as 16-token groups. Decode at analysis
// time; the address-independent blocks can be linked wherever ROM code
// subsequently places the exact same bytes.
pub fn unpack(rom: &[u8]) -> Option<Vec<u8>> {
    if !rom.starts_with(&[0x10, 1]) {
        return None;
    }
    let mut at = 2;
    let word = |i: &mut usize| -> Option<usize> {
        let v = u16::from_be_bytes(rom.get(*i..*i + 2)?.try_into().ok()?);
        *i += 2;
        Some(v as usize)
    };
    let count = word(&mut at)?;
    if count > 4096 {
        return None;
    }
    let mut out = Vec::new();
    for _ in 0..count {
        let flags = word(&mut at)?;
        for bit in 0..16 {
            let code = word(&mut at)?;
            if flags >> bit & 1 != 0 {
                out.extend_from_slice(&(code as u16).to_be_bytes());
                continue;
            }
            let (n, dist) = match code >> 12 {
                0 => (code + 3, 1),
                1 => {
                    let n = 17 + *rom.get(at)? as usize;
                    at += 1;
                    (n, code & 4095)
                }
                x => (x + 1, code & 4095),
            };
            if dist == 0 || dist > out.len() || out.len() + n > 0x40000 {
                return None;
            }
            for _ in 0..n {
                out.push(out[out.len() - dist])
            }
        }
    }
    Some(out)
}

// Segmented PRS bit stream. Only used during offline analysis.
pub fn prs(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    struct Bits<'a> {
        rest: std::slice::Iter<'a, u8>,
        flags: u16,
    }
    impl Bits<'_> {
        fn byte(&mut self) -> Option<usize> {
            self.rest.next().copied().map(usize::from)
        }
        fn bit(&mut self) -> Option<usize> {
            if self.flags == 1 {
                self.flags = self.byte()? as u16 | 256
            }
            let b = self.flags & 1;
            self.flags >>= 1;
            Some(b as usize)
        }
    }
    let mut out = Vec::new();
    let mut stream = Bits {
        rest: data.iter(),
        flags: 1,
    };
    while out.len() < limit {
        if stream.bit()? != 0 {
            out.push(stream.byte()? as u8);
            continue;
        }
        let (n, dist) = if stream.bit()? == 0 {
            (stream.bit()? * 2 + stream.bit()? + 2, 256 - stream.byte()?)
        } else {
            let w = stream.byte()? | (stream.byte()? << 8);
            if w == 0 {
                return Some(out);
            }
            let n = if w & 7 == 0 {
                stream.byte()? + 1
            } else {
                (w & 7) + 2
            };
            (n, 8192 - (w >> 3))
        };
        if dist > out.len() {
            return None;
        }
        for _ in 0..n {
            out.push(out[out.len() - dist])
        }
    }
    Some(out)
}
#[test]
fn prs_overlap() {
    assert_eq!(prs(&[0x51, 1, 255, 0, 0], 4), Some(vec![1; 4]));
    assert_eq!(prs(&[0, 1], 5), None);
}

#[test]
fn short_comparisons_cover_the_entire_suffix() {
    let bytes = [123; 40];
    for len in 1..=34 {
        let mut copy = bytes;
        for i in 0..=len {
            copy[i] ^= 1;
            assert_eq!(same_bytes(&bytes[..len], &copy[..len]), i == len);
            copy[i] ^= 1;
        }
    }
}
#[test]
fn masked_poll_requires_an_invariant_pointer_and_exact_back_edge() {
    let op = [0x6030, 0xc940, 0x2008, 0x89fb];
    assert_eq!(Spin::detect(&op), Spin::MaskedPoll { addr: 3, mask: 64 });
    for (i, bad) in [
        (0, 0x6000),
        (0, 0x6034),
        (0, 0x6130),
        (1, 0xca40),
        (2, 0x2018),
        (3, 0x89fc),
    ] {
        let mut other = op;
        other[i] = bad;
        assert_eq!(Spin::detect(&other), Spin::None);
    }
}

#[test]
fn independent_delay_slot_counter() {
    let op = [0x6340, 0x2358, 0x8dfc, 0x76ff];
    assert_eq!(
        Spin::detect(&op),
        Spin::TestAdd {
            value: 3,
            addr: 4,
            mask: 5,
            counter: 6,
            delta: -1
        }
    );
    for (index, word) in [
        (0, 0x6330),
        (1, 0x2338),
        (1, 0x2258),
        (2, 0x8dfb),
        (3, 0x7301),
        (3, 0x7401),
        (3, 0x7501),
    ] {
        let mut conflict = op;
        conflict[index] = word;
        assert_eq!(Spin::detect(&conflict), Spin::None);
    }
}

#[test]
fn page_validation_never_covers_another_page() {
    let mut bytes = vec![0; 512];
    bytes[254..262].copy_from_slice(&[0xe1, 11, 0xe2, 22, 0xaf, 0xfe, 0, 9]);
    let mut p = Program::new(&[(HIGH + 254, &bytes[254..262])], vec![], &[], &[]);
    let mut ram = vec![0; CODE_END + 40];
    ram[HIGH..HIGH + 512].copy_from_slice(&bytes);
    let start = HIGH + 254;
    assert!(p.link(start, &ram).is_some());
    assert!(p.link(start + 2, &ram).is_some());
    assert_eq!(&p.validated[HIGH / 256..HIGH / 256 + 2], &[1, 1]);
    p.invalidate(start + 2, 2);
    ram[start + 2] = 0x12;
    assert_eq!(p.link(start, &ram), None);
    assert_eq!(p.link(start + 2, &ram), None);
    ram[start + 2] = 0xe2;
    p.invalidate(start, 4);
    assert_eq!(&p.validated[HIGH / 256..HIGH / 256 + 2], &[0, 0]);
    assert!(p.link(start + 2, &ram).is_some());
    p.invalidate_all();
    assert_eq!(p.validated[HIGH / 256 + 1], 0);
}

#[test]
fn direct_calls_require_consistent_targets_and_preserve_poll_folding() {
    let image = |target: u16| {
        [0xa000u16, 9, target, 0x2102, 0xaffe, 9]
            .into_iter()
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>()
    };
    let one = image(0xe001);
    let two = image(0xe002);
    let p = Program::new(&[(HIGH, &one)], vec![], &[], &[]);
    let edges = p.edges();
    let target = p.entries[HIGH / 2 + 2];
    assert_eq!(edges[0], [target, 0]);
    assert_eq!(edges[(target >> 10) as usize], [0, 0]);
    let p = Program::new(&[(HIGH, &one), (HIGH + 32, &two)], vec![], &[], &[]);
    assert_eq!(p.edges()[0], [0, 0]);
}
