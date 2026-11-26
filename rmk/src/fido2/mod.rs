//! FIDO2/WebAuthn authenticator for ESP32-C6 BLE master firmware.
//!
//! The CTAP2 core comes from `se-fido-ctap2`. This module supplies the C6
//! eFuse-HMAC key backend, a flash-backed credential store, user presence from
//! a dedicated two-key combo, and the BLE GATT transport glue.

mod backend;
pub(crate) mod presence;
mod store;

use alloc::vec::Vec;
use core::ops::Range;

use ctap2::{
    Authenticator, AuthenticatorConfig, Bytes, Presence, PresenceError, PresenceRequest, Status, UvPolicy,
    UserPresence,
};
use embassy_futures::select::{Either, select};
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer};
use embedded_storage::nor_flash::MultiwriteNorFlash;
use esp_hal::hmac::{Hmac, KeyId};

pub use presence::FIDO2_PRESENCE_USER_ID;
pub use store::{FidoStore, MAX_CREDENTIALS};

use self::backend::C6Backend;
use self::presence::PRESENCE_EVENTS;
use crate::RawMutex;
use crate::core_traits::Runnable;
use crate::storage::{FlashMutex, SharedFlash};

/// CTAPHID packets from GATT writes: `(BLE profile id, 64-byte packet)`.
pub(crate) static FIDO_REQUEST: Channel<RawMutex, (u8, [u8; 64]), 8> = Channel::new();
/// CTAPHID packets to send as GATT notifications: `(BLE profile id, 64-byte packet)`.
pub(crate) static FIDO_RESPONSE: Channel<RawMutex, (u8, [u8; 64]), 16> = Channel::new();

const PRESENCE_TIMEOUT: Duration = Duration::from_secs(30);
const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(1000);

fn now_ms() -> u64 {
    Instant::now().duration_since(Instant::MIN).as_millis()
}

/// Presence has already been collected asynchronously before CTAP processing.
struct ReadyPresence;

impl UserPresence for ReadyPresence {
    fn request(&mut self, _req: &PresenceRequest) -> Result<Presence, PresenceError> {
        Ok(Presence { user_verified: false })
    }
}

fn needs_presence(request: &Bytes) -> bool {
    let Some(&command) = request.first() else {
        return false;
    };
    matches!(
        command,
        ctap2::command::MAKE_CREDENTIAL
            | ctap2::command::GET_ASSERTION
            | ctap2::command::RESET
            | ctap2::command::SELECTION
    )
}

fn authenticator_config() -> AuthenticatorConfig {
    AuthenticatorConfig {
        // No PIN or built-in UV is implemented, so do not advertise `uv`.
        default_uv_policy: UvPolicy::None,
        ..Default::default()
    }
}

async fn send_packets(profile_id: u8, packets: Vec<[u8; 64]>) {
    for packet in packets {
        FIDO_RESPONSE.send((profile_id, packet)).await;
    }
}

/// FIDO2 background service.
///
/// Add this to `run_all!` on the ESP32-C6 master. The flash partition must be
/// dedicated to FIDO2 and must not overlap RMK's own storage partition.
pub struct FidoService<'flash, 'hw, F>
where
    F: MultiwriteNorFlash,
{
    flash: &'flash FlashMutex<F>,
    flash_range: Range<u32>,
    hmac: Hmac<'hw>,
    key_id: KeyId,
}

impl<'flash, 'hw, F> FidoService<'flash, 'hw, F>
where
    F: MultiwriteNorFlash,
{
    pub fn new(flash: &'flash FlashMutex<F>, flash_range: Range<u32>, hmac: Hmac<'hw>, key_id: KeyId) -> Self {
        Self {
            flash,
            flash_range,
            hmac,
            key_id,
        }
    }
}

impl<F> Runnable for FidoService<'_, '_, F>
where
    F: MultiwriteNorFlash,
{
    async fn run(&mut self) -> ! {
        let mut ctaphid = ctaphid::Server::new(ctaphid::Config::default());

        loop {
            let (profile_id, packet) = FIDO_REQUEST.receive().await;
            let packet_now_ms = now_ms();
            let action = ctaphid.handle_report(&packet, packet_now_ms);
            match action {
                ctaphid::Action::None => {}
                ctaphid::Action::Send(packets) | ctaphid::Action::Wink(packets) => {
                    send_packets(profile_id, packets).await;
                }
                ctaphid::Action::Cancel { cid } => {
                    // CANCEL arrives while the authenticator is busy; the
                    // current implementation finishes the pending request first.
                    ctaphid.abort(cid);
                }
                ctaphid::Action::Process { cid, cmd, payload } => {
                    let request = Bytes::copy_from_slice(&payload);
                    if needs_presence(&request) {
                        presence::clear_pending();
                        let deadline = Instant::now() + PRESENCE_TIMEOUT;
                        let mut keepalive_at = Instant::now() + KEEPALIVE_INTERVAL;
                        let mut accepted = false;
                        loop {
                            let now = Instant::now();
                            if now >= deadline {
                                break;
                            }
                            if now >= keepalive_at {
                                keepalive_at = now + KEEPALIVE_INTERVAL;
                                if let Ok(packets) = ctaphid::fragment(
                                    cid,
                                    ctaphid::Command::Keepalive,
                                    &[ctaphid::KeepaliveStatus::UpNeeded as u8],
                                ) {
                                    send_packets(profile_id, packets).await;
                                }
                            }
                            match select(Timer::after_millis(100), PRESENCE_EVENTS.receive()).await {
                                Either::First(_) => {}
                                Either::Second(()) => {
                                    accepted = true;
                                    break;
                                }
                            }
                        }
                        if !accepted {
                            if let Ok(packets) = ctaphid.response(
                                cid,
                                cmd,
                                &[Status::UserActionTimeout.code()],
                            ) {
                                send_packets(profile_id, packets).await;
                            }
                            continue;
                        }
                    }

                    let flash = SharedFlash::new(self.flash);
                    let store = FidoStore::new(flash, self.flash_range.clone());
                    let backend = C6Backend::new(&mut self.hmac, self.key_id, store.clone());
                    let mut authenticator = Authenticator::new(backend, store, ReadyPresence, authenticator_config());
                    let response = authenticator.process(&request, now_ms());

                    match ctaphid.response(cid, cmd, &response) {
                        Ok(packets) => send_packets(profile_id, packets).await,
                        Err(_) => {
                            let _ = ctaphid.abort(cid);
                        }
                    }
                }
            }
        }
    }
}

/// Clear FIDO state when a BLE connection ends.
pub(crate) fn on_disconnect() {
    presence::reset_on_disconnect();
}
