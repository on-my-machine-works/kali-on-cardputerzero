use std::io;

use serde::{Deserialize, Serialize};

use crate::io::I2cBus;

pub const REG_CHIP_ID: u8 = 0x01;
pub const REG_IO_DIR: u8 = 0x03;
pub const REG_OUT_STATE: u8 = 0x05;
pub const REG_OUT_HIZ: u8 = 0x07;
pub const REG_PULL_EN: u8 = 0x0B;
pub const REG_PULL_SEL: u8 = 0x0D;
pub const REG_INPUT_STATUS: u8 = 0x0F;

const PIN_LORA_ANT_SW: u8 = 0x01;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpanderRegs {
    pub chip_id: u8,
    pub io_dir: u8,
    pub out_state: u8,
    pub out_hiz: u8,
}

pub fn is_valid_chip_id(id: u8) -> bool {
    (id & 0xFC) == 0xA0
}

pub struct Pi4ioe<B: I2cBus> {
    bus: B,
}

impl<B: I2cBus> Pi4ioe<B> {
    pub fn new(bus: B) -> Self {
        Self { bus }
    }

    pub fn into_inner(self) -> B {
        self.bus
    }

    pub fn chip_id(&mut self) -> io::Result<u8> {
        self.bus.read_reg(REG_CHIP_ID)
    }

    pub fn read_state(&mut self) -> io::Result<ExpanderRegs> {
        Ok(ExpanderRegs {
            chip_id: self.bus.read_reg(REG_CHIP_ID)?,
            io_dir: self.bus.read_reg(REG_IO_DIR)?,
            out_state: self.bus.read_reg(REG_OUT_STATE)?,
            out_hiz: self.bus.read_reg(REG_OUT_HIZ)?,
        })
    }

    /// Cap LoRa-1262 routes the FM8625H antenna switch / LNA enable on P0 only;
    /// driving other expander pins high causes ~30 dB attenuation.
    pub fn enable_lora_rf_path(&mut self) -> io::Result<()> {
        let dir = self.bus.read_reg(REG_IO_DIR)?;
        self.bus.write_reg(REG_IO_DIR, dir | PIN_LORA_ANT_SW)?;

        let hiz = self.bus.read_reg(REG_OUT_HIZ)?;
        self.bus.write_reg(REG_OUT_HIZ, hiz & !PIN_LORA_ANT_SW)?;

        let out = self.bus.read_reg(REG_OUT_STATE)?;
        self.bus.write_reg(REG_OUT_STATE, out | PIN_LORA_ANT_SW)?;
        Ok(())
    }

    pub fn disable_lora_rf_path(&mut self) -> io::Result<()> {
        let out = self.bus.read_reg(REG_OUT_STATE)?;
        self.bus.write_reg(REG_OUT_STATE, out & !PIN_LORA_ANT_SW)?;
        Ok(())
    }

    pub fn restore_state(&mut self, regs: &ExpanderRegs) -> io::Result<()> {
        self.bus.write_reg(REG_IO_DIR, regs.io_dir)?;
        self.bus.write_reg(REG_OUT_HIZ, regs.out_hiz)?;
        self.bus.write_reg(REG_OUT_STATE, regs.out_state)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeRegs([u8; 16]);

    impl I2cBus for FakeRegs {
        fn read_reg(&mut self, reg: u8) -> io::Result<u8> {
            Ok(self.0[reg as usize & 0x0F])
        }

        fn write_reg(&mut self, reg: u8, val: u8) -> io::Result<()> {
            self.0[reg as usize & 0x0F] = val;
            Ok(())
        }
    }

    #[test]
    fn chip_id_check() {
        assert!(is_valid_chip_id(0xA0));
        assert!(is_valid_chip_id(0xA2));
        assert!(!is_valid_chip_id(0x00));
        assert!(!is_valid_chip_id(0xFF));
    }

    #[test]
    fn enable_and_disable_preserve_upper_bits() {
        let mut regs = [0u8; 16];
        regs[REG_CHIP_ID as usize] = 0xA0;
        regs[REG_IO_DIR as usize] = 0b1010_0100;
        regs[REG_OUT_STATE as usize] = 0b0101_1010;
        regs[REG_OUT_HIZ as usize] = 0b1111_0111;

        let mut exp = Pi4ioe::new(FakeRegs(regs));
        let before = exp.read_state().unwrap();
        assert_eq!(before.chip_id, 0xA0);

        exp.enable_lora_rf_path().unwrap();
        let on = exp.read_state().unwrap();
        assert_eq!(on.io_dir, 0b1010_0101);
        assert_eq!(on.out_hiz, 0b1111_0110);
        assert_eq!(on.out_state, 0b0101_1011);

        exp.disable_lora_rf_path().unwrap();
        let off = exp.read_state().unwrap();
        assert_eq!(off.io_dir, 0b1010_0101);
        assert_eq!(off.out_hiz, 0b1111_0110);
        assert_eq!(off.out_state, 0b0101_1010);

        exp.restore_state(&before).unwrap();
        assert_eq!(exp.read_state().unwrap(), before);
    }
}
