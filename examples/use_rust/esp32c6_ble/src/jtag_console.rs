//! Opt-in USB Serial/JTAG console for the authenticated debug/update profile.

use embassy_executor::task;
use embedded_io_async::{Read, Write};
use esp_hal::Async;
use esp_hal::hmac::KeyId;
use esp_hal::peripherals::USB_DEVICE;
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;

const ROM_BLOCK_KEY0: u32 = 4;
const JTAG_KEY_BLOCK: u32 = ROM_BLOCK_KEY0 + KeyId::Key3 as u32;

// ESP32-C6 HMAC set-invalidate-JTAG register and eFuse block 0 word 1, which
// contains DIS_PAD_JTAG at bit 19.
const HMAC_SET_INVALIDATE_JTAG: *mut u32 = 0x6008_d060 as *mut u32;
const EFUSE_BLOCK0_WORD1: *const u32 = 0x600b_0830 as *const u32;
const DIS_PAD_JTAG_BIT: u32 = 19;
const MAX_LINE: usize = b"enable_jtag ".len() + 64;

// Provided by esp-rom-sys' ESP32-C6 linker script.
unsafe extern "C" {
    fn ets_jtag_enable_temporarily(token: *const u8, key_block: u32) -> i32;
    fn ets_hmac_enable();
    fn ets_hmac_disable();
}

#[task]
pub async fn run(usb: USB_DEVICE<'static>) -> ! {
    let mut usb = UsbSerialJtag::new(usb).into_async();
    let mut line = [0u8; MAX_LINE];
    let mut used = 0;
    let mut overflowed = false;

    usb.write_all(b"jtag: enable_jtag <64 hex chars> | disable_jtag\r\n")
        .await
        .unwrap();

    let mut chunk = [0u8; 64];
    loop {
        let read = usb.read(&mut chunk).await.unwrap();
        for byte in &chunk[..read] {
            if *byte == b'\r' || *byte == b'\n' {
                if !overflowed && used > 0 {
                    handle_line(&mut usb, &line[..used]).await;
                }
                used = 0;
                overflowed = false;
                continue;
            }

            if used < line.len() {
                line[used] = *byte;
                used += 1;
            } else {
                overflowed = true;
            }
        }
    }
}

async fn handle_line(usb: &mut UsbSerialJtag<'_, Async>, line: &[u8]) {
    if line == b"disable_jtag" {
        disable_jtag();
        usb.write_all(b"jtag: disable requested\r\n").await.unwrap();
        return;
    }

    // Keep the parsed token out of all replies and logs; possession is the gate.
    let Some(token) = rmk::fido2::parse_debug_token(line) else {
        usb.write_all(b"jtag: invalid command\r\n").await.unwrap();
        return;
    };

    if hard_disabled() {
        usb.write_all(b"jtag: hard-disabled\r\n").await.unwrap();
        return;
    }

    let status = unsafe { ets_jtag_enable_temporarily(token.as_ptr(), JTAG_KEY_BLOCK) };
    unsafe { ets_hmac_disable() };
    if status == 0 {
        // The ROM reports success even when the token does not match. Confirm
        // the result with a debugger, not with this response.
        usb.write_all(b"jtag: enable requested; check debugger\r\n")
            .await
            .unwrap();
    } else {
        usb.write_all(b"jtag: enable sequence failed\r\n").await.unwrap();
    }
}

fn hard_disabled() -> bool {
    unsafe { core::ptr::read_volatile(EFUSE_BLOCK0_WORD1) & (1 << DIS_PAD_JTAG_BIT) != 0 }
}

fn disable_jtag() {
    unsafe {
        ets_hmac_enable();
        core::ptr::write_volatile(HMAC_SET_INVALIDATE_JTAG, 1);
        ets_hmac_disable();
    }
}
