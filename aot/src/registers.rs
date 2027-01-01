//! Register data flow for one translated SH-2 block. A block can be
//! entered at any instruction, including after a skipped definition.
use super::*;

pub(super) trait Registers {
    fn read_reg(&mut self, r: u32);
    fn begin_write(&mut self, r: u32);
    fn write_reg(&mut self, r: u32);
}
impl Registers for Function {
    fn read_reg(&mut self, r: u32) {
        self.instruction(&LocalGet(0)).instruction(&I32Load(mem(r)));
    }
    fn begin_write(&mut self, _: u32) {
        self.instruction(&LocalGet(0));
    }
    fn write_reg(&mut self, r: u32) {
        self.instruction(&I32Store(mem(r)));
    }
}

#[derive(Clone, Copy)]
enum Access {
    Read,
    Destination,
    Write,
}

#[derive(Default)]
pub(super) struct BlockCode {
    // Preserve encoded instructions and splice register operations into
    // their byte positions once the complete block's uses are known.
    bytes: Vec<u8>,
    accesses: Vec<(usize, u32, Access)>,
    uses: [u8; PC as usize],
    written: u32,
    barrier: bool,
}

impl Registers for BlockCode {
    fn read_reg(&mut self, r: u32) {
        if r >= PC {
            LocalGet(0).encode(&mut self.bytes);
            I32Load(mem(r)).encode(&mut self.bytes);
            return;
        }
        self.uses[r as usize] += 1;
        self.accesses.push((self.bytes.len(), r, Access::Read));
    }
    fn begin_write(&mut self, r: u32) {
        self.accesses
            .push((self.bytes.len(), r, Access::Destination));
    }
    fn write_reg(&mut self, r: u32) {
        self.uses[r as usize] += 1;
        self.written |= 1 << r;
        self.accesses.push((self.bytes.len(), r, Access::Write));
    }
}
impl BlockCode {
    pub(super) fn reset(&mut self) {
        self.bytes.clear();
        self.accesses.clear();
        self.uses.fill(0);
        self.written = 0;
        self.barrier = false;
    }
    pub(super) fn load(&mut self, size: u32) {
        LocalGet(0).encode(&mut self.bytes);
        Call(HIGH_READ + size.trailing_zeros()).encode(&mut self.bytes);
    }
    pub(super) fn store(&mut self, size: u32) {
        self.barrier = true;
        LocalGet(0).encode(&mut self.bytes);
        Call(HIGH_WRITE + size.trailing_zeros()).encode(&mut self.bytes);
    }
    pub(super) fn instruction(&mut self, op: &Instruction<'_>) {
        // Bus writes, traps and helpers that update architectural registers
        // must observe the exact state at their call site.
        self.barrier |= matches!(op, Call(i) if *i != READ) || matches!(op, Return);
        op.encode(&mut self.bytes);
    }
    pub(super) fn lower(&self) -> Function {
        let mut slots = [0u32; PC as usize];
        let mut count = 0;
        if !self.barrier {
            for (r, &uses) in self.uses.iter().enumerate() {
                if uses >= 3 {
                    count += 1;
                    slots[r] = W + count;
                }
            }
        }
        let mut f = if count == 0 {
            Function::new([(4, I32), (1, ValType::I64)])
        } else {
            Function::new([(4, I32), (1, ValType::I64), (count, I32)])
        };
        // Seed locals before the entry switch. Never assume execution
        // started at word zero or that the first assignment was reached.
        for (r, &local) in slots.iter().enumerate() {
            if local != 0 {
                f.read_reg(r as u32);
                f.instruction(&LocalSet(local));
            }
        }
        let mut prev = 0;
        for &(at, r, access) in &self.accesses {
            f.raw(self.bytes[prev..at].iter().copied());
            prev = at;
            match (slots[r as usize], access) {
                (0, Access::Read) => f.read_reg(r),
                (0, Access::Destination) => f.begin_write(r),
                (0, Access::Write) => f.write_reg(r),
                (local, Access::Read) => {
                    f.instruction(&LocalGet(local));
                }
                (_, Access::Destination) => (),
                (local, Access::Write) => {
                    f.instruction(&LocalSet(local));
                }
            }
        }
        f.raw(self.bytes[prev..].iter().copied());
        for (r, &local) in slots.iter().enumerate() {
            if local != 0 && self.written & (1 << r) != 0 {
                f.begin_write(r as u32);
                f.instruction(&LocalGet(local));
                f.write_reg(r as u32);
            }
        }
        f
    }
}
