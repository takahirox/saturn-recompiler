//! SH-2 -> Wasm. Every entry has its own statically generated straight-line
//! suffix. No guest instruction words or opcode dispatcher in the runtime ABI.
use std::borrow::Cow;
use wasm_encoder::{Instruction::*, ValType::I32, *};
pub const SR: u32 = 16;
pub const GBR: u32 = 17;
pub const VBR: u32 = 18;
pub const HI: u32 = 19;
pub const LO: u32 = 20;
pub const PR: u32 = 21;
pub const PC: u32 = 22;
pub const ENTRY: u32 = 23;
const BASE: u32 = 1;
const DEST: u32 = 2;
const X: u32 = 3;
const Y: u32 = 4;
const W: u32 = 5;
const READ: u32 = 0;
const WRITE: u32 = 1;
const LINK: u32 = 2;
const DIV: u32 = 3;
const MAC: u32 = 4;
const TRAP: u32 = 5;
const MREAD: u32 = 6;
const MWRITE: u32 = 7;
const PREPARE: u32 = 10;
const STAT: u32 = 11;
const FX_PTR: u32 = 12;
const FINISH_FX: u32 = 13;
// Fixed helper indices follow the runtime imports, preceding the table
// of translated functions. Each group covers byte, word and long accesses.
pub(crate) const HIGH_READ: u32 = FINISH_FX + 1;
const HIGH_WRITE: u32 = HIGH_READ + 3;
const SOUND_READ: u32 = HIGH_WRITE + 3;
const SOUND_WRITE: u32 = SOUND_READ + 3;
const RUN: u32 = SOUND_WRITE + 3;
const INTERLEAVED_CYCLES: i32 = 106;
const SOUND_CYCLES: i32 = 716;

fn mem(r: u32) -> MemArg {
    MemArg {
        offset: 4 * r as u64,
        align: 2,
        memory_index: 0,
    }
}
#[path = "registers.rs"]
mod registers;
use registers::{BlockCode, Registers};
macro_rules! put {
    ($f:ident,[$r:expr]) => {{
        $f.read_reg($r);
    }};
    ($f:ident,($e:expr)) => {{
        $f.instruction(&I32Const($e as i32));
    }};
    ($f:ident,{$e:expr}) => {{
        $f.instruction(&$e);
    }};
    ($f:ident,$i:ident) => {{
        $f.instruction(&$i);
    }};
}
macro_rules! w {($f:ident;$($a:tt)*)=>{{$(put!($f,$a);)*}}}
macro_rules! set {($f:ident,$r:expr;$($a:tt)*)=>{{ $f.begin_write($r); w!($f; $($a)*); $f.write_reg($r); }}}
macro_rules! flag {($f:ident;$($a:tt)*)=>{set!($f,SR;[SR] (-2) I32And $($a)* I32Or)}}
fn branch(op: u16) -> bool {
    matches!(op >> 12, 10 | 11)
        || matches!(op >> 8, 0x89 | 0x8b | 0x8d | 0x8f | 0xc3)
        || matches!(op & 0xf0ff, 0x0003 | 0x0023 | 0x400b | 0x402b)
        || matches!(op, 0xb | 0x2b | 0x1b)
}
fn delayed(op: u16) -> bool {
    branch(op) && !matches!(op >> 8, 0x89 | 0x8b | 0xc3) && op != 0x1b
}
pub fn ends_with_transfer(words: &[u16], n: usize) -> bool {
    let op = words[n - 1];
    branch(op) && (!delayed(op) || n < words.len())
}
pub fn span(words: &[u16]) -> (usize, usize) {
    for (i, &op) in words.iter().take(16).enumerate() {
        // End at every possible store so a code write takes effect before
        // the next instruction, including an in-block modification.
        let store = matches!((op>>12,op&15),(1,_)|(0,4..=6)|(2,0..=2|4..=6)|(4,2|3))
            || matches!(op>>8,0x80|0x81|0xc0..=0xc2|0xcd..=0xcf)
            || op & 0xf0ff == 0x401b;
        if store {
            return (i + 1, i + 1);
        }
        if branch(op) {
            return (i + 1, i + 1 + delayed(op) as usize);
        }
    }
    let n = words.len().min(16);
    (n, n)
}
// The high work RAM window has no bus side effects. Keep reads from
// other regions in the runtime so timers, cache timing and I/O still run.
// Arguments are the effective address and the CPU pointer.
fn reader(size: u32, sound: bool) -> Function {
    use crate::machine::Cpu;
    let base = std::mem::offset_of!(Cpu, ram_base) as u32 / 4;
    let mut f = Function::new([(1, I32)]);
    let at = MemArg { align: 0, ..mem(0) };
    if sound {
        w!(f;{LocalGet(0)} (0xf00000) I32And I32Eqz);
    } else {
        w!(f;{LocalGet(0)} (0xc6000000u32) I32And (0x06000000) I32Eq);
    }
    let mask = if sound { 0x7ffff } else { 0xfffff };
    w!(f;{If(BlockType::Empty)}
        {LocalGet(1)} {I32Load(mem(base))} {LocalGet(0)} (mask) I32And I32Add);
    match size {
        1 => w!(f;{if sound {I32Load8U(at)} else {I32Load8S(at)}}),
        2 => {
            w!(f;{I32Load16U(at)} {LocalTee(2)} (8) I32Shl {LocalGet(2)} (8) I32ShrU I32Or);
            if sound {
                w!(f;(65535) I32And)
            } else {
                w!(f;I32Extend16S)
            }
        }
        4 => w!(f;{I32Load(at)} {LocalTee(2)} (8) I32Rotl (0x00ff00ff) I32And
            {LocalGet(2)} (8) I32Rotr (0xff00ff00u32) I32And I32Or),
        _ => unreachable!(),
    }
    w!(f;Return End {LocalGet(0)} (size) {Call(if sound {MREAD} else {READ})} End);
    f
}

// A single-page store can invalidate its code page and cancel repeated
// polling in place. Crossing a page or observing writes requires the bus.
fn writer(size: u32, sound: bool) -> Function {
    use crate::machine::Cpu;
    use std::mem::offset_of;
    let base = offset_of!(Cpu, ram_base) as u32 / 4;
    let credit = offset_of!(Cpu, credit) as u32 / 4;
    let pages = offset_of!(Cpu, pages) as u32 / 4;
    let mut f = Function::new([(1, I32)]);
    let at = MemArg { align: 0, ..mem(0) };
    w!(f;{Block(BlockType::Empty)});
    if sound {
        // Both halves of the sound RAM window map the same 512 KiB.
        // All SCSP registers still pass through the runtime.
        w!(f;{LocalGet(0)} (0xf00000) I32And {BrIf(0)}
            {LocalGet(0)} (0x7ffff) I32And {LocalSet(3)});
    } else {
        w!(f;
        {LocalGet(0)} (0xc6000000u32) I32And (0x06000000) I32Ne {BrIf(0)}
        {LocalGet(2)} {I32Load(mem(pages))} I32Eqz {BrIf(0)});
        if size > 1 {
            w!(f;{LocalGet(0)} (255) I32And (256-size) I32GtU {BrIf(0)});
        }
        w!(f;{LocalGet(2)} {I32Load(mem(credit))} (0) {I32Store(mem(0))}
        {LocalGet(2)} {I32Load(mem(pages))} {LocalGet(0)} (0xfffff) I32And {LocalTee(3)}
        (8) I32ShrU I32Add (0) {I32Store8(at)});
    }
    w!(f;{LocalGet(2)} {I32Load(mem(base))} {LocalGet(3)} I32Add {LocalGet(1)});
    match size {
        1 => w!(f;{I32Store8(at)}),
        2 => w!(f;(8) I32Shl {LocalGet(1)} (8) I32ShrU (255) I32And I32Or {I32Store16(at)}),
        4 => w!(f;(8) I32Rotl (0x00ff00ff) I32And
            {LocalGet(1)} (8) I32Rotr (0xff00ff00u32) I32And I32Or {I32Store(at)}),
        _ => unreachable!(),
    }
    w!(f;Return End {LocalGet(0)} {LocalGet(1)} (size) {Call(if sound {MWRITE} else {WRITE})} End);
    f
}

fn address(f: &mut BlockCode, base: u32, extra: Option<u32>, disp: i32) {
    w!(f;[base]);
    if let Some(r) = extra {
        w!(f;[r] I32Add)
    }
    if disp != 0 {
        w!(f;(disp) I32Add)
    }
}
fn alu(f: &mut BlockCode, op: u16, delta: i32, slot: bool) -> bool {
    let h = op >> 12;
    let n = (op as u32 >> 8) & 15;
    let m = (op as u32 >> 4) & 15;
    let k = op & 15;
    let b = op as u8 as i32;
    let imm = b as i8 as i32;
    let size = 1 << (k & 3);
    macro_rules! load {
        ($r:expr,$base:expr,$idx:expr,$d:expr,$sz:expr) => {{
            f.begin_write($r);
            address(f, $base, $idx, $d);
            f.load($sz);
            f.write_reg($r);
        }};
    }
    macro_rules! store {($r:expr,$base:expr,$idx:expr,$d:expr,$sz:expr)=>{{
 address(f,$base,$idx,$d);w!(f;[$r]); f.store($sz);
 }}}
    macro_rules! pc4 {()=>{if slot {w!(f;{LocalGet(DEST)} (2) I32Add)}else{w!(f;{LocalGet(BASE)} (delta+4) I32Add)}}}
    let sys = if op & 0xf == 2 || op & 0xf == 6 || op & 0xf == 10 {
        HI + m.min(2)
    } else {
        SR + m.min(2)
    };
    match (h, k) {
        (14, _) => set!(f,n;(imm)),
        (7, _) => set!(f,n;[n] (imm) I32Add),
        (9 | 13, _) => {
            f.begin_write(n);
            pc4!();
            if h == 13 {
                w!(f;(-4) I32And)
            }
            let z = if h == 13 { 4 } else { 2 };
            w!(f;(b*z) I32Add);
            f.load(z as u32);
            f.write_reg(n);
        }
        (1, _) => store!(m, n, None, k as i32 * 4, 4),
        (5, _) => load!(n, m, None, k as i32 * 4, 4),
        (0, 4..=6) => store!(m, n, Some(0), 0, size),
        (0, 12..=14) => load!(n, m, Some(0), 0, size),
        (2, 0..=2) => store!(m, n, None, 0, size),
        (2, 4..=6) => {
            w!(f;[m] {LocalSet(X)});
            set!(f,n;[n] (size) I32Sub);
            w!(f;[n] {LocalGet(X)});
            f.store(size);
        }
        (6, 0..=2 | 4..=6) => {
            load!(n, m, None, 0, size);
            if k >= 4 && n != m {
                set!(f,m;[m] (size) I32Add)
            }
        }
        (6, 3) => set!(f,n;[m]),
        (6, 7) => set!(f,n;[m] (-1) I32Xor),
        (6, 8) => {
            set!(f,n;[m] (-65536) I32And [m] (255) I32And (8) I32Shl I32Or [m] (8) I32ShrU (255) I32And I32Or)
        }
        (6, 9) => set!(f,n;[m] (16) I32Rotl),
        (6, 10) => {
            w!(f;[m] [SR] (1) I32And I32Or {LocalSet(X)});
            set!(f,n;(0) [m] I32Sub [SR] (1) I32And I32Sub);
            flag!(f;{LocalGet(X)} I32Eqz I32Eqz)
        }
        (6, 11) => set!(f,n;(0) [m] I32Sub),
        (6, 12 | 13) => set!(f,n;[m] (if k==12{255}else{65535}) I32And),
        (6, 14) => set!(f,n;[m] I32Extend8S),
        (6, 15) => set!(f,n;[m] I32Extend16S),
        (2, 7) => {
            set!(f,SR;[SR] (-770) I32And [n] (31) I32ShrU (8) I32Shl I32Or [m] (31) I32ShrU (9) I32Shl I32Or [m] [n] I32Xor (31) I32ShrU I32Or)
        }
        (2, 8) => flag!(f;[n] [m] I32And I32Eqz),
        (2, 9..=11) => set!(f,n;[n] [m] {match k{9=>I32And,10=>I32Xor,_=>I32Or}}),
        (2, 12) => {
            w!(f;[m] [n] I32Xor {LocalSet(X)});
            flag!(f;{LocalGet(X)} (0x1010101) I32Sub {LocalGet(X)} (-1) I32Xor I32And (0x80808080u32) I32And I32Eqz I32Eqz)
        }
        (2, 13) => set!(f,n;[n] (16) I32ShrU [m] (16) I32Shl I32Or),
        (2, 14) => set!(f,LO;[n] (65535) I32And [m] (65535) I32And I32Mul),
        (2, 15) => set!(f,LO;[n] I32Extend16S [m] I32Extend16S I32Mul),
        (0, 7) => set!(f,LO;[n] [m] I32Mul),
        (3, 0 | 2 | 3 | 6 | 7) => {
            flag!(f;[n] [m] {match k{0=>I32Eq,2=>I32GeU,3=>I32GeS,6=>I32GtU,_=>I32GtS}})
        }
        (3, 4) => w!(f;{LocalGet(0)} (n) [m] {Call(DIV)}),
        (3, 5 | 13) => {
            let ext = if k == 5 { I64ExtendI32U } else { I64ExtendI32S };
            w!(f;[n] {ext.clone()} [m] {ext} I64Mul {LocalSet(W)});
            set!(f,LO;{LocalGet(W)} I32WrapI64);
            set!(f,HI;{LocalGet(W)} {I64Const(32)} I64ShrU I32WrapI64)
        }
        (3, 8 | 12) => set!(f,n;[n] [m] {if k==8{I32Sub}else{I32Add}}),
        (3, 10 | 14) => {
            let ins = if k == 10 { I64Sub } else { I64Add };
            w!(f;[n] I64ExtendI32U [m] I64ExtendI32U {ins.clone()} [SR] (1) I32And I64ExtendI32U {ins} {LocalSet(W)});
            set!(f,n;{LocalGet(W)} I32WrapI64);
            flag!(f;{LocalGet(W)} {I64Const(32)} I64ShrU I32WrapI64 (1) I32And)
        }
        (3, 11 | 15) => {
            w!(f;[n] {LocalSet(X)} [m] {LocalSet(Y)});
            set!(f,n;[n] [m] {if k==11{I32Sub}else{I32Add}});
            flag!(f;{LocalGet(X)} {LocalGet(Y)} I32Xor (if k==11{0}else{-1}) I32Xor {LocalGet(X)} [n] I32Xor I32And (31) I32ShrU)
        }
        (8, _) => match n {
            0 | 1 => store!(0, m, None, (k as i32) << n, 1 << n),
            4 | 5 => load!(0, m, None, (k as i32) << (n & 1), 1 << (n & 1)),
            8 => flag!(f;[0] (imm) I32Eq),
            _ => return false,
        },
        (12, _) => match n {
            0..=2 => store!(0, GBR, None, b << n, 1 << n),
            4..=6 => load!(0, GBR, None, b << (n & 3), 1 << (n & 3)),
            7 => {
                f.begin_write(0);
                pc4!();
                w!(f;(-4) I32And (b*4) I32Add);
                f.write_reg(0);
            }
            8 => flag!(f;[0] (b) I32And I32Eqz),
            9..=11 => set!(f,0;[0] (b) {match n{9=>I32And,10=>I32Xor,_=>I32Or}}),
            12..=15 => {
                w!(f;[GBR] [0] I32Add {LocalTee(X)} (1) {Call(READ)} {LocalSet(Y)});
                if n == 12 {
                    flag!(f;{LocalGet(Y)} (b) I32And I32Eqz)
                } else {
                    w!(f;{LocalGet(X)} {LocalGet(Y)} (b) {match n{13=>I32And,14=>I32Xor,_=>I32Or}} (1) {Call(WRITE)})
                }
            }
            _ => return false,
        },
        (0 | 4, 15) => w!(f;{LocalGet(0)} (m) (n) (if h==0{4}else{2}) {Call(MAC)}),
        (0, 2 | 10) if m <= 2 => set!(f,n;[if k==2{SR+m}else{HI+m}]),
        (4, 2 | 3) if m <= 2 => {
            set!(f,n;[n] (4) I32Sub);
            store!(sys, n, None, 0, 4)
        }
        (4, 6 | 7 | 10 | 14) if m <= 2 => {
            f.begin_write(sys);
            w!(f;[n]);
            if k == 6 || k == 7 {
                w!(f;(4) {Call(READ)})
            }
            if sys == SR {
                w!(f;(0x3f3) I32And)
            }
            f.write_reg(sys);
            if k == 6 || k == 7 {
                set!(f,n;[n] (4) I32Add)
            }
        }
        (4, _) => match b {
            0 | 32 | 1 | 33 | 4 | 5 | 36 | 37 => {
                let left = b & 1 == 0;
                w!(f;[n] {LocalSet(X)});
                match b {
                    36 => set!(f,n;[n] (1) I32Shl [SR] (1) I32And I32Or),
                    37 => set!(f,n;[n] (1) I32ShrU [SR] (31) I32Shl I32Or),
                    _ => {
                        set!(f,n;[n] (1) {match b{1=>I32ShrU,33=>I32ShrS,4=>I32Rotl,5=>I32Rotr,_=>I32Shl}})
                    }
                }
                if left {
                    flag!(f;{LocalGet(X)} (31) I32ShrU)
                } else {
                    flag!(f;{LocalGet(X)} (1) I32And)
                }
            }
            8 | 9 | 24 | 25 | 40 | 41 => {
                set!(f,n;[n] (2<<(m*2- (m>>1))) {if k==8{I32Shl}else{I32ShrU}})
            }
            16 => {
                set!(f,n;[n] (1) I32Sub);
                flag!(f;[n] I32Eqz)
            }
            17 => flag!(f;[n] (0) I32GeS),
            21 => flag!(f;[n] (0) I32GtS),
            27 => {
                w!(f;[n] (1) {Call(READ)} {LocalSet(X)});
                flag!(f;{LocalGet(X)} I32Eqz);
                w!(f;[n] {LocalGet(X)} (128) I32Or (1) {Call(WRITE)})
            }
            _ => return false,
        },
        (0, _) => match op {
            8 => set!(f,SR;[SR] (-2) I32And),
            24 => set!(f,SR;[SR] (1) I32Or),
            25 => set!(f,SR;[SR] (-770) I32And),
            9 => {}
            40 => {
                set!(f,LO;(0));
                set!(f,HI;(0))
            }
            _ if b == 41 => set!(f,n;[SR] (1) I32And),
            _ => return false,
        },
        _ => return false,
    }
    true
}
fn transfer(f: &mut BlockCode, op: u16, d: i32) {
    let n = ((op >> 8) & 15) as u32;
    if op >> 12 == 11 || matches!(op & 0xf0ff, 0x0003 | 0x400b) {
        set!(f,PR;{LocalGet(BASE)} (d+4) I32Add)
    }
    match op >> 12 {
        10 | 11 => w!(f;{LocalGet(BASE)} (d+4+(((op<<4)as i16>>3) as i32)) I32Add),
        8 => {
            w!(f;{LocalGet(BASE)} (d+4+2*op as i8 as i32) I32Add {LocalGet(BASE)} (d+if delayed(op){4}else{2}) I32Add [SR] (1) I32And (n>>1&1) I32Xor Select)
        }
        4 => w!(f;[n]),
        _ => match op {
            11 => w!(f;[PR]),
            43 => {
                w!(f;[15] (4) {Call(READ)});
                set!(f,SR;[15] (4) I32Add (4) {Call(READ)} (0x3f3) I32And);
                set!(f,15;[15] (8) I32Add)
            }
            27 => w!(f;{LocalGet(0)} {LocalGet(BASE)} (d+2) I32Add (256) {Call(TRAP)}),
            _ if op >> 8 == 0xc3 => {
                w!(f;{LocalGet(0)} {LocalGet(BASE)} (d+2) I32Add (op&255) {Call(TRAP)})
            }
            _ => w!(f;{LocalGet(BASE)} (d+4) I32Add [n] I32Add),
        },
    }
    w!(f;{LocalSet(DEST)})
}
// Word offsets from the block start, including a possible branch
// delay slot on fallthrough. Unknown register targets have no prediction.
pub fn successors(words: &[u16], n: usize) -> [Option<isize>; 2] {
    let op = words[n - 1];
    let base = n as isize + 1;
    if !branch(op) {
        return [Some(n as isize), None];
    }
    if delayed(op) && n == words.len() {
        return [None, None];
    }
    match op >> 12 {
        10 | 11 => [Some(base + (((op << 4) as i16 >> 4) as isize)), None],
        8 => [Some(base + op as i8 as isize), Some(words.len() as isize)],
        _ => [None, None],
    }
}

// Mirror the fast cases of Machine::link and Program::link. A failed
// check returns the destination to the dispatcher without charging cycles.
// Only the final 106 cycles of a slice can chain, bounding the stack at
// 53 more blocks even for a self-loop. Revisit the dispatcher at the
// original PC so SliceStart can account for repeated laps.
fn guard() -> Function {
    use crate::machine::Cpu;
    use std::mem::offset_of;
    let pages = offset_of!(Cpu, pages) as u32 / 4;
    let records = offset_of!(Cpu, records) as u32 / 4;
    let fault = offset_of!(Cpu, fault) as u32 / 4;
    let initial = offset_of!(Cpu, initial) as u32 / 4;
    let budget = offset_of!(Cpu, budget) as u32 / 4;
    let count = offset_of!(Cpu, count) as u32 / 4;
    let mut f = Function::new([(2, I32)]);
    let (pc, rec, offset, len) = (1, 2, 3, 4);
    w!(f;{Block(BlockType::Empty)}
        [budget] (1) I32Sub (INTERLEAVED_CYCLES) I32GeU {BrIf(0)}
        [pages] I32Eqz {BrIf(0)}
        [initial] {LocalGet(pc)} I32Eq {BrIf(0)}
        {LocalGet(pc)} (0x06000001) I32And (0x06000000) I32Ne {BrIf(0)}
        [fault] {I32Load(mem(0))} {BrIf(0)}
        [pages] {LocalGet(pc)} (0xfffff) I32And {LocalTee(offset)} (8) I32ShrU I32Add
        {I32Load8U(MemArg {align:0,..mem(0)})} (1) I32Ne {BrIf(0)}
        [records] {LocalGet(offset)} (1) I32Shl I32Add {I32Load(mem(0))} {LocalGet(rec)} I32Ne {BrIf(0)}
        {LocalGet(pc)} (255) I32And {LocalGet(rec)} (31) I32And {LocalTee(len)} (1) I32Shl I32Add (256) I32GtU {BrIf(0)}
        {LocalGet(0)} {LocalGet(rec)} (5) I32ShrU (31) I32And {I32Store(mem(ENTRY))}
        {LocalGet(0)} {LocalGet(0)} {I64Load(mem(count))} {LocalGet(len)} I64ExtendI32U I64Add {I64Store(mem(count))}
        {LocalGet(0)} [budget] {LocalGet(len)} I32Sub (1) I32Sub {I32Store(mem(budget))}
        {LocalGet(0)} {LocalGet(pc)} {I32Store(mem(PC))}
        (1) Return End (0) End);
    f
}
fn edge(f: &mut Function, rec: u32, guard: u32) {
    w!(f;{LocalGet(0)} {LocalGet(DEST)} (rec) {Call(guard)} {If(BlockType::Empty)}
        {LocalGet(0)} {Call(RUN+1+(rec>>10))} Return End);
}
fn body(f: &mut BlockCode, words: &[u16], n: usize, links: [u32; 2], guard: u32) -> Function {
    f.reset();
    w!(f;[PC] [ENTRY] (1) I32Shl I32Sub {LocalSet(BASE)});
    if n > 1 {
        for _ in 0..n {
            w!(f;{Block(BlockType::Empty)})
        }
        w!(f;[ENTRY] {BrTable(Cow::Owned((0..n as u32).collect()),0)})
    }
    for (i, &op) in words[..n].iter().enumerate() {
        if n > 1 {
            w!(f;End)
        }
        let d = i as i32 * 2;
        if branch(op) {
            transfer(f, op, d);
            if delayed(op) && (words.len() <= n || !alu(f, words[n], d + 2, true)) {
                w!(f;{LocalGet(0)} {LocalGet(BASE)} (d+2) I32Add (257) {Call(TRAP)} Return)
            }
        } else if !alu(f, op, d, false) {
            w!(f;{LocalGet(0)} {LocalGet(BASE)} (d) I32Add (257) {Call(TRAP)} Return)
        }
    }
    let mut f = f.lower();
    if branch(words[n - 1]) {
        for rec in links.into_iter().filter(|x| *x != 0) {
            edge(&mut f, rec, guard);
        }
        w!(f;{LocalGet(DEST)} End)
    } else if links[0] != 0 {
        w!(f;{LocalGet(BASE)} (2*n) I32Add {LocalSet(DEST)});
        edge(&mut f, links[0], guard);
        w!(f;{LocalGet(DEST)} End);
    } else {
        w!(f;{LocalGet(BASE)} (2*n) I32Add End);
    }

    f
}
// Run a field entirely inside the generated module. The runtime prepares
// one slice at a time, so an interrupt or CPU start still affects the very
// next slice. Local 0 is the field number. Locals 1..5 hold line, remaining
// slices, cycle budget, event line and the register file pointer.
fn schedule(effects: u32) -> Function {
    let mut f = Function::new([(5, I32)]);
    let line = 1;
    let remaining = 2;
    let budget = 3;
    let event = 4;
    let ptr = 5;
    let run = |f: &mut Function, cpu: i32, cycles: Option<i32>| {
        w!(f;(cpu));
        if let Some(fixed) = cycles {
            w!(f;(fixed))
        } else {
            w!(f;{LocalGet(budget)})
        }
        w!(f;{LocalGet(if cpu<2 {event}else{line})} {LocalGet(0)}
            {Call(PREPARE)} {LocalTee(ptr)} {If(BlockType::Empty)}
            {LocalGet(ptr)} {Call(RUN)} End);
    };
    w!(f;{Loop(BlockType::Empty)}
       {LocalGet(line)} {LocalSet(event)}
       (10) {Call(STAT)} {If(BlockType::Empty)}
          (16) {LocalSet(remaining)} (INTERLEAVED_CYCLES) {LocalSet(budget)}
       Else
          (1) {LocalSet(remaining)} (1700) {LocalSet(budget)}
       End
       {Loop(BlockType::Empty)});
    run(&mut f, 0, None);
    run(&mut f, 1, None);
    w!(f;(263) {LocalSet(event)}
       {LocalGet(remaining)} (1) I32Sub {LocalTee(remaining)} {BrIf(0)} End);
    run(&mut f, 2, Some(SOUND_CYCLES));
    w!(f;{Call(FX_PTR)} {LocalTee(ptr)} {If(BlockType::Empty)}
        {LocalGet(ptr)} {Call(effects)} {Call(FINISH_FX)} End);
    run(&mut f, 3, Some(850));
    w!(f;(0) {Call(STAT)} {BrIf(1)}
       {LocalGet(line)} (1) I32Add {LocalTee(line)} (263) I32LtU {BrIf(0)}
       End End);
    f
}

pub fn compile(
    blocks: &[(&[u16], usize)],
    edges: &[[u32; 2]],
    drivers: &[crate::program::Driver],
    audio_bytes: usize,
    dsp: &[crate::dsp::Image],
    effects: &[Vec<u8>],
) -> Vec<u8> {
    let mut module = Module::new();
    let mut ty = TypeSection::new();
    ty.ty().function([I32, I32], [I32]);
    ty.ty().function([I32, I32, I32], []);
    ty.ty().function([I32], [I32]);
    ty.ty().function([I32, I32, I32, I32], []);
    ty.ty().function([I32, I32, I32], [I32]);
    ty.ty().function([I32], []);
    ty.ty().function([I32, I32, I32, I32, I32], [I32]);
    ty.ty().function([I32, I32, I32, I32], [I32]);
    ty.ty().function([], [I32]);
    ty.ty().function([], []);
    ty.ty().function([I32, I32], []);
    module.section(&ty);
    let mut imports = ImportSection::new();
    imports.import(
        "rt",
        "memory",
        MemoryType {
            minimum: 1,
            maximum: None,
            shared: false,
            memory64: false,
            page_size_log2: None,
        },
    );
    for (name, sig) in [
        ("read", 0),
        ("write", 1),
        ("link", 2),
        ("div1", 1),
        ("mac", 3),
        ("trap", 4),
        ("mread", 0),
        ("mwrite", 1),
        ("cc", 6),
        ("bad68", 2),
        ("prepare", 7),
        ("stat", 2),
        ("effect_ptr", 8),
        ("finish_fx", 9),
    ] {
        imports.import("rt", name, EntityType::Function(sig));
    }
    module.section(&imports);
    let mut fs = FunctionSection::new();
    let mut code = CodeSection::new();
    for sound in [false, true] {
        for size in [1, 2, 4] {
            fs.function(0);
            code.function(&reader(size, sound));
        }
        for size in [1, 2, 4] {
            fs.function(1);
            code.function(&writer(size, sound));
        }
    }
    fs.function(5);
    let count = blocks.len() + audio_bytes / 2 + 1 + dsp.len() * 256;
    for _ in 0..count {
        fs.function(2);
    }
    fs.function(5);
    fs.function(5);
    fs.function(4); // SH-2 guard
    fs.function(4); // 68000 guard for two bytes
    fs.function(4); // four bytes
    fs.function(7); // six bytes
    fs.function(10);
    module.section(&fs);
    let mut tables = TableSection::new();
    tables.table(TableType {
        element_type: RefType::FUNCREF,
        table64: false,
        minimum: count as u64,
        maximum: None,
        shared: false,
    });
    module.section(&tables);
    let mut exports = ExportSection::new();
    exports.export("run", ExportKind::Func, RUN);
    exports.export("effects", ExportKind::Func, RUN + 1 + count as u32);
    exports.export("field", ExportKind::Func, RUN + 2 + count as u32);
    exports.export("audio_range", ExportKind::Func, RUN + 7 + count as u32);
    module.section(&exports);
    let mut el = ElementSection::new();
    el.active(
        None,
        &ConstExpr::i32_const(0),
        Elements::Functions(Cow::Owned((RUN + 1..RUN + 1 + count as u32).collect())),
    );
    module.section(&el);

    let mut f = Function::new([(1, I32)]);
    w!(f;{Loop(BlockType::Empty)} {LocalGet(0)} {Call(LINK)} {LocalTee(1)} (0) I32LtS {BrIf(1)}
 {LocalGet(0)} {LocalGet(0)} {LocalGet(1)} {CallIndirect{type_index:2,table_index:0}} {I32Store(mem(PC))} {Br(0)} End End);
    code.function(&f);
    let guard_id = RUN + 3 + count as u32;
    debug_assert_eq!(blocks.len(), edges.len());
    let mut scratch = BlockCode::default();
    for (&(w, n), &links) in blocks.iter().zip(edges) {
        code.function(&body(&mut scratch, w, n, links, guard_id));
    }
    for d in drivers {
        for pc in (0..d.image.len() / 2).map(|i| i * 2) {
            code.function(&sound_code::body(
                d,
                pc,
                RUN + 1 + (blocks.len() + d.base) as u32,
                guard_id + 1,
            ));
        }
    }
    let mut pair = Function::new([]);
    w!(pair;[PC] (4) I32Add End);
    code.function(&pair);
    for image in dsp {
        for (i, &word) in image.iter().enumerate() {
            code.function(&dsp_code::body(word, i as u32));
        }
    }
    code.function(&fx_code::render(effects));
    code.function(&schedule(RUN + 1 + count as u32));
    code.function(&guard());
    for len in [2, 4, 6] {
        code.function(&sound_code::guard(len));
    }
    // Run only the statically compiled 68000 and SCSP effects for a
    // contiguous interval. CPU2 preparation clocks the SCSP and mixers.
    let mut a = Function::new([(1, I32)]);
    w!(a;{Loop(BlockType::Empty)}
        (2) (SOUND_CYCLES) {LocalGet(0)} (0) {Call(PREPARE)} {LocalTee(2)}
        {If(BlockType::Empty)} {LocalGet(2)} {Call(RUN)} End
        {Call(FX_PTR)} {LocalTee(2)} {If(BlockType::Empty)}
        {LocalGet(2)} {Call(RUN+1+count as u32)} {Call(FINISH_FX)} End
        {LocalGet(0)} (1) I32Add {LocalTee(0)} {LocalGet(1)} I32LtU {BrIf(0)}
        End End);
    code.function(&a);
    module.section(&code);
    module.finish()
}

#[path = "dsp_code.rs"]
mod dsp_code;
#[path = "fx_code.rs"]
mod fx_code;
#[path = "sound_code.rs"]
pub(crate) mod sound_code;

#[test]
fn static_successors_include_delay_slots_and_signed_offsets() {
    assert_eq!(successors(&[9, 0x89fc], 2), [Some(-1), Some(2)]);
    assert_eq!(successors(&[0x8fff, 9], 1), [Some(1), Some(2)]);
    assert_eq!(successors(&[0xaffc, 9], 1), [Some(-2), None]);
    assert_eq!(successors(&[0xb000, 9], 1), [Some(2), None]);
    assert_eq!(successors(&[0x2102], 1), [Some(1), None]);
    assert_eq!(successors(&[0x402b, 9], 1), [None, None]);
    assert_eq!(successors(&[0xa001], 1), [None, None]);
}

// Share the instruction selection with Web. Native blocks go straight to
// the ARM backend, without a module, linear memory or Wasm runtime.
// Native IR reserves three sound guards before the dispatch entries.
// Direct calls are lowered to tail branches.
#[cfg(all(target_arch = "aarch64", unix))]
pub(crate) const NATIVE_GUARD: u32 = RUN;
#[cfg(all(target_arch = "aarch64", unix))]
pub(crate) const NATIVE_FIRST: u32 = NATIVE_GUARD + 3;

#[cfg(all(target_arch = "aarch64", unix))]
pub(crate) fn native_blocks(
    p: &crate::program::Program,
    mut push: impl FnMut(Function, u32, bool) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let mut scratch = BlockCode::default();
    for (w, n) in &p.blocks {
        push(body(&mut scratch, w, *n, [0; 2], 0), 24, false)?;
    }
    for d in &p.drivers {
        let first = NATIVE_FIRST + (p.count() + d.base) as u32;
        for pc in (0..d.image.len() / 2).map(|i| i * 2) {
            push(sound_code::body(d, pc, first, NATIVE_GUARD), 24, false)?;
        }
    }
    let mut pair = Function::new([]);
    w!(pair;[PC] (4) I32Add End);
    push(pair, 24, false)?;
    for image in &p.dsp {
        for (i, &op) in image.iter().enumerate() {
            push(dsp_code::body(op, i as u32), 288, false)?;
        }
    }
    push(fx_code::render(&p.effects), crate::fx::RING + 65536, true)
}
