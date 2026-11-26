use core::fmt::Write as _;

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::FONT_6X9;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::Text;
use rmk_types::battery::{BatteryStatus, ChargeState};

#[cfg(feature = "_ble")]
use super::super::drivers::weact_29::request_full_refresh;
use crate::display::{DisplayRenderer, RenderContext};
#[cfg(feature = "_ble")]
use crate::types::ble::BleState;
#[cfg(feature = "_ble")]
use crate::types::connection::ConnectionType;

const TEXT_STYLE: MonoTextStyle<'_, BinaryColor> = MonoTextStyle::new(&FONT_6X9, BinaryColor::On);
const STROKE: PrimitiveStyle<BinaryColor> = PrimitiveStyle::with_stroke(BinaryColor::On, 1);
const FILL: PrimitiveStyle<BinaryColor> = PrimitiveStyle::with_fill(BinaryColor::On);

/// Status renderer for the WeAct 2.9" e-paper panel.
///
/// Shows layer, WPM, battery level/charging state, and the active host link.
/// A connection change requests a full refresh so e-paper ghosting is bounded.
#[derive(Default)]
pub struct Weact29Renderer {
    #[cfg(feature = "_ble")]
    last_connection: Option<u8>,
}

impl DisplayRenderer<BinaryColor> for Weact29Renderer {
    async fn render<D: DrawTarget<Color = BinaryColor>>(&mut self, ctx: &RenderContext, display: &mut D) {
        #[cfg(feature = "_ble")]
        {
            let connection = connection_signature(ctx);
            if self.last_connection.is_some_and(|last| last != connection) {
                request_full_refresh();
            }
            self.last_connection = Some(connection);
        }

        display.clear(BinaryColor::Off).ok();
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
