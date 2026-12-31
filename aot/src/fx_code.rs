//! Compile SCSP microprograms into unrolled multiply-accumulate pipelines.
//! The outer loop processes the 2 or 3 sample pairs of a scan line.
use super::*;
use crate::fx::*;
const SAMPLE: u32 = 1;
const SUM: u32 = 2;
const SHIFTED: u32 = 3;
const INPUT: u32 = 4;
const FRAC: u32 = 5;
const YREG: u32 = 6;
const ADDR: u32 = 7;
const DELAY: u32 = 8;
const DELAY2: u32 = 9;
const CELL: u32 = 10;
const MULX: u32 = 11;
const MULY: u32 = 12;
const ADD: u32 = 13;
fn temp(f: &mut Function, index: u32) {
    w!(f;{LocalGet(0)} [DEC] (index) I32Add (127) I32And (2) I32Shl I32Add)
}
fn sample(f: &mut Function) {
    w!(f;{LocalGet(0)} {LocalGet(SAMPLE)} (6) I32Shl I32Add)
}
fn step(f: &mut Function, index: u32, [a, b, c, d]: [u32; 4]) {
    let input = b >> 6 & 63;
    match input {
        0..=31 => w!(f;[MEMS+input]),
        32..=47 => {
            sample(f);
            w!(f;{I32Load(mem(MIXS+input-32))} (4) I32Shl)
        }
        48..=49 => {
            sample(f);
            w!(f;{I32Load(mem(EXTS+input-48))} (8) I32Shl)
        }
        _ => w!(f;(0)),
    }
    w!(f;(8) I32Shl (8) I32ShrS {LocalSet(INPUT)});
    if b & 32 != 0 {
        set!(f,MEMS+(b&31);{LocalGet(DELAY2)});
        if b & 31 == input {
            w!(f;{LocalGet(DELAY2)} {LocalSet(INPUT)})
        }
    }
    w!(f;{LocalGet(DELAY)} {LocalSet(DELAY2)});
    let tra = a >> 8 & 127;
    if c & 2 != 0 {
        w!(f;(0))
    } else {
        if c & 4 != 0 {
            w!(f;(0))
        }
        if c & 1 != 0 {
            w!(f;{LocalGet(SUM)})
        } else {
            temp(f, tra);
            w!(f;{I32Load(mem(TEMP))})
        }
        if c & 4 != 0 {
            w!(f;I32Sub)
        }
    }
    w!(f;{LocalSet(ADD)});
    if b & 0x8000 != 0 {
        w!(f;{LocalGet(INPUT)})
    } else {
        temp(f, tra);
        w!(f;{I32Load(mem(TEMP))})
    }
    w!(f;{LocalSet(MULX)});
    match b >> 13 & 3 {
        0 => w!(f;{LocalGet(FRAC)}),
        1 => w!(f;[COEF+index]),
        2 => w!(f;{LocalGet(YREG)} (11) I32ShrS),
        _ => w!(f;{LocalGet(YREG)} (4) I32ShrU (4095) I32And),
    }
    w!(f;{LocalSet(MULY)});
    if c & 8 != 0 {
        w!(f;{LocalGet(INPUT)} {LocalSet(YREG)})
    }
    // The shifter consumes the accumulator from the preceding step.
    let mode = c >> 4 & 3;
    w!(f;{LocalGet(SUM)});
    if mode == 1 || mode == 2 {
        w!(f;(1) I32Shl)
    }
    if mode <= 1 {
        w!(f;{LocalSet(SHIFTED)} (8388607) {LocalGet(SHIFTED)} {LocalGet(SHIFTED)} (8388607) I32GtS Select
          {LocalSet(SHIFTED)} (-8388608) {LocalGet(SHIFTED)} {LocalGet(SHIFTED)} (-8388608) I32LtS Select)
    } else {
        w!(f;(8) I32Shl (8) I32ShrS)
    }
    w!(f;{LocalSet(SHIFTED)}
    {LocalGet(MULX)} I64ExtendI32S {LocalGet(MULY)} I64ExtendI32S I64Mul {I64Const(12)} I64ShrS I32WrapI64
    {LocalGet(ADD)} I32Add (6) I32Shl (6) I32ShrS {LocalSet(SUM)});
    if a & 128 != 0 {
        temp(f, a & 127);
        w!(f;{LocalGet(SHIFTED)} {I32Store(mem(TEMP))})
    }
    if c & 64 != 0 {
        w!(f;{LocalGet(SHIFTED)});
        if mode != 3 {
            w!(f;(11) I32ShrU)
        }
        w!(f;(if mode==3{4095}else{8191}) I32And {LocalSet(FRAC)})
    }
    if c & 0x6000 != 0 {
        // Private delay line, retained at 24 bits. External accesses to
        // sound RAM and the chip's packed floating format are not modeled.
        w!(f;[MADRS+(d>>2&31)]);
        if c & 0x8000 == 0 {
            w!(f;[DEC] I32Add)
        }
        if d & 2 != 0 {
            w!(f;{LocalGet(ADDR)} I32Add)
        }
        if d & 1 != 0 {
            w!(f;(1) I32Add)
        }
        if c & 0x8000 == 0 {
            w!(f;[MASK])
        } else {
            w!(f;(65535))
        }
        w!(f;I32And (2) I32Shl {LocalGet(0)} I32Add {LocalSet(CELL)});
        if c & 0x2000 != 0 {
            w!(f;{LocalGet(CELL)} {I32Load(mem(RING))} {LocalSet(DELAY)})
        }
        if c & 0x4000 != 0 {
            w!(f;{LocalGet(CELL)} {LocalGet(SHIFTED)} {I32Store(mem(RING))})
        }
    }
    if c & 128 != 0 {
        if mode == 3 {
            w!(f;{LocalGet(SHIFTED)} (12) I32ShrS)
        } else {
            w!(f;{LocalGet(INPUT)} (16) I32ShrS)
        }
        w!(f;(4095) I32And {LocalSet(ADDR)})
    }
    if c & 4096 != 0 {
        let reg = OUTPUT + (c >> 8 & 15);
        sample(f);
        sample(f);
        w!(f;{I32Load(mem(reg))} {LocalGet(SHIFTED)} (8) I32ShrS I32Add I32Extend16S {I32Store(mem(reg))})
    }
}
pub fn render(programs: &[Vec<u8>]) -> Function {
    let mut f = Function::new([(13, I32)]);
    for (i, program) in programs.iter().enumerate() {
        w!(f;[PROGRAM] (i) I32Eq {If(BlockType::Empty)} {Loop(BlockType::Empty)});
        for t in [SUM, FRAC, YREG, ADDR, DELAY, DELAY2] {
            w!(f;(0) {LocalSet(t)})
        }
        for (index, word) in program.as_chunks::<8>().0.iter().enumerate() {
            step(
                &mut f,
                index as u32,
                std::array::from_fn(|i| {
                    u32::from(u16::from_be_bytes([word[2 * i], word[2 * i + 1]]))
                }),
            )
        }
        set!(f,DEC;[DEC] (1) I32Sub (65535) I32And);
        w!(f;{LocalGet(SAMPLE)} (1) I32Add {LocalTee(SAMPLE)} [COUNT] I32LtU {BrIf(0)} End Return End);
    }
    w!(f;End);
    f
}
