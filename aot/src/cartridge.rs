//! Data on the cartridge bus. No cartridge contents are executable mappings.
#[derive(Default)]
pub(crate) struct Slot {
    id: u8,
    pub data: Vec<u8>,
    pub writes: u32,
}

const ID: u32 = 0x04ff_ffff;
const POWER: u8 = 0x21;
const SMALL: u8 = 0x5a;
const LARGE: u8 = 0x5c;

impl Slot {
    pub fn select(&mut self, mode: u32) -> bool {
        let (id, len) = match mode {
            0 => (0, 0),
            1 => (POWER, 512 * 1024),
            2 => (SMALL, 1024 * 1024),
            3 => (LARGE, 4 * 1024 * 1024),
            _ => return false,
        };
        *self = Self {
            id,
            data: vec![0; len],
            writes: 0,
        };
        if id == POWER {
            for chunk in self.data[..512].as_chunks_mut::<16>().0 {
                chunk.copy_from_slice(b"BackUpRam Format");
            }
        }
        true
    }
    fn address(&self, addr: u32) -> Option<usize> {
        let bank = addr >> 20;
        let offset = match self.id {
            POWER if (0x40..0x50).contains(&bank) && addr != ID && addr & 1 != 0 => {
                (addr & 0xfffff) >> 1
            }
            SMALL if bank == 0x24 || bank == 0x26 => ((bank - 0x24) << 18) + (addr & 0x7ffff),
            LARGE if (0x24..0x28).contains(&bank) => addr & 0x3fffff,
            _ => return None,
        };
        Some(offset as usize)
    }
    pub fn read(&self, addr: u32, size: u32) -> u32 {
        if self.id == 0 {
            return u32::MAX;
        }
        let mut value = 0u32;
        for a in addr..addr + size {
            let lane = if a == ID {
                self.id
            } else {
                self.address(a).map_or(255, |i| self.data[i])
            };
            value = value << 8 | u32::from(lane);
        }
        // MOV.B and MOV.W sign extend on the SH-2.
        match size {
            1 => value as i8 as u32,
            2 => value as i16 as u32,
            _ => value,
        }
    }
    pub fn write(&mut self, addr: u32, size: u32, value: u32) {
        let mut dirty = false;
        for lane in 0..size {
            if let Some(i) = self.address(addr + lane) {
                let byte = (value >> (8 * (size - 1 - lane))) as u8;
                dirty |= self.data[i] != byte;
                self.data[i] = byte;
            }
        }
        if dirty && self.id == POWER {
            self.writes = self.writes.wrapping_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn power_memory_lanes_mirrors_and_id() {
        let mut slot = Slot::default();
        assert_eq!(slot.read(ID, 1), u32::MAX);
        assert!(slot.select(1));
        assert_eq!(slot.read(ID - 3, 4), 0xff00ff21);
        assert_eq!(slot.read(0x04000000, 4), 0xff42ff61);
        assert_eq!(&slot.data[496..512], b"BackUpRam Format");
        slot.write(0x04001000, 4, 0x12345678);
        assert_eq!(slot.read(0x04101000, 4), 0xff34ff78);
        slot.write(0x04001000, 4, 0xab34cd78);
        slot.write(ID, 1, 0);
        assert_eq!(slot.read(ID, 1), 0x21);
        assert_eq!(slot.writes, 1);
        slot.write(0x040fffff, 1, 0xe1);
        assert_eq!(slot.read(0x04efffff, 1), 0xffffffe1);
        assert_eq!(slot.read(ID, 1), 0x21);
        assert!(slot.select(0));
        assert_eq!(slot.read(0x04001000, 4), u32::MAX);
    }
    #[test]
    fn expansion_banks_and_reset() {
        let mut slot = Slot::default();
        for mode in [2, 3] {
            assert!(slot.select(mode));
            assert_eq!(slot.read(ID, 1), if mode == 2 { 0x5a } else { 0x5c });
            assert_eq!(slot.read(0x02400000, 4), 0);
            slot.write(0x02400000, 4, 0x87654321);
            slot.write(0x02600000, 4, 0x12345678);
            assert_eq!(slot.read(0x02400000, 2), 0xffff8765);
            assert_eq!(slot.read(0x02600000, 4), 0x12345678);
            assert_eq!(
                slot.read(0x02480000, 4),
                if mode == 2 { 0x87654321 } else { 0 }
            );
            assert_eq!(
                slot.read(0x02500000, 4),
                if mode == 2 { u32::MAX } else { 0 }
            );
            slot.write(0x027fffff, 1, 41);
            assert_eq!(
                slot.read(0x027fffff, 1),
                if mode == 2 { u32::MAX } else { 41 }
            );
            assert_eq!(slot.writes, 0);
        }
    }
}
