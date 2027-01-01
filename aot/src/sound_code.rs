//! MC68000 translation. Resolve addressing modes and all extension words
//! ahead of time. Effective addresses alone are computed by the generated code.
use super::*;
const A: u32 = 1;
const B: u32 = 2;
const R: u32 = 3;
const ADDR: u32 = 4;
const TEMP: u32 = 5;
const CC: u32 = 8;
const BAD: u32 = 9;

struct Links<'a> {
    driver: &'a crate::program::Driver,
    first: u32,
    guard: u32,
}

struct Stream<'a> {
    data: &'a [u8],
    pc: usize,
    links: Option<Links<'a>>,
}
impl Links<'_> {
    fn try_call(&self, f: &mut Function, dst: usize) {
        let Some(&(size, _)) = self.driver.layout.get(dst / 2) else {
            return;
        };
        let len = size as usize;
        if !dst.is_multiple_of(2)
            || !matches!(len, 2 | 4 | 6)
            || dst + len > self.driver.image.len()
        {
            return;
        }
        let data = &self.driver.image[dst..dst + len];
        let op = u16::from_be_bytes([data[0], data[1]]);
        // NOP pairs and mutable MOVE.W parameters use the dispatcher's
        // alternate layout rules.
        if op == 0x4e71 || op & 0xf1ff == 0x303c {
            return;
        }
        w!(f;{LocalGet(0)} (dst));
        if len >= 4 {
            w!(f;(i32::from_le_bytes(data[..4].try_into().unwrap())));
        }
        if len != 4 {
            w!(f;(u16::from_le_bytes(data[len-2..].try_into().unwrap())));
        }
        w!(f;{Call(self.guard + (size as u32 / 2 - 1))} {If(BlockType::Empty)}
            {LocalGet(0)} {Call(self.first + (dst / 2) as u32)} Return End);
    }
}

// One helper per instruction length. Compare the live bytes in Wasm
// memory order, including extension words, before committing any state.
pub(super) fn guard(len: usize) -> Function {
    use crate::machine::Cpu;
    use std::mem::offset_of;
    let budget = offset_of!(Cpu, budget) as u32 / 4;
    let sound = offset_of!(Cpu, ram_base) as u32 / 4;
    let count = offset_of!(Cpu, count) as u32 / 4;
    let at = |offset| MemArg {
        offset,
        align: 1,
        memory_index: 0,
    };
    let mut f = Function::new([]);
    w!(f;{Block(BlockType::Empty)} [budget] (1) I32Sub (SOUND_CYCLES) I32GeU {BrIf(0)});
    if len >= 4 {
        w!(f;[sound] {LocalGet(1)} I32Add {I32Load(at(0))} {LocalGet(2)} I32Ne {BrIf(0)});
    }
    if len != 4 {
        w!(f;[sound] {LocalGet(1)} I32Add {I32Load16U(at((len-2) as u64))} {LocalGet(if len==2 {2} else {3})} I32Ne {BrIf(0)});
    }
    set!(f,budget;[budget] (10) I32Sub);
    set!(f,PC;{LocalGet(1)});
    w!(f;{LocalGet(0)} {LocalGet(0)} {I64Load(mem(count))} {I64Const(1)} I64Add {I64Store(mem(count))}
      (1) Return End (0) End);
    f
}

impl Stream<'_> {
    // Resolve a constant edge at compile time. Dynamic destinations and
    // patches still go to the checked dispatcher. Each call consumes ten
    // cycles, so a normal slice can contain at most 72 nested instructions.
    fn edge(&self, f: &mut Function, dst: usize) {
        if let Some(links) = &self.links {
            links.try_call(f, dst);
        }
        w!(f;(dst) Return)
    }
    fn word(&mut self) -> u32 {
        let p = self.pc;
        self.pc += 2;
        self.data
            .get(p..p + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]) as u32)
            .unwrap_or(0)
    }
    fn disp(&mut self) -> i32 {
        self.word() as i16 as i32
    }
    fn imm(&mut self, s: u32) -> u32 {
        let v = self.word();
        if s == 4 {
            v << 16 | self.word()
        } else {
            v & mask(s)
        }
    }
}
fn mask(s: u32) -> u32 {
    u32::MAX >> (32 - s * 8)
}
fn trunc(f: &mut Function, s: u32) {
    if s < 4 {
        w!(f;(mask(s)) I32And)
    }
}
fn sign(f: &mut Function, s: u32) {
    if s == 2 {
        w!(f;I32Extend16S)
    } else if s == 1 {
        w!(f;I32Extend8S)
    }
}
fn ea(f: &mut Function, c: &mut Stream, m: u32, s: u32) -> Option<()> {
    let r = 8 + (m & 7);
    let z = if s == 1 && r == 15 { 2 } else { s };
    match m >> 3 {
        2 => w!(f;[r]),
        3 => {
            w!(f;[r]);
            set!(f,r;[r] (z) I32Add)
        }
        4 => {
            set!(f,r;[r] (z) I32Sub);
            w!(f;[r])
        }
        5 => w!(f;[r] (c.disp()) I32Add),
        6 | 7 if m != 56 && m != 57 && m != 58 && m < 60 => {
            if m == 59 {
                w!(f;(c.pc))
            } else {
                w!(f;[r])
            }
            let ext = c.word();
            w!(f;[ext>>12]);
            if ext & 0x800 == 0 {
                w!(f;I32Extend16S)
            }
            w!(f;I32Add (ext as i8) I32Add)
        }
        7 if m == 56 => w!(f;(c.disp())),
        7 if m == 57 => w!(f;(c.imm(4))),
        7 if m == 58 => {
            let base = c.pc as i32;
            w!(f;(base+c.disp()))
        }
        _ => return None,
    }
    Some(())
}
fn read(f: &mut Function, c: &mut Stream, m: u32, s: u32, t: u32) -> Option<()> {
    if m < 16 {
        w!(f;[m]);
        trunc(f, s)
    } else if m == 60 {
        w!(f;(c.imm(s)))
    } else {
        ea(f, c, m, s)?;
        w!(f;{LocalTee(ADDR)} {LocalGet(0)} {Call(SOUND_READ + s.trailing_zeros())})
    }
    w!(f;{LocalSet(t)});
    Some(())
}
fn store(f: &mut Function, c: &mut Stream, m: u32, s: u32, reuse: bool) -> Option<()> {
    if m < 8 && s < 4 {
        set!(f,m;[m] (!mask(s)) I32And {LocalGet(R)} (mask(s)) I32And I32Or)
    } else if m < 16 {
        w!(f;{LocalGet(0)} {LocalGet(R)});
        sign(f, s);
        w!(f;{I32Store(mem(m))})
    } else {
        if reuse {
            w!(f;{LocalGet(ADDR)})
        } else {
            ea(f, c, m, s)?
        }
        w!(f;{LocalGet(R)} {LocalGet(0)} {Call(SOUND_WRITE + s.trailing_zeros())})
    }
    Some(())
}
fn cond(f: &mut Function, n: u32) {
    match n >> 1 {
        0 => w!(f;(1)),
        1 => w!(f;[SR] (5) I32And I32Eqz),
        2..=5 => w!(f;[SR] (match n>>1{2=>1,3=>4,4=>2,_=>8}) I32And I32Eqz),
        _ => {
            w!(f;[SR] [SR] (2) I32ShrU I32Xor (2) I32And);
            if n >= 14 {
                w!(f;[SR] (4) I32And I32Or)
            }
            w!(f;I32Eqz)
        }
    }
    if n & 1 != 0 {
        w!(f;I32Eqz)
    }
}
fn cc(f: &mut Function, s: u32, k: u32) {
    set!(f,SR;[SR] {LocalGet(A)} {LocalGet(B)} {LocalGet(R)} (s|(k<<4)) {Call(CC)})
}
fn push(f: &mut Function) {
    set!(f,15;[15] (4) I32Sub);
    w!(f;[15] {LocalGet(R)} {LocalGet(0)} {Call(SOUND_WRITE + 2)})
}
fn translate(f: &mut Function, c: &mut Stream) -> Option<()> {
    let pc = c.pc;
    let op = c.word();
    let h = op >> 12;
    let n = op >> 9 & 7;
    let m = op & 63;
    let k = op >> 6 & 7;
    let s = 1 << (k & 3);
    let test = op >> 8 & 15;
    match h {
        1..=3 => {
            let z = match h {
                1 => 1,
                2 => 4,
                _ => 2,
            };
            let dst = k * 8 + n;
            if op & 0xf1ff == 0x303c {
                // Some sound drivers store a mutable parameter in MOVE.W
                // #imm,Dn. Only the data word is live, not the opcode or EA.
                let addr = c.pc;
                c.word();
                w!(f;(addr) {LocalGet(0)} {Call(SOUND_READ + 1)} {LocalSet(R)})
            } else {
                read(f, c, m, z, R)?;
            }
            store(f, c, dst, z, false)?;
            if k != 1 {
                cc(f, z, 0)
            }
        }
        6 => {
            let d = if op & 255 == 0 {
                c.disp()
            } else {
                op as i8 as i32
            };
            let dst = pc as i32 + 2 + d;
            if test == 1 {
                w!(f;(c.pc) {LocalSet(R)});
                push(f)
            }
            if test > 1 {
                cond(f, test);
                w!(f;{If(BlockType::Empty)});
                c.edge(f, dst as usize);
                w!(f;End)
            } else {
                c.edge(f, dst as usize);
            }
        }
        7 if op & 256 == 0 => {
            set!(f,n;(op as i8));
            w!(f;[n] {LocalSet(R)});
            cc(f, 4, 0)
        }
        4 if op == 0x4e71 => (),
        4 if op == 0x4e75 || op == 0x4e73 => {
            if op == 0x4e73 {
                set!(f,SR;[15] {LocalGet(0)} {Call(SOUND_READ + 1)});
                set!(f,15;[15] (2) I32Add)
            }
            w!(f;[15] {LocalGet(0)} {Call(SOUND_READ + 2)});
            set!(f,15;[15] (4) I32Add);
            w!(f;Return)
        }
        4 if op & 0xff80 == 0x4e80 => {
            ea(f, c, m, 4)?;
            w!(f;{LocalSet(TEMP)});
            if op & 64 == 0 {
                w!(f;(c.pc) {LocalSet(R)});
                push(f)
            }
            w!(f;{LocalGet(TEMP)} Return)
        }
        4 if op & 0xfff0 == 0x4e50 => {
            let reg = 8 + (op & 7);
            if op & 8 == 0 {
                w!(f;[reg] {LocalSet(R)});
                push(f);
                set!(f,reg;[15]);
                set!(f,15;[15] (c.disp()) I32Add)
            } else {
                set!(f,15;[reg]);
                set!(f,reg;[15] {LocalGet(0)} {Call(SOUND_READ + 2)});
                set!(f,15;[15] (4) I32Add)
            }
        }
        4 if op & 0xf1c0 == 0x41c0 => {
            w!(f;{LocalGet(0)});
            ea(f, c, m, 4)?;
            w!(f;{I32Store(mem(n+8))})
        }
        4 if op & 0xffc0 == 0x4840 => {
            if m < 8 {
                set!(f,m;[m] (16) I32Rotl);
                w!(f;[m] {LocalSet(R)});
                cc(f, 4, 0)
            } else {
                ea(f, c, m, 4)?;
                w!(f;{LocalSet(R)});
                push(f)
            }
        }
        4 if op & 0xfb80 == 0x4880 => {
            let z: u32 = if op & 64 != 0 { 4 } else { 2 };
            if m < 8 {
                w!(f;[m]);
                sign(f, z / 2);
                w!(f;{LocalSet(R)});
                store(f, c, m, z, false)?;
                cc(f, z, 0)
            } else {
                let regs = c.word();
                let pre = m >> 3 == 4;
                let post = m >> 3 == 3;
                let r = 8 + (m & 7);
                if pre || post {
                    w!(f;[r])
                } else {
                    ea(f, c, m, z)?
                }
                w!(f;{LocalSet(ADDR)});
                for i in 0..16 {
                    if regs >> i & 1 == 0 {
                        continue;
                    }
                    let reg = if pre { 15 - i } else { i };
                    if pre {
                        w!(f;{LocalGet(ADDR)} (z) I32Sub {LocalSet(ADDR)})
                    }
                    if op & 1024 == 0 {
                        w!(f;{LocalGet(ADDR)} [reg] {LocalGet(0)} {Call(SOUND_WRITE + z.trailing_zeros())})
                    } else {
                        w!(f;{LocalGet(0)} {LocalGet(ADDR)} {LocalGet(0)} {Call(SOUND_READ + z.trailing_zeros())});
                        sign(f, z);
                        w!(f;{I32Store(mem(reg))})
                    }
                    if !pre {
                        w!(f;{LocalGet(ADDR)} (z) I32Add {LocalSet(ADDR)})
                    }
                }
                if pre || post {
                    set!(f,r;{LocalGet(ADDR)})
                }
            }
        }
        4 if s == 8 && matches!(test, 0 | 4 | 6) => {
            if test == 0 {
                w!(f;[SR] {LocalSet(R)});
                store(f, c, m, 2, false)?
            } else {
                read(f, c, m, 2, R)?;
                if test == 6 {
                    set!(f,SR;{LocalGet(R)})
                } else {
                    set!(f,SR;[SR] (-32) I32And {LocalGet(R)} (31) I32And I32Or)
                }
            }
        }
        4 if s != 8 && matches!(test, 2 | 4 | 6 | 10) => {
            read(f, c, m, s, B)?;
            w!(f;(0) {LocalSet(A)});
            match test {
                2 => w!(f;(0)),
                4 => w!(f;(0) {LocalGet(B)} I32Sub),
                6 => w!(f;{LocalGet(B)} (-1) I32Xor),
                _ => w!(f;{LocalGet(B)}),
            }
            w!(f;{LocalSet(R)});
            cc(f, s, if test == 4 { 2 } else { 0 });
            if test != 10 {
                store(f, c, m, s, true)?
            }
        }
        5 if s == 8 => {
            if m >> 3 == 1 {
                let dst = pc as i32 + 2 + c.disp();
                let r = m & 7;
                cond(f, test);
                w!(f;I32Eqz {If(BlockType::Empty)} [r] (1) I32Sub {LocalSet(R)});
                store(f, c, r, 2, false)?;
                w!(f;[r] (65535) I32And (65535) I32Ne {If(BlockType::Empty)});
                c.edge(f, dst as usize);
                w!(f;End End)
            } else {
                w!(f;(0));
                cond(f, test);
                w!(f;I32Sub {LocalSet(R)});
                store(f, c, m, 1, false)?
            }
        }
        0 if op & 256 != 0 || test == 8 => {
            let z = if m < 8 { 4 } else { 1 };
            if test == 8 {
                w!(f;(c.word()))
            } else {
                w!(f;[n])
            }
            w!(f;(8*z-1) I32And {LocalSet(TEMP)} (1) {LocalGet(TEMP)} I32Shl {LocalSet(B)});
            read(f, c, m, z, A)?;
            set!(f,SR;[SR] (-5) I32And {LocalGet(A)} {LocalGet(B)} I32And I32Eqz (2) I32Shl I32Or);
            if k & 3 != 0 {
                w!(f;{LocalGet(A)} {LocalGet(B)});
                match k & 3 {
                    1 => w!(f;I32Xor),
                    2 => w!(f;(-1) I32Xor I32And),
                    _ => w!(f;I32Or),
                }
                w!(f;{LocalSet(R)});
                store(f, c, m, z, true)?
            }
        }
        0 if m == 60 && matches!(test, 0 | 2 | 10) && s <= 2 => {
            let imm = c.imm(s);
            set!(f,SR;[SR] (if test==2&&s==1{imm|0xff00}else{imm}) {match test{0=>I32Or,2=>I32And,_=>I32Xor}})
        }
        12 if matches!(op & 0xf1f8, 0xc140 | 0xc148 | 0xc188) => {
            let a = n + if op & 0xf8 == 0x48 { 8 } else { 0 };
            let b = (op & 7) + if op & 0xf8 == 0x40 { 0 } else { 8 };
            w!(f;[a] {LocalSet(R)});
            set!(f,a;[b]);
            set!(f,b;{LocalGet(R)})
        }
        8 | 12 if s == 8 => {
            read(f, c, m, 2, B)?;
            let signed = k >= 4;
            if h == 12 {
                w!(f;[n]);
                if signed {
                    sign(f, 2)
                } else {
                    trunc(f, 2)
                }
                w!(f;{LocalGet(B)});
                if signed {
                    sign(f, 2)
                }
                w!(f;I32Mul {LocalSet(R)});
                cc(f, 4, 0)
            } else {
                w!(f;{LocalGet(B)});
                if signed {
                    sign(f, 2)
                }
                w!(f;{LocalSet(B)});
                w!(f;{LocalGet(B)} I32Eqz {If(BlockType::Empty)} (pc) {Call(BAD)} Return End);
                // A 68000 quotient must fit in 16 bits. Widen signed division
                // to avoid a Wasm trap on i32::MIN / -1.
                if signed {
                    w!(f;[n] I64ExtendI32S {LocalGet(B)} I64ExtendI32S I64DivS I32WrapI64 {LocalTee(R)} I32Extend16S {LocalGet(R)} I32Ne);
                } else {
                    w!(f;[n] {LocalGet(B)} I32DivU {LocalTee(R)} (65535) I32GtU);
                }
                w!(f;{If(BlockType::Empty)});
                set!(f,SR;[SR] (-2) I32And (2) I32Or);
                w!(f;(c.pc) Return End);
                cc(f, 2, 0);
                w!(f;[n] {LocalGet(B)} {if signed{I32RemS}else{I32RemU}} (16) I32Shl {LocalGet(R)} (65535) I32And I32Or {LocalSet(R)})
            }
            set!(f,n;{LocalGet(R)})
        }
        0 | 5 | 8 | 9 | 11 | 12 | 13 => {
            let sub = matches!(h, 9 | 11) || h == 5 && k >= 4 || h == 0 && matches!(test, 4 | 12);
            let cmp = h == 11 && k <= 3 || h == 11 && k == 7 || h == 0 && test == 12;
            let address = s == 8 || h == 5 && m >> 3 == 1;
            let z = if address { 4 } else { s };
            let dst = if h == 0 || h == 5 {
                m
            } else if s == 8 {
                8 + n
            } else if k >= 4 {
                m
            } else {
                n
            };
            if h == 0 {
                if s == 8 {
                    return None;
                }
                w!(f;(c.imm(s)) {LocalSet(B)})
            } else if h == 5 {
                w!(f;(if n==0{8}else{n}) {LocalSet(B)})
            } else if s == 8 {
                read(f, c, m, if k == 3 { 2 } else { 4 }, B)?;
                if k == 3 {
                    w!(f;{LocalGet(B)} I32Extend16S {LocalSet(B)})
                }
            } else {
                read(f, c, if k >= 4 { n } else { m }, z, B)?
            }
            read(f, c, dst, z, A)?;
            let logic = if h == 0 {
                test
            } else {
                match h {
                    8 => 0,
                    12 => 2,
                    11 if !cmp => 10,
                    _ => 6,
                }
            };
            let ins = match logic {
                0 => I32Or,
                2 => I32And,
                10 => I32Xor,
                _ if sub => I32Sub,
                _ => I32Add,
            };
            w!(f;{LocalGet(A)} {LocalGet(B)} {ins} {LocalSet(R)});
            if !address || cmp {
                cc(
                    f,
                    z,
                    if cmp {
                        3
                    } else if matches!(logic, 0 | 2 | 10) {
                        0
                    } else if sub {
                        2
                    } else {
                        1
                    },
                )
            }
            if !cmp {
                store(f, c, dst, z, true)?
            }
        }
        14 if s != 8 => {
            let dst = m & 7;
            read(f, c, dst, s, R)?;
            if op & 32 != 0 {
                w!(f;[n] (63) I32And {LocalSet(TEMP)})
            } else {
                w!(f;(if n==0{8}else{n}) {LocalSet(TEMP)})
            }
            let left = op & 256 != 0;
            let kind = m >> 3 & 3;
            w!(f;(0) {LocalSet(B)} {Block(BlockType::Empty)} {Loop(BlockType::Empty)} {LocalGet(TEMP)} I32Eqz {BrIf(1)}
 {LocalGet(R)} (if left{8*s-1}else{0}) I32ShrU (1) I32And {LocalSet(B)} {LocalGet(R)});
            if !left && kind == 0 {
                sign(f, s)
            }
            w!(f;(1) {if left{I32Shl}else if kind==0{I32ShrS}else{I32ShrU}});
            if kind >= 2 {
                if kind == 2 {
                    w!(f;[SR] (4) I32ShrU (1) I32And)
                } else {
                    w!(f;{LocalGet(B)})
                }
                w!(f;(if left{0}else{8*s-1}) I32Shl I32Or)
            }
            trunc(f, s);
            w!(f;{LocalSet(R)});
            if kind != 3 {
                set!(f,SR;[SR] (-17) I32And {LocalGet(B)} (4) I32Shl I32Or)
            }
            w!(f;{LocalGet(TEMP)} (1) I32Sub {LocalSet(TEMP)} {Br(0)} End End);
            cc(f, s, 0);
            set!(f,SR;[SR] {LocalGet(B)} I32Or);
            store(f, c, dst, s, false)?
        }
        _ => return None,
    }
    Some(())
}
pub(super) fn body(driver: &crate::program::Driver, pc: usize, first: u32, guard: u32) -> Function {
    let data = &driver.image;
    let mut f = Function::new([(5, I32)]);
    let mut c = Stream {
        data,
        pc,
        links: (guard != 0).then_some(Links {
            driver,
            first,
            guard,
        }),
    };
    if translate(&mut f, &mut c).is_none() || c.pc > data.len() {
        f = Function::new([]);
        w!(f;(pc) {Call(BAD)} End);
        return f;
    }
    let op = u16::from_be_bytes([data[pc], data[pc + 1]]);
    if !matches!(op, 0x4e75 | 0x4e73) && op & 0xff80 != 0x4e80 && op & 0xfe00 != 0x6000 {
        c.edge(&mut f, c.pc);
    }
    w!(f;End);
    f
}

pub(crate) fn plan(data: &[u8]) -> Vec<(u8, bool)> {
    (0..data.len() / 2)
        .map(|i| {
            let pc = i * 2;
            let mut c = Stream {
                data,
                pc,
                links: None,
            };
            let mut f = Function::new([(5, I32)]);
            let _ = translate(&mut f, &mut c);
            // Drivers may disable a word-displacement BSR by replacing it
            // with a pair of NOPs. Both alternatives must exist before launch.
            ((c.pc - pc) as u8, pc + 4 <= data.len())
        })
        .collect()
}
