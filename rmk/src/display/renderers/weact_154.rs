use core::fmt::Write as _;

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::{FONT_5X8, FONT_6X12};
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Baseline, Text};
use rmk_types::battery::{BatteryStatus, ChargeState};
#[cfg(feature = "_ble")]
use rmk_types::ble::BleState;

use super::super::drivers::weact_154::Weact154Color;
use crate::display::{DisplayRenderer, RenderContext};
#[cfg(feature = "fido2")]
use crate::event::FidoStatus;

#[derive(Clone, Copy, Default)]
struct BatteryView {
    level: Option<u8>,
    charging: bool,
}

impl BatteryView {
    fn from_status(status: BatteryStatus) -> Self {
        match status {
            BatteryStatus::Available { charge_state, level } => Self {
                level,
                charging: charge_state == ChargeState::Charging,
            },
            BatteryStatus::Unavailable => Self::default(),
        }
    }

    fn color(self) -> Weact154Color {
        match self.level {
            Some(level) if level <= 20 => Weact154Color::Red,
            Some(level) if level <= 50 => Weact154Color::Yellow,
            _ => Weact154Color::Black,
        }
    }
}

/// Status renderer for the WeAct 1.54" quad-color e-paper panel.
///
/// Shows layer, WPM, FIDO2 status, held modifiers, BLE profile state, both
/// split-half battery levels, charge status, and lock indicators. Battery
/// levels are red at 20% or less, yellow from 21-50%, and black above 50%.
#[derive(Default)]
pub struct Weact154Renderer;

impl DisplayRenderer<Weact154Color> for Weact154Renderer {
    async fn render<D: DrawTarget<Color = Weact154Color>>(&mut self, ctx: &RenderContext, display: &mut D) {
        display.clear(Weact154Color::White).ok();
        separator(display, 30);

        if ctx.sleeping {
            large_text(display, "SLEEPING", 4, 44, Weact154Color::Black);
            return;
        }

        let mut header: heapless::String<24> = heapless::String::new();
        write!(header, "L{}  WPM {:03}", ctx.layer, ctx.wpm).ok();
        large_text(display, &header, 4, 8, Weact154Color::Black);

        #[cfg(feature = "_ble")]
        {
            bluetooth_icon(display, 164, 8, Weact154Color::Black);
            let mut profile: heapless::String<8> = heapless::String::new();
            write!(profile, "P{}", ctx.connection.selected.saturating_add(1)).ok();
            small_text(display, &profile, 177, 10, Weact154Color::Black);
        }
        #[cfg(not(feature = "_ble"))]
        small_text(display, "WIRED", 166, 10, Weact154Color::Black);

        #[cfg(feature = "fido2")]
        {
            let (state, color) = match ctx.fido_status {
                FidoStatus::Idle => ("IDLE", Weact154Color::Black),
                FidoStatus::WaitingForPresence => ("PRESENCE", Weact154Color::Yellow),
                FidoStatus::Working => ("WORKING", Weact154Color::Yellow),
                FidoStatus::Success => ("OK", Weact154Color::Black),
                FidoStatus::Failed => ("FAILED", Weact154Color::Red),
                FidoStatus::Timeout => ("TIMEOUT", Weact154Color::Red),
                FidoStatus::Cancelled => ("CANCELLED", Weact154Color::Red),
            };
            key_icon(display, 4, 44, color);
            large_text(display, state, 20, 44, color);
        }

        let mut detail: heapless::String<48> = heapless::String::new();
        #[cfg(feature = "_ble")]
        {
            write!(detail, "BT ").ok();
            write_ble_detail(&ctx.connection, &mut detail);
        }
        #[cfg(not(feature = "_ble"))]
        write!(detail, "LINK WIRED").ok();
        small_text(display, &detail, 4, 68, Weact154Color::Black);

        let mods = [
            ctx.modifiers.left_shift() || ctx.modifiers.right_shift(),
            ctx.modifiers.left_ctrl() || ctx.modifiers.right_ctrl(),
            ctx.modifiers.left_alt() || ctx.modifiers.right_alt(),
            ctx.modifiers.left_gui() || ctx.modifiers.right_gui(),
        ];
        modifier_pill(display, 4, 92, "SH", mods[0]);
        modifier_pill(display, 32, 92, "CT", mods[1]);
        modifier_pill(display, 60, 92, "AL", mods[2]);
        modifier_pill(display, 88, 92, "GU", mods[3]);
        if ctx.caps_lock {
            lock_icon(display, 122, 92, Weact154Color::Black);
            small_text(display, "C", 133, 95, Weact154Color::Black);
        }
        if ctx.num_lock {
            lock_icon(display, 146, 92, Weact154Color::Black);
            small_text(display, "N", 157, 95, Weact154Color::Black);
        }

        let central = BatteryView::from_status(*ctx.battery);
        #[cfg(feature = "split")]
        {
            let peripheral = if ctx.peripherals_connected.first().copied().unwrap_or(false) {
                ctx.peripheral_batteries
                    .first()
                    .copied()
                    .map(|event| BatteryView::from_status(*event))
                    .unwrap_or_default()
            } else {
                BatteryView::default()
            };
            draw_battery_column(display, 4, 70, "L", central);
            draw_battery_column(display, 104, 70, "R", peripheral);
        }
        #[cfg(not(feature = "split"))]
        draw_battery_column(display, 4, 180, "BAT", central);

        separator(display, 160);
        let mut layer: heapless::String<16> = heapless::String::new();
        write!(layer, "LAYER {}", ctx.layer).ok();
        small_text(display, &layer, 4, 172, Weact154Color::Black);
        layers_icon(display, 154, 170, Weact154Color::Black);
    }
}

#[cfg(feature = "_ble")]
fn write_ble_detail(connection: &rmk_types::connection::ConnectionStatus, out: &mut heapless::String<48>) {
    let selected = connection.selected as usize;
    let mut any = false;

    for (index, profile) in connection.ble.iter().enumerate() {
        if index != selected && profile.state == BleState::Inactive && !profile.bonded {
            continue;
        }

        let state = match profile.state {
            BleState::Advertising => "ADV",
            BleState::Connected => "CONN",
            BleState::Inactive => "IDLE",
        };
        let mut entry: heapless::String<16> = heapless::String::new();
        write!(entry, "P{} {}", index.saturating_add(1), state).ok();
        if profile.bonded {
            entry.push_str(" B").ok();
        }

        let extra = entry.len() + usize::from(any);
        if out.len() + extra > 34 {
            break;
        }
        if any {
            out.push(' ').ok();
        }
        out.push_str(&entry).ok();
        any = true;
    }

    if !any {
        write!(out, "P{} IDLE", connection.selected.saturating_add(1)).ok();
    }
}

fn draw_battery_column<D>(display: &mut D, x: i32, width: i32, label: &str, battery: BatteryView)
where
    D: DrawTarget<Color = Weact154Color>,
{
    let color = battery.color();
    let mut text: heapless::String<16> = heapless::String::new();
    match battery.level {
        Some(level) => write!(text, "{label} {level}%").ok(),
        None if battery.charging => write!(text, "{label} CHG").ok(),
        None => write!(text, "{label} N/A").ok(),
    };
    small_text(display, &text, x, 120, color);
    battery_icon(
        display,
        x,
        132,
        width,
        battery.level.unwrap_or(0),
        color,
        battery.charging,
    );
}

fn small_text<D>(display: &mut D, value: &str, x: i32, y: i32, color: Weact154Color)
where
    D: DrawTarget<Color = Weact154Color>,
{
    Text::with_baseline(
        value,
        Point::new(x, y),
        MonoTextStyle::new(&FONT_5X8, color),
        Baseline::Top,
    )
    .draw(display)
    .ok();
}

fn large_text<D>(display: &mut D, value: &str, x: i32, y: i32, color: Weact154Color)
where
    D: DrawTarget<Color = Weact154Color>,
{
    Text::with_baseline(
        value,
        Point::new(x, y),
        MonoTextStyle::new(&FONT_6X12, color),
        Baseline::Top,
    )
    .draw(display)
    .ok();
}

fn line<D>(display: &mut D, x0: i32, y0: i32, x1: i32, y1: i32, color: Weact154Color)
where
    D: DrawTarget<Color = Weact154Color>,
{
    Line::new(Point::new(x0, y0), Point::new(x1, y1))
        .into_styled(PrimitiveStyle::with_stroke(color, 1))
        .draw(display)
        .ok();
}

fn separator<D>(display: &mut D, y: i32)
where
    D: DrawTarget<Color = Weact154Color>,
{
    line(display, 4, y, 195, y, Weact154Color::Black);
}

fn battery_icon<D>(display: &mut D, x: i32, y: i32, width: i32, level: u8, color: Weact154Color, charging: bool)
where
    D: DrawTarget<Color = Weact154Color>,
{
    Rectangle::new(Point::new(x, y), Size::new(width as u32, 18))
        .into_styled(PrimitiveStyle::with_stroke(Weact154Color::Black, 1))
        .draw(display)
        .ok();
    Rectangle::new(Point::new(x + width + 1, y + 6), Size::new(2, 6))
        .into_styled(PrimitiveStyle::with_fill(Weact154Color::Black))
        .draw(display)
        .ok();
    let filled = ((level as i32 * (width - 4)) + 99) / 100;
    if filled > 0 {
        Rectangle::new(Point::new(x + 2, y + 3), Size::new(filled as u32, 12))
            .into_styled(PrimitiveStyle::with_fill(color))
            .draw(display)
            .ok();
    }
    if charging {
        bolt_icon(display, x + width + 7, y + 2, Weact154Color::Yellow);
    }
}

fn bolt_icon<D>(display: &mut D, x: i32, y: i32, color: Weact154Color)
where
    D: DrawTarget<Color = Weact154Color>,
{
    line(display, x + 4, y, x + 1, y + 6, color);
    line(display, x + 1, y + 6, x + 4, y + 6, color);
    line(display, x + 4, y + 6, x + 2, y + 11, color);
    line(display, x + 2, y + 11, x + 7, y + 4, color);
    line(display, x + 7, y + 4, x + 4, y + 4, color);
    line(display, x + 4, y + 4, x + 6, y, color);
}

#[cfg(feature = "_ble")]
fn bluetooth_icon<D>(display: &mut D, x: i32, y: i32, color: Weact154Color)
where
    D: DrawTarget<Color = Weact154Color>,
{
    line(display, x + 4, y + 1, x + 4, y + 11, color);
    line(display, x + 4, y + 1, x, y + 5, color);
    line(display, x, y + 5, x + 4, y + 6, color);
    line(display, x + 4, y + 6, x, y + 7, color);
    line(display, x, y + 7, x + 4, y + 11, color);
    line(display, x + 4, y + 6, x + 8, y + 3, color);
    line(display, x + 4, y + 6, x + 8, y + 9, color);
}

fn key_icon<D>(display: &mut D, x: i32, y: i32, color: Weact154Color)
where
    D: DrawTarget<Color = Weact154Color>,
{
    Circle::new(Point::new(x + 3, y + 3), 3)
        .into_styled(PrimitiveStyle::with_stroke(color, 1))
        .draw(display)
        .ok();
    line(display, x + 6, y + 6, x + 11, y + 11, color);
    line(display, x + 9, y + 9, x + 12, y + 8, color);
    line(display, x + 10, y + 10, x + 11, y + 13, color);
}

fn lock_icon<D>(display: &mut D, x: i32, y: i32, color: Weact154Color)
where
    D: DrawTarget<Color = Weact154Color>,
{
    line(display, x + 2, y + 6, x + 2, y + 3, color);
    line(display, x + 2, y + 3, x + 6, y + 3, color);
    line(display, x + 6, y + 3, x + 6, y + 6, color);
    Rectangle::new(Point::new(x, y + 6), Size::new(8, 6))
        .into_styled(PrimitiveStyle::with_stroke(color, 1))
        .draw(display)
        .ok();
}

fn modifier_pill<D>(display: &mut D, x: i32, y: i32, label: &str, active: bool)
where
    D: DrawTarget<Color = Weact154Color>,
{
    let color = if active {
        Weact154Color::Yellow
    } else {
        Weact154Color::Black
    };
    let style = if active {
        PrimitiveStyle::with_fill(color)
    } else {
        PrimitiveStyle::with_stroke(color, 1)
    };
    Rectangle::new(Point::new(x, y), Size::new(24, 12))
        .into_styled(style)
        .draw(display)
        .ok();
    small_text(
        display,
        label,
        x + 3,
        y + 2,
        if active { Weact154Color::Black } else { color },
    );
}

fn layers_icon<D>(display: &mut D, x: i32, y: i32, color: Weact154Color)
where
    D: DrawTarget<Color = Weact154Color>,
{
    for offset in 0..3 {
        Rectangle::new(Point::new(x + offset * 2, y + offset * 4), Size::new(24, 4))
            .into_styled(PrimitiveStyle::with_stroke(color, 1))
            .draw(display)
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::BatteryStatusEvent;
    use embassy_futures::block_on;
    use embedded_graphics::geometry::OriginDimensions;
    use embedded_graphics::mono_font::MonoFont;
    use std::vec::Vec;

    use crate::display::drivers::weact_154::{HEIGHT, WIDTH};

    /// A 200x200 draw target. This exercises the renderer without an SPI bus or
    /// any of the panel driver's command sequence.
    struct TestDisplay {
        pixels: [Weact154Color; WIDTH * HEIGHT],
        clears: usize,
    }

    impl Default for TestDisplay {
        fn default() -> Self {
            Self {
                pixels: [Weact154Color::White; WIDTH * HEIGHT],
                clears: 0,
            }
        }
    }

    impl TestDisplay {
        fn region(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<Weact154Color> {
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
                .any(|color| *color != Weact154Color::White)
        }

        fn any_color(&self, color: Weact154Color, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
            self.region(x0, y0, x1, y1).contains(&color)
        }
    }

    impl DrawTarget for TestDisplay {
        type Color = Weact154Color;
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

    fn assert_text(actual: &TestDisplay, text: &str, point: Point, font: &MonoFont<'_>, color: Weact154Color) {
        let mut expected = TestDisplay::default();
        Text::with_baseline(text, point, MonoTextStyle::new(font, color), Baseline::Top)
            .draw(&mut expected)
            .unwrap();

        let width = text.len() as i32 * font.character_size.width as i32;
        let height = font.character_size.height as i32;
        assert_eq!(
            actual.region(point.x, point.y, point.x + width, point.y + height),
            expected.region(point.x, point.y, point.x + width, point.y + height),
            "text {text:?} at {point:?}"
        );
    }

    fn assert_small_text(actual: &TestDisplay, text: &str, point: Point, color: Weact154Color) {
        assert_text(actual, text, point, &FONT_5X8, color);
    }

    fn assert_large_text(actual: &TestDisplay, text: &str, point: Point, color: Weact154Color) {
        assert_text(actual, text, point, &FONT_6X12, color);
    }

    fn available(level: u8, charging: bool) -> BatteryStatusEvent {
        BatteryStatusEvent(BatteryStatus::Available {
            charge_state: if charging {
                ChargeState::Charging
            } else {
                ChargeState::Discharging
            },
            level: Some(level),
        })
    }

    #[test]
    fn sleeping_render_shows_only_sleeping_status() {
        let mut renderer = Weact154Renderer;
        let mut display = TestDisplay::default();
        let ctx = RenderContext {
            sleeping: true,
            ..Default::default()
        };

        block_on(renderer.render(&ctx, &mut display));

        assert_eq!(display.clears, 1);
        assert_large_text(&display, "SLEEPING", Point::new(4, 44), Weact154Color::Black);
        assert!(!display.any_ink(4, 8, 100, 20));
        assert!(!display.any_ink(4, 120, 100, 150));
        assert!(display.any_ink(4, 30, 196, 31));
    }

    #[test]
    fn status_render_draws_header_modifiers_and_battery() {
        let mut renderer = Weact154Renderer;
        let mut display = TestDisplay::default();
        let ctx = RenderContext {
            layer: 2,
            wpm: 7,
            battery: available(42, false),
            caps_lock: true,
            modifiers: rmk_types::modifier::ModifierCombination::new().with_left_shift(true),
            ..Default::default()
        };

        block_on(renderer.render(&ctx, &mut display));

        assert_large_text(&display, "L2  WPM 007", Point::new(4, 8), Weact154Color::Black);
        assert_small_text(&display, "LAYER 2", Point::new(4, 172), Weact154Color::Black);
        assert!(display.any_color(Weact154Color::Yellow, 4, 92, 28, 104));
        assert!(display.any_color(Weact154Color::Black, 5, 93, 28, 104));
        assert!(display.any_color(Weact154Color::Black, 32, 92, 56, 104));
        assert_small_text(&display, "C", Point::new(133, 95), Weact154Color::Black);

        #[cfg(not(feature = "split"))]
        {
            assert_small_text(&display, "BAT 42%", Point::new(4, 120), Weact154Color::Yellow);
            assert!(display.any_color(Weact154Color::Yellow, 6, 135, 80, 147));
        }
        #[cfg(feature = "split")]
        assert_small_text(&display, "L 42%", Point::new(4, 120), Weact154Color::Yellow);

        #[cfg(feature = "_ble")]
        {
            assert_small_text(&display, "P1", Point::new(177, 10), Weact154Color::Black);
            assert_small_text(&display, "BT P1 IDLE", Point::new(4, 68), Weact154Color::Black);
        }
        #[cfg(not(feature = "_ble"))]
        assert_small_text(&display, "LINK WIRED", Point::new(4, 68), Weact154Color::Black);
    }

    #[cfg(not(feature = "split"))]
    #[test]
    fn battery_color_follows_level_thresholds_and_charges() {
        let mut renderer = Weact154Renderer;
        let mut display = TestDisplay::default();
        let mut ctx = RenderContext::default();

        ctx.battery = available(50, false);
        block_on(renderer.render(&ctx, &mut display));
        assert_small_text(&display, "BAT 50%", Point::new(4, 120), Weact154Color::Yellow);

        ctx.battery = available(20, false);
        block_on(renderer.render(&ctx, &mut display));
        assert_small_text(&display, "BAT 20%", Point::new(4, 120), Weact154Color::Red);

        ctx.battery = available(51, false);
        block_on(renderer.render(&ctx, &mut display));
        assert_small_text(&display, "BAT 51%", Point::new(4, 120), Weact154Color::Black);

        ctx.battery = available(20, true);
        block_on(renderer.render(&ctx, &mut display));
        assert_small_text(&display, "BAT 20%", Point::new(4, 120), Weact154Color::Red);
        assert!(display.any_color(Weact154Color::Yellow, 191, 132, 200, 150));
    }

    #[cfg(feature = "split")]
    #[test]
    fn split_batteries_show_both_halves() {
        let mut renderer = Weact154Renderer;
        let mut display = TestDisplay::default();
        let mut ctx = RenderContext {
            battery: available(80, false),
            ..Default::default()
        };
        ctx.peripherals_connected[0] = true;
        ctx.peripheral_batteries[0] = available(15, true);

        block_on(renderer.render(&ctx, &mut display));

        assert_small_text(&display, "L 80%", Point::new(4, 120), Weact154Color::Black);
        assert_small_text(&display, "R 15%", Point::new(104, 120), Weact154Color::Red);
        assert!(display.any_color(Weact154Color::Yellow, 181, 132, 190, 150));
    }

    #[cfg(feature = "_ble")]
    #[test]
    fn ble_detail_shows_profile_state_and_bond() {
        let mut renderer = Weact154Renderer;
        let mut display = TestDisplay::default();
        let mut ctx = RenderContext::default();
        ctx.connection.selected = 0;
        ctx.connection.ble[0].state = BleState::Connected;
        ctx.connection.ble[0].bonded = true;
        let has_second = ctx.connection.ble.len() > 1;
        if has_second {
            ctx.connection.ble[1].state = BleState::Advertising;
        }

        block_on(renderer.render(&ctx, &mut display));

        assert_small_text(&display, "P1", Point::new(177, 10), Weact154Color::Black);
        if has_second {
            assert_small_text(&display, "BT P1 CONN B P2 ADV", Point::new(4, 68), Weact154Color::Black);
        } else {
            assert_small_text(&display, "BT P1 CONN B", Point::new(4, 68), Weact154Color::Black);
        }
    }

    #[cfg(feature = "fido2")]
    #[test]
    fn fido_status_colors_key_and_text() {
        let mut renderer = Weact154Renderer;
        let mut display = TestDisplay::default();
        let mut ctx = RenderContext::default();

        block_on(renderer.render(&ctx, &mut display));
        assert_large_text(&display, "IDLE", Point::new(20, 44), Weact154Color::Black);

        ctx.fido_status = FidoStatus::WaitingForPresence;
        block_on(renderer.render(&ctx, &mut display));
        assert_large_text(&display, "PRESENCE", Point::new(20, 44), Weact154Color::Yellow);
        assert!(display.any_color(Weact154Color::Yellow, 4, 44, 16, 58));

        ctx.fido_status = FidoStatus::Failed;
        block_on(renderer.render(&ctx, &mut display));
        assert_large_text(&display, "FAILED", Point::new(20, 44), Weact154Color::Red);
        assert!(display.any_color(Weact154Color::Red, 4, 44, 16, 58));
    }
}
