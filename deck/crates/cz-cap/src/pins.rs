pub const SPI_CAP_PRIMARY: &str = "/dev/spidev0.1";
pub const SPI_NFC: &str = "/dev/spidev0.2";
/// Counts the messages of `SPI_CAP_PRIMARY`, each when it begins.
pub const SPI_CAP_MESSAGES: &str = "/sys/bus/spi/devices/spi0.1/statistics/messages";
pub const I2C_BUS: &str = "/dev/i2c-1";
pub const PI4IOE_ADDR: u16 = 0x43;
pub const UART_DEV: &str = "/dev/ttyS0";
pub const GPS_BAUD: u32 = 115_200;
pub const GPIOCHIP: &str = "/dev/gpiochip0";
pub const NFC_OVERLAY: &str = "spi0-spidev2-gpio22-overlay";

pub const GPIO_LORA_RST: u32 = 26;
pub const GPIO_LORA_DIO1: u32 = 23;
pub const GPIO_LORA_BUSY: u32 = 22;

pub const GPIO_CC1101_POWER_EN: u32 = 26;
pub const GPIO_NFC_IRQ: u32 = 23;
pub const GPIO_NFC_CS2: u32 = 22;
pub const GPIO_CC1101_RF_SW0: u32 = 14;
pub const GPIO_CC1101_GDO0: u32 = 15;

/// Not on the header: the pulse output of the LCD.
pub const GPIO_LCD_TE: u32 = 5;

pub const LED_EXT_5V: &str = "sys/class/leds/ext_5v_out/brightness";
pub const LED_EXT_USB_MUX: &str = "sys/class/leds/ext_usb_gpio_fun/brightness";
pub const LED_GROVE_5V: &str = "sys/class/leds/grove_5v_out/brightness";
pub const LED_GROVE_FUN: &str = "sys/class/leds/grove_fun/brightness";
pub const LCD_SPI_RESET: &str = "sys/bus/spi/devices/spi0.0/reset";
pub const LCD_DRM: &str = "sys/bus/spi/devices/spi0.0/drm";
pub const LCD_INIT: &str = "lib/firmware/cardputerzero,st7789v_lcd.bin";
