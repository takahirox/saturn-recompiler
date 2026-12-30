//! Generate a Wasm function per SCU DSP program word. All bus selections,
//! operations, immediates, increments and DMA directions are resolved here.
use super::*;
use crate::dsp::{DATA, FLAGS, HALT, NEXT};
const RX: u32 = 4;
const P: u32 = 5;
const RA: u32 = 6;
const WA: u32 = 7;
const RY: u32 = 8;
const AC: u32 = 9;
const LOP: u32 = 10;
const TOP: u32 = 11;
const CT: u32 = 12;
const PH: u32 = 16;
const AH: u32 = 20;
const A: u32 = 1;
const B: u32 = 2;
const D: u32 = 3;
const TARGET: u32 = 4;
const RESULT: u32 = 5;
fn index(f: &mut Function, b: u32) {
    w!(f;{LocalGet(0)} [CT+b] (2) I32Shl I32Add)
}
fn inc(f: &mut Function, b: u32) {
    set!(f,CT+b;[CT+b] (1) I32Add (63) I32And)
}
fn source(f: &mut Function, n: u32, update: &mut u32) {
    match n {
        0..=7 => {
            let b = n & 3;
            index(f, b);
            w!(f;{I32Load(mem(DATA+64*b))});
            if n >= 4 {
                *update |= 1 << b
            }
        }
        9 => w!(f;{LocalGet(RESULT)} I32WrapI64),
        10 => w!(f;{LocalGet(RESULT)} {I64Const(16)} I64ShrU I32WrapI64),
        _ => {
            set!(f,HALT;(3));
            w!(f;(0))
        }
    }
}
fn store(f: &mut Function, n: u32, immediate: bool, pc: u32, update: &mut u32) {
    match n {
        0..=3 => {
            index(f, n);
            w!(f;{LocalGet(D)} {I32Store(mem(DATA+64*n))});
            *update |= 1 << n
        }
        RX => set!(f,RX;{LocalGet(D)}),
        P => {
            set!(f,P;{LocalGet(D)});
            set!(f,PH;{LocalGet(D)} (31) I32ShrS)
        }
        RA | WA => set!(f,n;{LocalGet(D)} (0x1ffffff) I32And),
        LOP => set!(f,n;{LocalGet(D)} (4095) I32And),
        TOP if immediate => {
            set!(f,TOP;((pc+1)&255));
            set!(f,NEXT;{LocalGet(D)} (255) I32And)
        }
        TOP => set!(f,TOP;{LocalGet(D)} (255) I32And),
        12..=15 => {
            set!(f,n;{LocalGet(D)} (63) I32And);
            *update &= !(1 << (n - CT))
        }
        _ => set!(f,HALT;(3)),
    }
}
fn condition(f: &mut Function, c: u32) {
    let mask = match c & 15 {
        1 => 2,
        2 => 1,
        3 => 3,
        4 => 4,
        8 => 0,
        _ => {
            set!(f,HALT;(3));
            0
        }
    };
    w!(f;[FLAGS] (mask) I32And);
    if c & 32 == 0 {
        w!(f;I32Eqz)
    }
    w!(f;{If(BlockType::Empty)})
}
fn wide(f: &mut Function, lo: u32, hi: u32) {
    w!(f;[lo] I64ExtendI32U [hi] (65535) I32And I64ExtendI32U {I64Const(32)} I64Shl I64Or)
}
fn alu(f: &mut Function, op: u32) {
    let bits = if op == 6 { 48 } else { 32 };
    match op {
        0 => wide(f, AC, AH),
        1..=3 => {
            w!(f;[AC] [P] {match op{1=>I32And,2=>I32Or,_=>I32Xor}} I64ExtendI32U)
        }
        4 | 5 => w!(f;[AC] I64ExtendI32U [P] I64ExtendI32U {if op==4{I64Add}else{I64Sub}}),
        6 => {
            wide(f, AC, AH);
            wide(f, P, PH);
            w!(f;I64Add)
        }
        8 | 9 | 10 | 11 | 15 => {
            w!(f;[AC] (if op==15{8}else{1}) {match op{8=>I32ShrS,9=>I32Rotr,10=>I32Shl,_=>I32Rotl}} I64ExtendI32U)
        }
        _ => {
            set!(f,HALT;(3));
            w!(f;{I64Const(0)})
        }
    }
    w!(f;{LocalSet(RESULT)});
    if op == 0 {
        return;
    }
    w!(f;{LocalGet(0)} {LocalGet(RESULT)} {I64Const(bits-1)} I64ShrU I32WrapI64 (1) I32And
 {LocalGet(RESULT)} {I64Const((1i64<<bits)-1)} I64And I64Eqz (1) I32Shl I32Or);
    match op {
        4..=6 => w!(f;{LocalGet(RESULT)} {I64Const(bits)} I64ShrU I32WrapI64 (1) I32And),
        8 | 9 => w!(f;[AC] (1) I32And),
        10 | 11 | 15 => w!(f;[AC] (31) I32ShrU),
        _ => w!(f;(0)),
    }
    w!(f;(2) I32Shl I32Or {I32Store(mem(FLAGS))});
    if bits == 32 {
        w!(f;{LocalGet(RESULT)} I32WrapI64 I64ExtendI32U [AH] I64ExtendI32U {I64Const(32)} I64Shl I64Or {LocalSet(RESULT)})
    }
}
fn operation(f: &mut Function, op: u32, pc: u32, update: &mut u32) {
    alu(f, op >> 26);
    let x = op >> 23 & 7;
    let y = op >> 17 & 7;
    let d = op >> 12 & 3;
    // Latch all parallel reads before mutating any port or counter.
    if x & 4 != 0 || x & 3 == 3 {
        source(f, op >> 20 & 7, update);
        w!(f;{LocalSet(A)})
    }
    if y & 4 != 0 || y & 3 == 3 {
        source(f, op >> 14 & 7, update);
        w!(f;{LocalSet(B)})
    }
    if d == 3 {
        source(f, op & 15, update);
        w!(f;{LocalSet(D)})
    }
    if d == 1 {
        w!(f;(op as i8) {LocalSet(D)})
    }
    if x & 3 == 2 {
        w!(f;[RX] I64ExtendI32S [RY] I64ExtendI32S I64Mul {LocalSet(RESULT+1)});
        set!(f,P;{LocalGet(RESULT+1)} I32WrapI64);
        set!(f,PH;{LocalGet(RESULT+1)} {I64Const(32)} I64ShrS I32WrapI64)
    } else if x & 3 == 3 {
        set!(f,P;{LocalGet(A)});
        set!(f,PH;{LocalGet(A)} (31) I32ShrS)
    }
    if x & 4 != 0 {
        set!(f,RX;{LocalGet(A)})
    }
    if y & 4 != 0 {
        set!(f,RY;{LocalGet(B)})
    }
    match y & 3 {
        1 => {
            set!(f,AC;(0));
            set!(f,AH;(0))
        }
        2 => {
            set!(f,AC;{LocalGet(RESULT)} I32WrapI64);
            set!(f,AH;{LocalGet(RESULT)} {I64Const(32)} I64ShrU I32WrapI64)
        }
        3 => {
            set!(f,AC;{LocalGet(B)});
            set!(f,AH;{LocalGet(B)} (31) I32ShrS)
        }
        _ => (),
    }
    if d & 1 != 0 {
        store(f, op >> 8 & 15, false, pc, update)
    }
}
fn dma(f: &mut Function, op: u32) {
    let out = op & 4096 != 0;
    let reg = if out { WA } else { RA };
    // The read side only uses the second add-mode bit. The write
    // increment is in halfwords, applied after each physical bus beat.
    let mode = (op >> 15 & 7) as usize;
    let step = if out {
        [0, 2, 4, 8, 16, 32, 64, 128][mode]
    } else {
        (mode & 2) * 2
    };
    let b = op >> 8 & 7;
    if b >= 4 {
        set!(f,HALT;(3));
        return;
    }
    if op & 8192 != 0 {
        let mut u = 0;
        source(f, op & 7, &mut u);
        if u != 0 {
            inc(f, op & 3)
        }
        w!(f;(255) I32And)
    } else {
        w!(f;(op&255))
    }
    w!(f;{LocalSet(A)} [reg] (2) I32Shl {LocalSet(B)}
 {Block(BlockType::Empty)} {Loop(BlockType::Empty)} {LocalGet(A)} I32Eqz {BrIf(1)});
    if out {
        index(f, b);
        w!(f;{I32Load(mem(DATA+b*64))} {LocalSet(D)});
        // Sound/video RAM is a 16-bit destination. Split the longword
        // before incrementing. On a 32-bit bus DMA1 overwrites each
        // aligned word twice.
        w!(f;{LocalGet(B)} (0x5a00000) I32Sub (0x5e0000) I32LtU {If(BlockType::Empty)}
             {LocalGet(B)} {LocalGet(D)} (16) I32ShrU (2) {Call(WRITE)}
             {LocalGet(B)} (step) I32Add {LocalTee(B)} {LocalGet(D)} (2) {Call(WRITE)}
             Else {LocalGet(B)} (-4) I32And {LocalGet(D)} (4) {Call(WRITE)} End)
    } else {
        index(f, b);
        w!(f;{LocalGet(B)} (4) {Call(READ)} {I32Store(mem(DATA+b*64))})
    }
    inc(f, b);
    w!(f;{LocalGet(B)} (step) I32Add (0x7ffffff) I32And {LocalSet(B)} {LocalGet(A)} (1) I32Sub {LocalSet(A)} {Br(0)} End End);
    if op & 16384 == 0 {
        set!(f,reg;{LocalGet(B)} (2) I32ShrU)
    }
}
pub fn body(op: u32, pc: u32) -> Function {
    let mut f = Function::new([(4, I32), (2, ValType::I64)]);
    let mut update = 0;
    w!(f;[NEXT] ((pc+1)&255) [NEXT] (256) I32LtU Select {LocalSet(TARGET)});
    set!(f,NEXT;(256));
    match op >> 28 {
        0..=3 => operation(&mut f, op, pc, &mut update),
        8..=11 => {
            let cond = op & 0x2000000 != 0;
            if cond {
                condition(&mut f, op >> 19)
            }
            let shift = if cond { 13 } else { 7 };
            w!(f;(((op<<shift)as i32)>>shift) {LocalSet(D)});
            store(&mut f, op >> 26 & 15, true, pc, &mut update);
            for b in 0..4 {
                if update >> b & 1 != 0 {
                    inc(&mut f, b)
                }
            }
            update = 0;
            if cond {
                w!(f;End)
            }
        }
        12 => dma(&mut f, op),
        13 => {
            let c = op >> 19 & 127;
            if c != 0 {
                condition(&mut f, c)
            }
            set!(f,NEXT;(op&255));
            if c != 0 {
                w!(f;End)
            }
        }
        14 => {
            w!(f;[LOP] {If(BlockType::Empty)});
            if op & 0x8000000 == 0 {
                set!(f,NEXT;[TOP])
            } else {
                set!(f,NEXT;(pc))
            }
            set!(f,LOP;[LOP] (1) I32Sub);
            w!(f;End)
        }
        15 => set!(f,HALT;(1+(op>>27&1))),
        _ => set!(f,HALT;(3)),
    }
    for b in 0..4 {
        if update >> b & 1 != 0 {
            inc(&mut f, b)
        }
    }
    w!(f;{LocalGet(TARGET)} End);
    f
}
