//! SPI driver for the WeAct 1.54" black/white/yellow/red e-paper panel.
//!
//! The panel is 200x200 and is driven by a JD79660AA controller. Command
//! sequences come from the [`epdsi`] crate; this module only adapts its async
//! SPI device requirements and packs RMK's framebuffer into the panel's
//! 2-bits-per-pixel format.

use core::convert::Infallible;
use core::fmt::Debug;

use embedded_graphics::pixelcolor::{PixelColor, raw::RawU2};
use embedded_graphics::prelude::*;
use embedded_hal::digital::{InputPin, OutputPin};
use embedded_hal::spi::{ErrorKind, Operation};
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::digital::Wait;
use embedded_hal_async::spi::{ErrorType, SpiBus as AsyncSpiBus, SpiDevice};
use epdsi::controllers::Jd79660Controller;
use epdsi::panels::GDEM0154F51H;
use epdsi::{ColorChannel, EpdBuilder, EpdDriver, SpiBusWrapper};

use super::super::DisplayDriver;

/// Pixel colors supported by the quad-color panel.
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Default)]
pub enum Weact154Color {
    /// Black, raw panel code `0b00`.
    Black,
    /// White, raw panel code `0b01`.
    #[default]
    White,
    /// Yellow, raw panel code `0b10`.
    Yellow,
    /// Red, raw panel code `0b11`.
    Red,
}

impl Weact154Color {
    const fn code(self) -> u8 {
        match self {
            Self::Black => 0b00,
            Self::White => 0b01,
            Self::Yellow => 0b10,
            Self::Red => 0b11,
        }
    }
}

impl PixelColor for Weact154Color {
    type Raw = RawU2;
}

impl From<RawU2> for Weact154Color {
    fn from(raw: RawU2) -> Self {
        match raw.into_inner() {
            0b00 => Self::Black,
            0b10 => Self::Yellow,
            0b11 => Self::Red,
            _ => Self::White,
        }
    }
}

impl From<Weact154Color> for RawU2 {
    fn from(color: Weact154Color) -> Self {
        RawU2::new(color.code())
    }
}

/// Panel width in pixels.
pub const WIDTH: usize = 200;
/// Panel height in pixels.
pub const HEIGHT: usize = 200;
/// Bytes needed for one 2-bits-per-pixel frame.
pub const FRAMEBUFFER_LEN: usize = WIDTH * HEIGHT / 4;
const STRIDE: usize = WIDTH / 4;
const WHITE_BYTE: u8 = 0x55;

const INIT_TIMEOUT: embassy_time::Duration = embassy_time::Duration::from_secs(10);
const REFRESH_TIMEOUT: embassy_time::Duration = embassy_time::Duration::from_secs(35);

type PanelDriver<SPI, CS, DC, RST, BUSY> =
    EpdDriver<SpiBusWrapper<CsSpi<SPI, CS>, DC, RST, BUSY>, Jd79660Controller, GDEM0154F51H>;

/// WeAct 1.54" e-paper driver using an async SPI bus and discrete control pins.
///
/// `SPI` must implement [`embedded_hal_async::spi::SpiBus`] with `u8` words.
/// The chip-select pin is owned by this driver, so the SPI bus can be shared
/// with other devices when a bus manager is used.
pub struct Weact154Eink<SPI, CS, DC, RST, BUSY> {
    epd: PanelDriver<SPI, CS, DC, RST, BUSY>,
    frame: [u8; FRAMEBUFFER_LEN],
}

impl<SPI, CS, DC, RST, BUSY> Weact154Eink<SPI, CS, DC, RST, BUSY>
where
    SPI: AsyncSpiBus<u8>,
    CS: OutputPin,
    DC: OutputPin,
    RST: OutputPin,
    BUSY: InputPin + Wait,
{
    /// Wrap an SPI bus and the panel's control pins.
    pub fn new(spi: SPI, cs: CS, dc: DC, rst: RST, busy: BUSY) -> Self {
        let bus = SpiBusWrapper::new(CsSpi::new(spi, cs), dc, rst, busy);
        let controller = Jd79660Controller::new(WIDTH as u32, HEIGHT as u32);
        let epd = EpdBuilder::<_, GDEM0154F51H>::new(controller).build(bus);
        Self {
            epd,
            frame: [WHITE_BYTE; FRAMEBUFFER_LEN],
        }
    }
}

impl<SPI, CS, DC, RST, BUSY> OriginDimensions for Weact154Eink<SPI, CS, DC, RST, BUSY> {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl<SPI, CS, DC, RST, BUSY> DrawTarget for Weact154Eink<SPI, CS, DC, RST, BUSY> {
    type Color = Weact154Color;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(Point { x, y }, color) in pixels {
            if !(0..WIDTH as i32).contains(&x) || !(0..HEIGHT as i32).contains(&y) {
                continue;
            }
            set_pixel(&mut self.frame, x as usize, y as usize, color);
        }
        Ok(())
    }
}

impl<SPI, CS, DC, RST, BUSY> DisplayDriver for Weact154Eink<SPI, CS, DC, RST, BUSY>
where
    SPI: AsyncSpiBus<u8>,
    CS: OutputPin,
    DC: OutputPin,
    RST: OutputPin,
    BUSY: InputPin + Wait,
{
    async fn init(&mut self) {
        let mut delay = EmbassyDelay;
        embassy_time::with_timeout(INIT_TIMEOUT, self.epd.init(&mut delay))
            .await
            .ok();
    }

    async fn flush(&mut self) {
        let mut delay = EmbassyDelay;
        let epd = &mut self.epd;
        let frame = &self.frame;
        // The panel is put into deep sleep after every refresh, so each flush
        // starts with the controller's reset and init sequence.
        embassy_time::with_timeout(REFRESH_TIMEOUT, async {
            epd.init(&mut delay).await?;
            epd.write_frame(ColorChannel::BlackWhite, frame).await?;
            epd.refresh(&mut delay).await?;
            epd.sleep(&mut delay).await
        })
        .await
        .ok();
    }
}

/// Async delay backed by the Embassy timer.
struct EmbassyDelay;

impl DelayNs for EmbassyDelay {
    async fn delay_ns(&mut self, ns: u32) {
        embassy_time::Timer::after(embassy_time::Duration::from_nanos(ns as u64)).await;
    }
}

/// Error returned by [`CsSpi`], keeping SPI and chip-select failures apart.
#[derive(Debug)]
enum CsSpiError<SPIE, CSE> {
    Spi(SPIE),
    Cs(CSE),
}

impl<SPIE, CSE> embedded_hal::spi::Error for CsSpiError<SPIE, CSE>
where
    SPIE: Debug,
    CSE: Debug,
{
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

/// Adapts an exclusive async SPI bus plus a chip-select pin to [`SpiDevice`].
///
/// `embedded-hal-bus` 0.3 only ships blocking `SpiDevice` implementations, so
/// the async path needs a small wrapper that asserts CS around each
/// transaction and flushes the bus before releasing it.
struct CsSpi<SPI, CS> {
    spi: SPI,
    cs: CS,
}

impl<SPI, CS> CsSpi<SPI, CS> {
    fn new(spi: SPI, cs: CS) -> Self {
        Self { spi, cs }
    }
}

impl<SPI, CS> ErrorType for CsSpi<SPI, CS>
where
    SPI: ErrorType,
    CS: OutputPin,
{
    type Error = CsSpiError<SPI::Error, CS::Error>;
}

impl<SPI, CS> SpiDevice<u8> for CsSpi<SPI, CS>
where
    SPI: AsyncSpiBus<u8>,
    CS: OutputPin,
{
    async fn transaction(&mut self, operations: &mut [Operation<'_, u8>]) -> Result<(), Self::Error> {
        self.cs.set_low().map_err(CsSpiError::Cs)?;

        let mut result: Result<(), Self::Error> = Ok(());
        for operation in operations {
            let step = match operation {
                Operation::Read(buf) => self.spi.read(buf).await,
                Operation::Write(buf) => self.spi.write(buf).await,
                Operation::Transfer(read, write) => self.spi.transfer(read, write).await,
                Operation::TransferInPlace(buf) => self.spi.transfer_in_place(buf).await,
                Operation::DelayNs(ns) => {
                    embassy_time::Timer::after(embassy_time::Duration::from_nanos(*ns as u64)).await;
                    Ok(())
                }
            };
            if let Err(error) = step {
                result = Err(CsSpiError::Spi(error));
                break;
            }
        }

        if result.is_ok()
            && let Err(error) = self.spi.flush().await
        {
            result = Err(CsSpiError::Spi(error));
        }

        let released = self.cs.set_high().map_err(CsSpiError::Cs);
        result.and(released)
    }
}

fn set_pixel(buffer: &mut [u8], x: usize, y: usize, color: Weact154Color) {
    let index = y * STRIDE + x / 4;
    let shift = 6 - (x % 4) * 2;
    if let Some(byte) = buffer.get_mut(index) {
        *byte = (*byte & !(0b11 << shift)) | (color.code() << shift);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framebuffer_packs_two_bits_per_pixel_msb_first() {
        let mut buffer = [0xFFu8; FRAMEBUFFER_LEN];

        set_pixel(&mut buffer, 0, 0, Weact154Color::Black);
        set_pixel(&mut buffer, 1, 0, Weact154Color::White);
        set_pixel(&mut buffer, 2, 0, Weact154Color::Yellow);
        set_pixel(&mut buffer, 3, 0, Weact154Color::Red);
        assert_eq!(buffer[0], 0b00_01_10_11);

        set_pixel(&mut buffer, 199, 199, Weact154Color::Black);
        assert_eq!(buffer[FRAMEBUFFER_LEN - 1], 0b11_11_11_00);
    }

    #[test]
    fn colors_round_trip_through_raw_codes() {
        for color in [
            Weact154Color::Black,
            Weact154Color::White,
            Weact154Color::Yellow,
            Weact154Color::Red,
        ] {
            let raw: RawU2 = color.into();
            assert_eq!(Weact154Color::from(raw), color);
        }
    }
}
