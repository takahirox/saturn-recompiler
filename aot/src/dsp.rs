//! SCU program/data ports. Only a byte-identical image linked at build time
//! can execute. The instruction generator lives in emit::dsp_code.
use crate::emit::PC;
pub type Image = [u32; 256];
pub const DATA: u32 = 32;
pub const FLAGS: u32 = 17;
pub const NEXT: u32 = 18;
pub const HALT: u32 = 19;
const EX: u32 = 1 << 16;
const END: u32 = 1 << 18;
pub struct Dsp {
    pub ram: Image,
    pub r: [u32; 288],
    pub unknown: Vec<Image>,
    pub previous: usize,
    pub count: u64,
    pub index: usize,
    pub running: bool,
    pub missing: bool,
    pub budget: i32,
    pub base: usize,
    addr: usize,
    ctrl: u32,
}
impl Default for Dsp {
    fn default() -> Self {
        Self {
            ram: [0; 256],
            r: [0; 288],
            unknown: Vec::new(),
            index: 0,
            running: false,
            missing: false,
            budget: 0,
            base: 0,
            previous: 0,
            count: 0,
            addr: 0,
            ctrl: 0,
        }
    }
}
impl Dsp {
    pub fn control(&mut self, v: u32, programs: &[Image]) {
        if v & 0x8000 != 0 {
            self.index = v as usize & 255;
        }
        self.ctrl = v & 0x38000;
        self.running = false;
        if v & EX == 0 {
            return;
        }
        let Some(i) = programs.iter().position(|im| im == &self.ram) else {
            self.missing = true;
            if self.unknown.len() < 8 && !self.unknown.contains(&self.ram) {
                self.unknown.push(self.ram);
            }
            return;
        };
        self.base = i * 256;
        self.r[PC as usize] = self.index as u32;
        self.r[NEXT as usize] = 256;
        self.r[HALT as usize] = 0;
        self.running = true;
    }
    pub fn status(&mut self) -> u32 {
        let value = self.ctrl | self.index as u32 | (self.r[FLAGS as usize] << 20);
        self.ctrl &= !END;
        value
    }
    pub fn upload(&mut self, v: u32) {
        if self.running {
            self.running = false;
            self.missing = true
        }
        self.ram[self.index] = v;
        self.index = (self.index + 1) & 255;
    }
    pub fn address(&mut self, v: u32) {
        self.addr = v as usize & 255
    }
    pub fn data(&mut self) -> &mut u32 {
        let pos = self.addr;
        self.addr = (pos & 192) | ((pos + 1) & 63);
        &mut self.r[DATA as usize + pos]
    }
    pub fn link(&mut self, offset: usize, irq: &mut u32) -> i32 {
        self.index = self.r[PC as usize] as usize & 255;
        match self.r[HALT as usize] {
            0 => {}
            n => {
                self.running = false;
                self.ctrl &= !EX;
                if n == 2 {
                    self.ctrl |= END;
                    *irq |= 32
                }
                if n == 3 {
                    self.missing = true
                }
                return -1;
            }
        }
        if !self.running || self.budget <= 0 {
            return -1;
        }
        self.count += 1;
        self.budget -= 1;
        (offset + self.base + self.index) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_image_never_signals_completion() {
        let mut d = Dsp::default();
        d.upload(0xf8000000);
        d.control(EX | 0x8000, &[]);
        assert!(d.missing);
        assert!(!d.running);
        assert_eq!(d.status() & END, 0);
        assert_eq!(d.unknown.len(), 1);
    }
    #[test]
    fn exact_link_and_end_irq() {
        let mut d = Dsp::default();
        let mut irq = 0;
        d.upload(0xf8000000);
        d.control(EX | 0x8000, &[d.ram]);
        d.budget = 4;
        assert_eq!(d.link(41, &mut irq), 41);
        d.r[HALT as usize] = 2;
        assert_eq!(d.link(41, &mut irq), -1);
        assert_eq!(irq, 32);
        assert_eq!(d.status() & (EX | END), END);
        assert_eq!(d.status() & (EX | END), 0);
        d.control(EX | 0x8000, &[d.ram]);
        d.upload(0x80000000);
        assert!(d.missing && !d.running);
    }

    #[test]
    fn cpu_data_port_wraps_in_bank() {
        let mut dsp = Dsp::default();
        dsp.address(127);
        *dsp.data() = 123;
        *dsp.data() = 456;
        dsp.address(64);
        assert_eq!(*dsp.data(), 456);
        dsp.address(127);
        assert_eq!(*dsp.data(), 123);
    }
}
