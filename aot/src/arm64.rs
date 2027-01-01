//! Ahead-of-time lowering for the closed integer subset emitted by emit.rs.
//! Input is the internal module, never executable bytes from a media file.
//! x19 is the base of one bounded register file. Offsets are 32-bit values.
//! x0..x11 hold the expression stack, x21..x26 the first six locals.
use crate::{
    emit::{NATIVE_FIRST, NATIVE_GUARD},
    Machine,
};
use std::{arch::naked_asm, ptr};
use wasmparser::{BinaryReader, FunctionBody, Operator::*};

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "Unsupported compiler output";
const LIMIT: usize = 128 * 1024 * 1024;
pub struct Code {
    rx: *mut libc::c_void,
    len: usize,
    entries: Vec<*const u8>,
}
// SAFETY: load publishes a read-only executable mapping and immutable
// entry table. All mutable state belongs to the calling Machine. The last
// Arc unmaps the code only after both execution threads are done.
unsafe impl Send for Code {}
unsafe impl Sync for Code {}
impl std::ops::Drop for Code {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.rx, self.len);
        }
    }
}

// Save callee-saved registers once per slice. Entry zero in the import
// table is read, entry two is the linker. No writes to Android's x18.
#[unsafe(naked)]
unsafe extern "C" fn orbit_slice(
    regs: usize,
    imports: *const usize,
    table: *const *const u8,
    fx: *const u8,
    count: usize,
    machine: *mut Machine,
    first: u32,
) {
    naked_asm!(
        r#"
    stp x29,x30,[sp,#-384]!
    mov x29,sp
    stp x19,x20,[sp,#16]
    stp x21,x22,[sp,#32]
    stp x23,x24,[sp,#48]
    stp x25,x26,[sp,#64]
    stp x27,x28,[sp,#80]
    str x4,[sp,#336]
    str x5,[sp,#344]
    mov x19,x0
    mov x20,x1
    mov x28,x2
    cbnz x3, 7f
    mov w0,w6
    b 6f
7:
    adr x27, 5f
    blr x3
5:
    b 3f
2:
    ldr x0,[sp,#344]
    ldr x8,[x20,#16]
    blr x8
    tbnz w0,#31,3f
6:
    ldr x8,[sp,#336]
    cmp x0,x8
    b.hs 3f
    ldr x8,[x28,w0,uxtw #3]
    adr x27,4f
    blr x8
4:
    str w0,[x19,#88]
    b 2b
3:
    ldp x19,x20,[sp,#16]
    ldp x21,x22,[sp,#32]
    ldp x23,x24,[sp,#48]
    ldp x25,x26,[sp,#64]
    ldp x27,x28,[sp,#80]
    ldp x29,x30,[sp],#384
    ret
 "#
    )
}
extern "C" {
    #[cfg(target_os = "macos")]
    fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
    #[cfg(not(target_os = "macos"))]
    fn __clear_cache(start: *mut u8, end: *mut u8);
}
extern "C" fn read(a: u32, s: u32, m: &mut Machine) -> u32 {
    m.read(a, s)
}
extern "C" fn write(a: u32, v: u32, s: u32, m: &mut Machine) {
    m.write(a, v, s)
}
extern "C" fn link(m: &mut Machine) -> i32 {
    m.link()
}
extern "C" fn div(_: u32, n: u32, v: u32, m: &mut Machine) {
    crate::div1_on(m, n as usize, v)
}
extern "C" fn mac(_: u32, a: u32, b: u32, s: u32, m: &mut Machine) {
    crate::mac_on(m, a as usize, b as usize, s)
}
extern "C" fn trap(_: u32, pc: u32, n: u32, m: &mut Machine) -> u32 {
    m.trap(pc, n)
}
extern "C" fn mread(a: u32, s: u32, m: &mut Machine) -> u32 {
    crate::mread_on(m, a, s)
}
extern "C" fn mwrite(a: u32, v: u32, s: u32, m: &mut Machine) {
    crate::mwrite_on(m, a, v, s)
}
extern "C" fn cc(sr: u32, a: u32, b: u32, r: u32, i: u32) -> u32 {
    crate::cc(sr, a, b, r, i)
}
extern "C" fn bad(pc: u32, m: &mut Machine) -> u32 {
    crate::bad68_on(m, pc)
}
// The sound emitter links only fixed destinations within the active
// driver. Require all live instruction bytes, including extension words,
// to match before charging the next instruction. A miss returns to link,
// which also handles patchable operands and replacement NOP pairs.
fn sound_guard(m: &mut Machine, pc: u32, expected: &[u8]) -> u32 {
    let cpu = &mut m.cpus[2];
    let at = crate::SOUND + pc as usize;
    if cpu.budget <= 0 || cpu.asleep || m.error != 0 || m.ram[at..at + expected.len()] != *expected
    {
        return 0;
    }
    cpu.budget -= 10;
    cpu.count += 1;
    cpu.r[crate::emit::PC as usize] = pc;
    1
}
extern "C" fn guard2(_: u32, pc: u32, word: u32, m: &mut Machine) -> u32 {
    sound_guard(m, pc, &(word as u16).to_le_bytes())
}
extern "C" fn guard4(_: u32, pc: u32, word: u32, m: &mut Machine) -> u32 {
    sound_guard(m, pc, &word.to_le_bytes())
}
extern "C" fn guard6(_: u32, pc: u32, word: u32, tail: u32, m: &mut Machine) -> u32 {
    let mut bytes = [0; 6];
    bytes[..4].copy_from_slice(&word.to_le_bytes());
    bytes[4..].copy_from_slice(&(tail as u16).to_le_bytes());
    sound_guard(m, pc, &bytes)
}

// Access width is known at translation time. Keep address decoding,
// timing and write invalidation in the same Rust bus as the Web backend.
extern "C" fn load_ram<const S: u32>(addr: u32, m: &mut Machine) -> u32 {
    m.read(addr, S)
}
extern "C" fn store_ram<const S: u32>(addr: u32, v: u32, m: &mut Machine) {
    m.write(addr, v, S)
}
extern "C" fn load_sound<const S: u32>(addr: u32, m: &mut Machine) -> u32 {
    crate::mread_on(m, addr, S)
}
extern "C" fn store_sound<const S: u32>(addr: u32, v: u32, m: &mut Machine) {
    crate::mwrite_on(m, addr, v, S)
}

// The last argument to a stateful import is the current machine.
// The stack offset in orbit_slice is part of the native cache ABI.
const MACHINE_SLOT: u32 = 344 / 8;
const FIXED: u32 = 13;
// Argument count (before the machine pointer) and result flag, in
// table order. The last twelve imports encode four groups of widths.
const SIGNATURES: [(u32, bool); FIXED as usize] = [
    (2, true),
    (3, false),
    (1, true),
    (3, false),
    (4, false),
    (3, true),
    (2, true),
    (3, false),
    (5, true),
    (1, true),
    (3, true),
    (3, true),
    (4, true),
];
const IMPORTS: [*const (); FIXED as usize + 12] = [
    read as *const (),
    write as _,
    link as _,
    div as _,
    mac as _,
    trap as _,
    mread as _,
    mwrite as _,
    cc as _,
    bad as _,
    guard2 as _,
    guard4 as _,
    guard6 as _,
    load_ram::<1> as _,
    load_ram::<2> as _,
    load_ram::<4> as _,
    store_ram::<1> as _,
    store_ram::<2> as _,
    store_ram::<4> as _,
    load_sound::<1> as _,
    load_sound::<2> as _,
    load_sound::<4> as _,
    store_sound::<1> as _,
    store_sound::<2> as _,
    store_sound::<4> as _,
];
impl Code {
    // The cache stores byte offsets followed by position-independent code.
    // There are no process pointers in the image.
    pub fn compile(program: &crate::program::Program) -> Result<Vec<u8>> {
        let mut raw = Vec::new();
        let mut words = Vec::new();
        let mut tails = Vec::new();
        crate::emit::native_blocks(program, |function, cells, fx| {
            if words.len() >= LIMIT / 4 {
                return Err("Native module too large");
            }
            raw.extend_from_slice(&((words.len() * 4) as u32).to_le_bytes());
            let data = function.into_raw_body();
            lower(
                &mut words,
                &mut tails,
                FunctionBody::new(BinaryReader::new(&data, 0)),
                cells,
                fx,
            )
        })?;
        // B has a signed 26-bit word displacement. Both ends of every
        // edge must be inside the same bounded image, including forward edges.
        if words.len() > LIMIT / 4 {
            return Err("Native module too large");
        }
        for (at, id) in tails {
            if !(program.count()..program.count() + program.audio_bytes / 2).contains(&id) {
                return Err(INVALID);
            }
            let bytes = raw.get(id * 4..id * 4 + 4).ok_or(INVALID)?;
            let to = u32::from_le_bytes(bytes.try_into().unwrap()) as usize / 4;
            patch(&mut words, at, to)?;
        }
        raw.extend_from_slice(unsafe {
            std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), words.len() * 4)
        });
        Ok(raw)
    }

    // Only the compiler or the authenticated local cache may supply this image.
    pub unsafe fn load(raw: &[u8], count: usize) -> Result<Self> {
        let (table, code) = raw.split_at_checked(count * 4).ok_or(INVALID)?;
        let len = code.len();
        if len == 0 || len > LIMIT || len % 4 != 0 {
            return Err(INVALID);
        }
        let offsets: Vec<_> = table
            .as_chunks::<4>()
            .0
            .iter()
            .map(|x| u32::from_le_bytes(*x) as usize)
            .collect();
        if offsets.iter().any(|i| *i >= len || *i % 4 != 0) {
            return Err(INVALID);
        }
        // Only the private anonymous copy becomes executable. It is never
        // writable while executing and has no file-backed executable alias.
        unsafe {
            let rx = libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            if rx == libc::MAP_FAILED {
                return Err("Native allocation failed");
            }
            ptr::copy_nonoverlapping(code.as_ptr(), rx.cast(), len);
            #[cfg(target_os = "macos")]
            sys_icache_invalidate(rx, len);
            #[cfg(not(target_os = "macos"))]
            __clear_cache(rx.cast(), rx.cast::<u8>().add(len));
            if libc::mprotect(rx, len, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                libc::munmap(rx, len);
                return Err("Executable memory unavailable");
            }
            let entries = offsets
                .iter()
                .map(|i| rx.cast::<u8>().add(*i).cast_const())
                .collect();
            Ok(Self { rx, len, entries })
        }
    }
    // The caller must have prepared this CPU or a pending effect batch.
    pub(super) unsafe fn run(&self, m: &mut Machine, fx: bool) {
        // Resolve the first block before saving the ARM64 register set.
        // A sleeping CPU, cycle debt or a folded polling loop can finish
        // the entire slice here. Effects have a separate fixed entry.
        let first = if fx {
            0
        } else {
            let next = m.link();
            if next < 0 {
                return;
            }
            next as u32
        };
        // Both pointers are borrowed only for this synchronous slice.
        // Guest register access and Rust callbacks never overlap.
        let machine = ptr::from_mut(m);
        let regs = if fx {
            (*machine).audio.fx.cells.as_mut_ptr().cast::<u32>()
        } else if (*machine).active == 3 {
            (*machine).dsp.r.as_mut_ptr()
        } else {
            (*machine).cpus[(*machine).active].r.as_mut_ptr()
        };
        orbit_slice(
            regs as usize,
            IMPORTS.as_ptr().cast(),
            self.entries.as_ptr(),
            if fx {
                *self.entries.last().unwrap()
            } else {
                ptr::null()
            },
            self.entries.len() - 1,
            machine,
            first,
        )
    }
}
fn mov(d: u32, s: u32) -> u32 {
    0xaa0003e0 | s << 16 | d
}
fn constant(out: &mut Vec<u32>, r: u32, x: u64, wide: bool) {
    if !wide && (x as u32) >> 16 == 65535 {
        out.push(0x12800000 | (!x as u32 & 65535) << 5 | r);
        return;
    }
    out.push(0x52800000 | (x as u32 & 65535) << 5 | r);
    for i in 1..if wide { 4 } else { 2 } {
        let v = (x >> (16 * i)) as u32 & 65535;
        if v != 0 {
            out.push(0xf2800000 | i << 21 | v << 5 | r)
        }
    }
}
#[derive(Default)]
struct Label {
    start: Option<usize>,
    jumps: Vec<usize>,
}
fn patch(out: &mut [u32], i: usize, target: usize) -> Result<()> {
    let delta = (target as i32 - i as i32) as u32;
    if out[i] == 0x14000000 {
        out[i] |= delta & 0x3ffffff
    } else if delta.wrapping_add(1 << 18) < 1 << 19 {
        out[i] |= (delta & 0x7ffff) << 5
    } else {
        return Err("Native branch out of range");
    }
    Ok(())
}
fn lower(
    out: &mut Vec<u32>,
    tails: &mut Vec<(usize, usize)>,
    body: FunctionBody<'_>,
    cells: u32,
    fx: bool,
) -> Result<()> {
    let mut labels: Vec<Label> = vec![];
    let mut sp = 0u32;
    let mut bases = 0u32;
    let mut locals = 0;
    for group in body.get_locals_reader().map_err(|_| INVALID)? {
        locals += group.map_err(|_| INVALID)?.0;
    }
    if locals > 24 {
        return Err(INVALID);
    }
    // Locals that are read before their first assignment have Wasm's
    // implicit zero. In particular, SAMPLE starts at zero for each FX call.
    let mut initialized = 0u32;
    if fx {
        out.push(mov(21, 31));
        initialized = 2
    }
    let mut reader = body.get_operators_reader().map_err(|_| INVALID)?;
    while !reader.eof() {
        let ins = reader.read().map_err(|_| INVALID)?;
        if sp > 11 {
            return Err(INVALID);
        }
        bases &= (1 << sp) - 1;
        let a = sp.wrapping_sub(1);
        let b = sp.wrapping_sub(2);
        let args = a << 16 | b << 5 | b;
        match ins {
            LocalGet { local_index: i } if i <= locals => {
                if i == 0 {
                    bases |= 1 << sp;
                    out.push(mov(sp, 31))
                } else if initialized & (1 << i) == 0 {
                    out.push(mov(sp, 31))
                } else if i <= 6 {
                    out.push(mov(sp, i + 20))
                } else {
                    out.push(0xf94003e0 | ((24 + i - 7) << 10) | sp)
                }
                sp += 1
            }
            LocalSet { local_index: i } | LocalTee { local_index: i } if i > 0 && i <= locals => {
                initialized |= 1 << i;
                if i <= 6 {
                    out.push(mov(i + 20, a))
                } else {
                    out.push(0xf90003e0 | ((24 + i - 7) << 10) | a)
                }
                if matches!(ins, LocalSet { .. }) {
                    sp -= 1
                }
            }
            I32Const { value } => {
                constant(out, sp, value as u32 as u64, false);
                sp += 1
            }
            I64Const { value } => {
                constant(out, sp, value as u64, true);
                sp += 1
            }
            I32Load { memarg: m } | I32Store { memarg: m } => {
                let load = matches!(ins, I32Load { .. });
                let addr = if load { a } else { b };
                let cell = (m.offset / 4) as u32;
                if cell >= cells || cell >= 4096 || m.offset != u64::from(cell) * 4 {
                    return Err(INVALID);
                }
                let base = if bases & (1 << addr) != 0 {
                    if load && out.last() == Some(&mov(addr, 31)) {
                        out.pop();
                    }
                    19
                } else {
                    // Dynamic DSP indices are already masked by the emitter.
                    // Confine them to the designated data array as well.
                    if cells == 24 {
                        return Err(INVALID);
                    }
                    constant(out, 16, ((cells - cell - 1) * 4).into(), false);
                    out.push(0x6b10001f | addr << 5); // cmp wAddr,w16
                    out.push(0x1a9f9010 | addr << 5); // csel w16,wAddr,wzr,ls
                    out.push(0x8b304270); // add x16,x19,w16,uxtw
                    16
                };
                bases &= !(1 << addr);
                out.push((if load { 0xb9400000 } else { 0xb9000000 }) | cell << 10 | base << 5 | a);
                if !load {
                    sp -= 2
                }
            }
            Call { function_index: i } if i >= NATIVE_FIRST => {
                // The successful guard already set PC. Reuse the register
                // file and original return address without growing the stack.
                if sp != 1
                    || bases & 1 == 0
                    || !matches!(reader.read().map_err(|_| INVALID)?, Return)
                {
                    return Err(INVALID);
                }
                sp = 0;
                tails.push((out.len(), (i - NATIVE_FIRST) as usize));
                out.push(0x14000000);
            }
            Call { function_index: i } => {
                let (i, n, returns) =
                    if let Some(j) = i.checked_sub(crate::emit::HIGH_READ).filter(|j| *j < 12) {
                        // Drop the Wasm register-base argument. The selected
                        // import already encodes the operation and width.
                        if sp == 0 || bases & (1 << a) == 0 {
                            return Err(INVALID);
                        }
                        if out.last() == Some(&mov(a, 31)) {
                            out.pop();
                        }
                        sp -= 1;
                        let store = j / 3 % 2 != 0;
                        (FIXED + j, 1 + u32::from(store), !store)
                    } else {
                        let i = match i {
                            0..=9 => i,
                            NATIVE_GUARD..NATIVE_FIRST => 10 + (i - NATIVE_GUARD),
                            _ => return Err(INVALID),
                        };
                        let (n, returns) = SIGNATURES[i as usize];
                        (i, n, returns)
                    };
                sp = sp.checked_sub(n).ok_or(INVALID)?;
                for r in 0..sp {
                    out.push(0xf90003e0 | ((12 + r) << 10) | r)
                }
                if sp > 0 {
                    for r in 0..n {
                        out.push(mov(r, r + sp))
                    }
                }
                // Append the machine argument after moving the guest arguments.
                // Only the 68000 condition-code helper is stateless.
                if i != 8 {
                    out.push(0xf9400000 | (MACHINE_SLOT << 10) | (31 << 5) | n);
                }
                out.push(0xf9400290 | i << 10);
                out.push(0xd63f0200);
                if returns && sp > 0 {
                    out.push(mov(sp, 0))
                }
                for r in 0..sp {
                    out.push(0xf94003e0 | ((12 + r) << 10) | r)
                }
                bases &= (1 << sp) - 1;
                sp += u32::from(returns)
            }
            Loop { .. } => labels.push(Label {
                start: Some(out.len()),
                ..Default::default()
            }),
            Block { .. } => labels.push(Label::default()),
            If { .. } => {
                sp -= 1;
                labels.push(Label {
                    start: None,
                    jumps: vec![out.len()],
                });
                out.push(0x34000000 | sp)
            }
            Else => {
                let j = labels
                    .last_mut()
                    .ok_or(INVALID)?
                    .jumps
                    .last_mut()
                    .ok_or(INVALID)?;
                let at = out.len();
                patch(out, *j, at + 1)?;
                *j = at;
                out.push(0x14000000)
            }
            Br { relative_depth: d } | BrIf { relative_depth: d } => {
                let label = labels.iter_mut().rev().nth(d as usize).ok_or(INVALID)?;
                label.jumps.push(out.len());
                if matches!(ins, Br { .. }) {
                    out.push(0x14000000)
                } else {
                    sp -= 1;
                    out.push(0x35000000 | sp)
                }
            }
            BrTable { targets } => {
                sp -= 1;
                // Most entries start at instruction zero. Skip comparisons
                // for all other suffixes on a full-block transfer.
                if targets.len() > 2 {
                    labels.last_mut().ok_or(INVALID)?.jumps.push(out.len());
                    out.push(0x34000000 | sp);
                }
                for (i, d) in targets.targets().enumerate().skip(1) {
                    let d = d.map_err(|_| INVALID)?;
                    out.push(0x7100001f | (i as u32) << 10 | sp << 5);
                    labels
                        .iter_mut()
                        .rev()
                        .nth(d as usize)
                        .ok_or(INVALID)?
                        .jumps
                        .push(out.len());
                    out.push(0x54000000);
                }
            }
            End if !labels.is_empty() => {
                let label = labels.pop().unwrap();
                let dest = label.start.unwrap_or(out.len());
                for i in label.jumps {
                    patch(out, i, dest)?
                }
            }
            // Some blocks finish with an explicit return and an unreachable End.
            End if sp == 0 && out.last() == Some(&0xd65f0360) => {}
            Return | End => {
                if sp != u32::from(!fx) {
                    return Err("Unexpected result stack");
                }
                out.push(0xd65f0360); // ret x27
                sp = 0;
            }
            Select => {
                let d = sp - 3;
                out.push(0x7100001f | a << 5);
                out.push(0x1a801000 | b << 16 | d << 5 | d);
                sp -= 2
            }
            I32Eqz | I64Eqz => {
                out.push(
                    (if matches!(ins, I64Eqz) {
                        0xf100001f
                    } else {
                        0x7100001f
                    }) | a << 5,
                );
                out.push(0x1a9f17e0 | a)
            }
            I32Extend8S => out.push(0x13001c00 | a << 5 | a),
            I32Extend16S => out.push(0x13003c00 | a << 5 | a),
            I64ExtendI32S => out.push(0x93407c00 | a << 5 | a),
            I32WrapI64 | I64ExtendI32U => out.push(0x2a0003e0 | a << 16 | a),
            I32Eq | I32Ne | I32GeS | I32GeU | I32GtS | I32GtU | I32LtS | I32LtU => {
                let cond = match ins {
                    I32Eq => 0,
                    I32Ne => 1,
                    I32GeS => 10,
                    I32GeU => 2,
                    I32GtS => 12,
                    I32GtU => 8,
                    I32LtS => 11,
                    _ => 3,
                };
                out.push(0x6b00001f | a << 16 | b << 5);
                out.push(0x1a9f07e0 | (cond ^ 1) << 12 | b);
                sp -= 1
            }
            I32RemS | I32RemU => {
                out.push(
                    (if matches!(ins, I32RemS) {
                        0x1ac00c10
                    } else {
                        0x1ac00810
                    }) | a << 16
                        | b << 5,
                );
                out.push(0x1b008200 | a << 16 | b << 10 | b);
                sp -= 1
            }
            _ => {
                let op = match ins {
                    I32Add => 0x0b000000,
                    I32Sub => 0x4b000000,
                    I32And => 0x0a000000,
                    I32Or => 0x2a000000,
                    I32Xor => 0x4a000000,
                    I32Shl => 0x1ac02000,
                    I32ShrS => 0x1ac02800,
                    I32ShrU => 0x1ac02400,
                    I32Mul => 0x1b007c00,
                    I32DivU => 0x1ac00800,
                    I32Rotl => {
                        out.push(0x4b0003e0 | a << 16 | a);
                        0x1ac02c00
                    }
                    I32Rotr => 0x1ac02c00,
                    I64And => 0x8a000000,
                    I64Or => 0xaa000000,
                    I64Mul => 0x9b007c00,
                    I64Add => 0x8b000000,
                    I64Sub => 0xcb000000,
                    I64Shl => 0x9ac02000,
                    I64ShrU => 0x9ac02400,
                    I64ShrS => 0x9ac02800,
                    I64DivS => 0x9ac00c00,
                    _ => return Err(INVALID),
                };
                out.push(op | args);
                bases &= !(1 << b);
                sp -= 1
            }
        }
    }
    Ok(())
}

#[test]
fn sound_branches_validate_live_bytes_and_stop_on_cycle_debt() {
    // MOVEQ #1,D0 / ADDQ.L #1,D0 / BRA.S back to ADDQ
    // A second driver exercises table offsets and both branch directions.
    let mut m = Machine::sound_unit(0);
    m.p.add_driver(vec![0x60, 0xfe]);
    let image = [0x70, 0x01, 0x52, 0x80, 0x60, 0xfc];
    m.p.add_driver(image.to_vec());
    let raw = Code::compile(&m.p).unwrap();
    let code = unsafe { Code::load(&raw, m.p.audio_bytes / 2 + 2).unwrap() };
    m.driver = 1;
    m.active = 2;
    m.sound = true;
    m.ram[crate::SOUND..crate::SOUND + image.len()].copy_from_slice(&image);
    m.cpus[2].budget = 35;
    unsafe { code.run(&mut m, false) };
    let cpu = &m.cpus[2];
    assert_eq!((cpu.r[0], cpu.pc(), cpu.budget, cpu.count), (3, 4, -5, 4));
    // Patch the target. Only the initial instruction may be charged.
    m.ram[crate::SOUND + 3] ^= 1;
    m.cpus[2].r[crate::emit::PC as usize] = 0;
    m.cpus[2].budget = 40;
    unsafe { code.run(&mut m, false) };
    let cpu = &m.cpus[2];
    assert_eq!((cpu.r[0], cpu.pc(), cpu.budget, cpu.count), (1, 2, 30, 5));
    assert!(!m.sound);
    assert_eq!(m.fault68, 1);
}

#[test]
fn sound_links_check_all_extension_words() {
    // MOVEQ #1,D0 / MOVE.L #$12345678,D0 / ADDI.W #2,D0
    let image = [
        0x70, 1, 0x20, 0x3c, 0x12, 0x34, 0x56, 0x78, 0x06, 0x40, 0, 2,
    ];
    let mut m = Machine::sound_unit(0);
    m.p.add_driver(image.to_vec());
    let raw = Code::compile(&m.p).unwrap();
    let code = unsafe { Code::load(&raw, m.p.audio_bytes / 2 + 2).unwrap() };
    m.active = 2;
    for (patch, charged, result) in [
        (None, 3, 0x1234567a),
        (Some(7), 1, 1),
        (Some(11), 2, 0x12345678),
    ] {
        m.cpus[2] = Default::default();
        m.cpus[2].budget = 30;
        m.sound = true;
        m.fault68 = 0;
        m.ram[crate::SOUND..crate::SOUND + image.len()].copy_from_slice(&image);
        if let Some(i) = patch {
            m.ram[crate::SOUND + i] ^= 1;
        }
        unsafe { code.run(&mut m, false) };
        assert_eq!(m.cpus[2].count, charged);
        assert_eq!(m.cpus[2].r[0], result);
        assert_eq!(m.fault68, u32::from(patch.is_some()));
    }
}
