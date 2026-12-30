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
pub const COEF: u32 = 4;
pub const MADRS: u32 = 68;
pub const TEMP: u32 = 100;
pub const MEMS: u32 = 228;
pub const MIXS: u32 = 260;
pub const OUTPUT: u32 = 308;
pub const EXTS: u32 = 356;
pub const RING: u32 = EXTS + 3 * 16;
#[derive(Default)]
pub struct Effects {
    pub cells: Vec<i32>,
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
// Some drivers select different coefficients in otherwise fixed mixer
// steps. Propagate only observed, sparse selector changes to another bank
// at matching selector sites. Every resulting full image must match at run time.
pub fn with_banks(observed: &[Vec<u8>], banks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut out = observed.to_vec();
    for bank in banks {
        if out.len() >= 16 {
            break;
        }
        if !out.contains(&bank) {
            out.push(bank.clone());
        }
        for base in observed {
            for next in observed {
                if base == next || out.len() >= 16 {
                    continue;
                }
                let mut changes = Vec::new();
                for (k, (a, b)) in base.iter().zip(next).enumerate() {
                    if a == b {
                        continue;
                    }
                    if k % 8 != 6
                        || (a ^ b) & !0x7e != 0
                        || bank[k] != *a
                        || changes.len() >= 4
                        || (base[k - 4] & 0x60) != 0x20
                        || (bank[k - 4] & 0x60) != 0x20
                    {
                        changes.clear();
                        break;
                    }
                    changes.push((k, *b));
                }
                if !changes.is_empty() {
                    let mut variant = bank.clone();
                    for (k, val) in changes {
                        variant[k] = val;
                    }
                    if !out.contains(&variant) {
                        out.push(variant)
                    }
                }
            }
        }
    }
    out
}
#[test]
fn bank_mixer_variants_only_change_observed_coefficient_bytes() {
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
    let out = with_banks(&[base, select, altered], vec![bank.clone()]);
    let mut expected = bank;
    expected[6] = 8;
    assert_eq!(out.len(), 5);
    assert!(out.contains(&expected));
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
        let Some(program) = compiled.effects.iter().position(|bytes| bytes == image(r)) else {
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
        for i in 0..64 {
            c[COEF as usize + i] = (reg(0x700 + i * 2) as i16 >> 3) as i32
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
