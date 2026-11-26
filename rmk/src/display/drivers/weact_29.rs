//! SPI driver for the WeAct 2.9" black/white/red e-paper panel.
//!
//! The panel is 128x296 and is compatible with the SSD1680/SSD1683 command set.
//! It uses RMK's [`BinaryColor`] framebuffer convention: [`BinaryColor::On`]
//! draws black and the red plane is kept blank.

use core::convert::Infallible;
use core::sync::atomic::{AtomicBool, Ordering};

use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_hal::digital::{InputPin, OutputPin};
use embedded_hal_async::spi::SpiBus as AsyncSpiBus;

use super::super::DisplayDriver;

/// Panel width in pixels.
pub const WIDTH: usize = 128;
/// Panel height in pixels.
pub const HEIGHT: usize = 296;
/// Bytes needed for one monochrome plane.
pub const FRAMEBUFFER_LEN: usize = WIDTH * HEIGHT / 8;
const STRIDE: usize = WIDTH / 8;

/// Maximum partial refreshes before forcing a full refresh.
pub const MAX_PARTIAL_REFRESHES: u8 = 8;

static FULL_REFRESH_REQUESTED: AtomicBool = AtomicBool::new(false);
const BLANK_RED_PLANE: [u8; FRAMEBUFFER_LEN] = [0; FRAMEBUFFER_LEN];

const SW_RESET: u8 = 0x12;
const DATA_ENTRY_MODE: u8 = 0x11;
const RAM_X_RANGE: u8 = 0x44;
const RAM_Y_RANGE: u8 = 0x45;
const RAM_X_ADDRESS: u8 = 0x4E;
const RAM_Y_ADDRESS: u8 = 0x4F;
const TEMPERATURE: u8 = 0x1A;
const UPDATE_CONTROL: u8 = 0x22;
const ACTIVATE_UPDATE: u8 = 0x20;
const SLEEP: u8 = 0x10;
const WRITE_BW_RAM: u8 = 0x24;
const WRITE_RED_RAM: u8 = 0x26;

const FULL_UPDATE: u8 = 0xF7;
const PARTIAL_UPDATE: u8 = 0x0C;

/// Ask the driver to use a full refresh on the next flush.
///
/// The renderer calls this when the host connection changes; e-paper panels
/// retain ghost images after repeated partial updates.
pub(crate) fn request_full_refresh() {
    FULL_REFRESH_REQUESTED.store(true, Ordering::Release);
}

#[cfg(test)]
pub(crate) fn take_full_refresh_requested() -> bool {
    FULL_REFRESH_REQUESTED.swap(false, Ordering::AcqRel)
}

/// WeAct 2.9" e-paper driver using an async SPI bus and discrete control pins.
///
/// `SPI` must implement [`embedded_hal_async::spi::SpiBus`] with `u8` words.
/// The chip-select pin is owned by this driver, so the SPI bus can be shared
/// with other devices when a bus manager is used.
pub struct Weact29Eink<SPI, CS, DC, RST, BUSY> {
    spi: SPI,
    cs: CS,
    dc: DC,
    rst: RST,
    busy: BUSY,
    bw: [u8; FRAMEBUFFER_LEN],
    partial_refreshes: u8,
}

impl<SPI, CS, DC, RST, BUSY> Weact29Eink<SPI, CS, DC, RST, BUSY>
where
    SPI: AsyncSpiBus<u8>,
    CS: OutputPin,
    DC: OutputPin,
    RST: OutputPin,
    BUSY: InputPin,
{
    /// Wrap an SPI bus and the panel's control pins.
    pub fn new(spi: SPI, cs: CS, dc: DC, rst: RST, busy: BUSY) -> Self {
        Self {
            spi,
            cs,
            dc,
            rst,
            busy,
            bw: [0; FRAMEBUFFER_LEN],
            partial_refreshes: 0,
        }
    }

    async fn wait_until_ready(&mut self) {
        // Busy is active high. Bound the wait so a disconnected panel cannot
        // permanently stall the display task.
        for _ in 0..1000 {
            if self.busy.is_low().unwrap_or(false) {
                return;
            }
            embassy_time::Timer::after_millis(10).await;
        }
    }

    async fn write_command(&mut self, command: u8) {
        self.cs.set_low().ok();
        self.dc.set_low().ok();
        self.spi.write(&[command]).await.ok();
        self.spi.flush().await.ok();
        self.cs.set_high().ok();
    }

    async fn write_data(&mut self, data: &[u8]) {
        self.cs.set_low().ok();
        self.dc.set_high().ok();
        for chunk in data.chunks(64) {
            self.spi.write(chunk).await.ok();
        }
        self.spi.flush().await.ok();
        self.cs.set_high().ok();
    }

    async fn write_ram(&mut self, command: u8, data: &[u8]) {
        let Self { spi, cs, dc, .. } = self;
        write_ram(spi, cs, dc, command, data).await;
    }

    async fn set_ram_window(&mut self) {
        self.write_command(DATA_ENTRY_MODE).await;
        self.write_data(&[0x03]).await;
        self.write_command(RAM_X_RANGE).await;
        self.write_data(&[0x00, STRIDE as u8 - 1]).await;
        self.write_command(RAM_Y_RANGE).await;
        self.write_data(&[0x00, 0x00, (HEIGHT - 1) as u8, ((HEIGHT - 1) >> 8) as u8])
            .await;
        self.write_command(RAM_X_ADDRESS).await;
        self.write_data(&[0x00]).await;
        self.write_command(RAM_Y_ADDRESS).await;
        self.write_data(&[0x00, 0x00]).await;
        self.write_command(TEMPERATURE).await;
        self.write_data(&[0x25]).await;
    }

    async fn update(&mut self, full: bool) {
        self.set_ram_window().await;
        let Self { spi, cs, dc, bw, .. } = self;
        write_ram(spi, cs, dc, WRITE_BW_RAM, bw).await;
        write_ram(spi, cs, dc, WRITE_RED_RAM, &BLANK_RED_PLANE).await;
        self.write_command(UPDATE_CONTROL).await;
        self.write_data(&[if full { FULL_UPDATE } else { PARTIAL_UPDATE }])
            .await;
        self.write_command(ACTIVATE_UPDATE).await;
        self.wait_until_ready().await;
        self.write_command(SLEEP).await;
        self.write_data(&[0x01]).await;
    }
}

impl<SPI, CS, DC, RST, BUSY> OriginDimensions for Weact29Eink<SPI, CS, DC, RST, BUSY> {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl<SPI, CS, DC, RST, BUSY> DrawTarget for Weact29Eink<SPI, CS, DC, RST, BUSY> {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(Point { x, y }, color) in pixels {
            if !(0..WIDTH as i32).contains(&x) || !(0..HEIGHT as i32).contains(&y) {
                continue;
            }
            set_pixel(&mut self.bw, x as usize, y as usize, color);
        }
        Ok(())
    }
}

impl<SPI, CS, DC, RST, BUSY> DisplayDriver for Weact29Eink<SPI, CS, DC, RST, BUSY>
where
    SPI: AsyncSpiBus<u8>,
    CS: OutputPin,
    DC: OutputPin,
    RST: OutputPin,
    BUSY: InputPin,
{
    async fn init(&mut self) {
        self.cs.set_high().ok();
        self.dc.set_low().ok();
        self.rst.set_low().ok();
        embassy_time::Timer::after_millis(20).await;
        self.rst.set_high().ok();
        embassy_time::Timer::after_millis(20).await;
        self.write_command(SW_RESET).await;
        self.wait_until_ready().await;
        FULL_REFRESH_REQUESTED.store(true, Ordering::Release);
        self.partial_refreshes = 0;
    }

    async fn flush(&mut self) {
        let full =
            FULL_REFRESH_REQUESTED.swap(false, Ordering::AcqRel) || self.partial_refreshes >= MAX_PARTIAL_REFRESHES;
        self.update(full).await;
        if full {
            self.partial_refreshes = 0;
        } else {
            self.partial_refreshes += 1;
        }
    }
}

async fn write_ram<SPI, CS, DC>(spi: &mut SPI, cs: &mut CS, dc: &mut DC, command: u8, data: &[u8])
where
    SPI: AsyncSpiBus<u8>,
    CS: OutputPin,
    DC: OutputPin,
{
    cs.set_low().ok();
    dc.set_low().ok();
    spi.write(&[command]).await.ok();
    dc.set_high().ok();
    for chunk in data.chunks(64) {
        spi.write(chunk).await.ok();
    }
    spi.flush().await.ok();
    cs.set_high().ok();
}

fn set_pixel(buffer: &mut [u8], x: usize, y: usize, color: BinaryColor) {
    let index = y * STRIDE + x / 8;
    let mask = 0x80 >> (x % 8);
    if let Some(byte) = buffer.get_mut(index) {
        match color {
            BinaryColor::On => *byte |= mask,
            BinaryColor::Off => *byte &= !mask,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framebuffer_uses_msb_first_pixels() {
        let mut buffer = [0u8; FRAMEBUFFER_LEN];
        set_pixel(&mut buffer, 0, 0, BinaryColor::On);
        set_pixel(&mut buffer, 7, 0, BinaryColor::On);
        set_pixel(&mut buffer, 8, 0, BinaryColor::On);
        set_pixel(&mut buffer, 127, 295, BinaryColor::On);
        assert_eq!(buffer[0], 0b1000_0001);
        assert_eq!(buffer[1], 0b1000_0000);
        assert_eq!(buffer[FRAMEBUFFER_LEN - 1], 0b0000_0001);

        set_pixel(&mut buffer, 0, 0, BinaryColor::Off);
        assert_eq!(buffer[0], 0b0000_0001);
    }
}
