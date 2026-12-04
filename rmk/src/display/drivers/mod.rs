//! Built-in [`DisplayDriver`](super::DisplayDriver) implementations.

#[cfg(feature = "lcd_async")]
pub mod lcd_async;
#[cfg(feature = "oled_async")]
mod oled_async;
#[cfg(feature = "ssd1306")]
mod ssd1306;
#[cfg(feature = "eink_weact_154")]
pub mod weact_154;
