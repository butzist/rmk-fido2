use core::fmt::Write as _;

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::FONT_6X9;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::Text;
use rmk_types::battery::{BatteryStatus, ChargeState};

use super::super::drivers::weact_29::Weact29Color;
#[cfg(feature = "_ble")]
use super::super::drivers::weact_29::request_full_refresh;
use crate::display::{DisplayRenderer, RenderContext};
#[cfg(feature = "fido2")]
use crate::event::FidoStatus;
#[cfg(feature = "_ble")]
use crate::types::ble::BleState;
#[cfg(feature = "_ble")]
use crate::types::connection::ConnectionType;

const TEXT_STYLE: MonoTextStyle<'_, Weact29Color> = MonoTextStyle::new(&FONT_6X9, Weact29Color::Black);
#[cfg(feature = "fido2")]
const ALERT_TEXT_STYLE: MonoTextStyle<'_, Weact29Color> = MonoTextStyle::new(&FONT_6X9, Weact29Color::Red);
const STROKE: PrimitiveStyle<Weact29Color> = PrimitiveStyle::with_stroke(Weact29Color::Black, 1);
const FILL: PrimitiveStyle<Weact29Color> = PrimitiveStyle::with_fill(Weact29Color::Black);

/// Status renderer for the WeAct 2.9" e-paper panel.
///
/// Shows layer, WPM, battery level/charging state, the active host link, and
/// the last FIDO2 status when enabled. A connection change requests a full
/// refresh so e-paper ghosting is bounded.
#[derive(Default)]
pub struct Weact29Renderer {
    #[cfg(feature = "_ble")]
    last_connection: Option<u8>,
}

impl DisplayRenderer<Weact29Color> for Weact29Renderer {
    async fn render<D: DrawTarget<Color = Weact29Color>>(&mut self, ctx: &RenderContext, display: &mut D) {
        #[cfg(feature = "_ble")]
        {
            let connection = connection_signature(ctx);
            if self.last_connection.is_some_and(|last| last != connection) {
                request_full_refresh();
            }
            self.last_connection = Some(connection);
        }

        display.clear(Weact29Color::White).ok();
        Line::new(Point::new(4, 26), Point::new(123, 26))
            .into_styled(STROKE)
            .draw(display)
            .ok();

        if ctx.sleeping {
            Text::new("SLEEPING", Point::new(4, 44), TEXT_STYLE).draw(display).ok();
            return;
        }

        let mut label: heapless::String<32> = heapless::String::new();
        write!(label, "Layer {}  WPM {:03}", ctx.layer, ctx.wpm).ok();
        Text::new(&label, Point::new(4, 12), TEXT_STYLE).draw(display).ok();

        #[cfg(feature = "fido2")]
        {
            let state = match ctx.fido_status {
                FidoStatus::Idle => "IDLE",
                FidoStatus::WaitingForPresence => "PRESENCE",
                FidoStatus::Working => "WORKING",
                FidoStatus::Success => "OK",
                FidoStatus::Failed => "FAILED",
                FidoStatus::Timeout => "TIMEOUT",
                FidoStatus::Cancelled => "CANCELLED",
            };
            let alert = matches!(
                ctx.fido_status,
                FidoStatus::Failed | FidoStatus::Timeout | FidoStatus::Cancelled
            );
            let style = if alert { ALERT_TEXT_STYLE } else { TEXT_STYLE };
            let mut fido_text: heapless::String<16> = heapless::String::new();
            write!(fido_text, "FIDO {state}").ok();
            Text::new(&fido_text, Point::new(4, 44), style).draw(display).ok();
        }

        let mut battery_text: heapless::String<32> = heapless::String::new();
        let level = match *ctx.battery {
            BatteryStatus::Available {
                charge_state,
                level: Some(percent),
            } => {
                write!(
                    battery_text,
                    "BAT {}%{}",
                    percent,
                    if charge_state == ChargeState::Charging { "+" } else { "" }
                )
                .ok();
                percent
            }
            BatteryStatus::Available {
                charge_state,
                level: None,
            } => {
                write!(
                    battery_text,
                    "BAT {}",
                    if charge_state == ChargeState::Charging {
                        "CHG"
                    } else {
                        "UNK"
                    }
                )
                .ok();
                0
            }
            BatteryStatus::Unavailable => {
                write!(battery_text, "BAT N/A").ok();
                0
            }
        };
        Text::new(&battery_text, Point::new(4, 218), TEXT_STYLE)
            .draw(display)
            .ok();

        const BAR_X: i32 = 4;
        const BAR_Y: i32 = 232;
        const BAR_W: i32 = 120;
        const BAR_H: i32 = 12;
        Rectangle::new(Point::new(BAR_X, BAR_Y), Size::new(BAR_W as u32, BAR_H as u32))
            .into_styled(STROKE)
            .draw(display)
            .ok();
        let filled = ((level as i32 * (BAR_W - 4)) + 99) / 100;
        if filled > 0 {
            Rectangle::new(
                Point::new(BAR_X + 2, BAR_Y + 2),
                Size::new(filled as u32, (BAR_H - 4) as u32),
            )
            .into_styled(FILL)
            .draw(display)
            .ok();
        }

        let mut connection_text: heapless::String<16> = heapless::String::new();
        #[cfg(feature = "_ble")]
        match ctx.connection.decide_active() {
            Some(ConnectionType::Usb) => write!(connection_text, "LINK USB").ok(),
            Some(ConnectionType::Ble) => write!(connection_text, "LINK BLE").ok(),
            None => write!(connection_text, "LINK NONE").ok(),
        };
        #[cfg(not(feature = "_ble"))]
        write!(connection_text, "LINK WIRED").ok();
        Text::new(&connection_text, Point::new(4, 260), TEXT_STYLE)
            .draw(display)
            .ok();

        let mut status: heapless::String<32> = heapless::String::new();
        write!(
            status,
            "{} Caps {} Num {}",
            if ctx.key_press_latch || ctx.key_pressed {
                "KEY"
            } else {
                "IDLE"
            },
            ctx.caps_lock as u8,
            ctx.num_lock as u8
        )
        .ok();
        Text::new(&status, Point::new(4, 278), TEXT_STYLE).draw(display).ok();
    }
}

#[cfg(feature = "_ble")]
fn connection_signature(ctx: &RenderContext) -> u8 {
    let usb = match ctx.connection.usb {
        crate::types::connection::UsbState::Disabled => 0,
        crate::types::connection::UsbState::Enabled => 1,
        crate::types::connection::UsbState::Configured => 2,
        crate::types::connection::UsbState::Suspended => 3,
    };
    let ble = if ctx.connection.selected_profile().state == BleState::Connected {
        0x04
    } else {
        0
    };
    usb | ble | (ctx.connection.selected << 4)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::BatteryStatusEvent;
    use embassy_futures::block_on;
    use embedded_graphics::geometry::OriginDimensions;
    use std::vec::Vec;

    #[cfg(feature = "_ble")]
    use crate::display::drivers::weact_29::take_full_refresh_requested;
    use crate::display::drivers::weact_29::{HEIGHT, WIDTH};

    /// A 128x296 draw target. This exercises the renderer without an SPI bus or
    /// any of the panel driver's command sequence.
    struct TestDisplay {
        pixels: [Weact29Color; WIDTH * HEIGHT],
        clears: usize,
    }

    impl Default for TestDisplay {
        fn default() -> Self {
            Self {
                pixels: [Weact29Color::White; WIDTH * HEIGHT],
                clears: 0,
            }
        }
    }

    impl TestDisplay {
        fn region(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<Weact29Color> {
            let mut region = Vec::new();
            for y in y0..y1 {
                for x in x0..x1 {
                    region.push(self.pixels[y as usize * WIDTH + x as usize]);
                }
            }
            region
        }

        fn any_ink(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
            self.region(x0, y0, x1, y1)
                .iter()
                .any(|color| *color != Weact29Color::White)
        }

        fn count_black(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> usize {
            self.region(x0, y0, x1, y1)
                .iter()
                .filter(|color| **color == Weact29Color::Black)
                .count()
        }

        fn any_red(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
            self.region(x0, y0, x1, y1)
                .iter()
                .any(|color| *color == Weact29Color::Red)
        }
    }

    impl DrawTarget for TestDisplay {
        type Color = Weact29Color;
        type Error = core::convert::Infallible;

        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Pixel<Self::Color>>,
        {
            for Pixel(point, color) in pixels {
                if point.x >= 0 && point.x < WIDTH as i32 && point.y >= 0 && point.y < HEIGHT as i32 {
                    self.pixels[point.y as usize * WIDTH + point.x as usize] = color;
                }
            }
            Ok(())
        }

        fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
            self.clears += 1;
            self.pixels.fill(color);
            Ok(())
        }
    }

    impl OriginDimensions for TestDisplay {
        fn size(&self) -> Size {
            Size::new(WIDTH as u32, HEIGHT as u32)
        }
    }

    fn assert_text(actual: &TestDisplay, text: &str, point: Point) {
        let mut expected = TestDisplay::default();
        Text::new(text, point, TEXT_STYLE).draw(&mut expected).unwrap();
        let width = text.len() as i32 * 6;
        assert_eq!(
            actual.region(point.x, point.y, point.x + width, point.y + 9),
            expected.region(point.x, point.y, point.x + width, point.y + 9),
            "text {text:?} at {point:?}"
        );
    }

    #[test]
    fn sleeping_render_shows_only_sleeping_status() {
        let mut renderer = Weact29Renderer::default();
        let mut display = TestDisplay::default();
        let mut ctx = RenderContext::default();
        ctx.sleeping = true;

        block_on(renderer.render(&ctx, &mut display));

        assert_eq!(display.clears, 1);
        assert_text(&display, "SLEEPING", Point::new(4, 44));
        assert!(!display.any_ink(4, 12, 100, 21));
        assert!(!display.any_ink(4, 218, 100, 227));
        assert!(display.any_ink(4, 26, 124, 27));
    }

    #[test]
    fn status_render_draws_expected_fields_and_battery_bar() {
        let mut renderer = Weact29Renderer::default();
        let mut display = TestDisplay::default();
        let mut ctx = RenderContext::default();
        ctx.layer = 2;
        ctx.wpm = 7;
        ctx.battery = BatteryStatusEvent(BatteryStatus::Available {
            charge_state: ChargeState::Charging,
            level: Some(42),
        });
        ctx.key_press_latch = true;
        ctx.caps_lock = true;

        block_on(renderer.render(&ctx, &mut display));

        assert_text(&display, "Layer 2  WPM 007", Point::new(4, 12));
        assert_text(&display, "BAT 42%+", Point::new(4, 218));
        #[cfg(feature = "_ble")]
        assert_text(&display, "LINK NONE", Point::new(4, 260));
        #[cfg(not(feature = "_ble"))]
        assert_text(&display, "LINK WIRED", Point::new(4, 260));
        assert_text(&display, "KEY Caps 1 Num 0", Point::new(4, 278));
        // 42% of the usable bar width, 8 pixels tall.
        assert_eq!(display.count_black(6, 234, 55, 242), 49 * 8);
    }

    #[cfg(feature = "fido2")]
    #[test]
    fn status_render_draws_latest_fido_status() {
        let mut renderer = Weact29Renderer::default();
        let mut display = TestDisplay::default();
        let mut ctx = RenderContext::default();

        block_on(renderer.render(&ctx, &mut display));
        assert_text(&display, "FIDO IDLE", Point::new(4, 44));

        ctx.fido_status = FidoStatus::WaitingForPresence;
        block_on(renderer.render(&ctx, &mut display));
        assert_text(&display, "FIDO PRESENCE", Point::new(4, 44));

        ctx.fido_status = FidoStatus::Success;
        block_on(renderer.render(&ctx, &mut display));
        assert_text(&display, "FIDO OK", Point::new(4, 44));

        ctx.fido_status = FidoStatus::Failed;
        block_on(renderer.render(&ctx, &mut display));
        assert!(display.any_red(4, 44, 100, 54));
    }

    #[cfg(feature = "_ble")]
    #[test]
    fn connection_change_requests_full_refresh() {
        let mut renderer = Weact29Renderer::default();
        let mut display = TestDisplay::default();
        let mut ctx = RenderContext::default();

        let _ = take_full_refresh_requested();
        block_on(renderer.render(&ctx, &mut display));
        assert!(!take_full_refresh_requested());

        ctx.connection.selected = 1;
        block_on(renderer.render(&ctx, &mut display));
        assert!(take_full_refresh_requested());

        ctx.wpm = 12;
        block_on(renderer.render(&ctx, &mut display));
        assert!(!take_full_refresh_requested());
    }
}
