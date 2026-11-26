//! FIDO2/WebAuthn authenticator for ESP32-C6 BLE master firmware.
//!
//! The CTAP2 core comes from `se-fido-ctap2`. This module supplies the C6
//! eFuse-HMAC key backend, a flash-backed credential store, user presence from
//! a dedicated two-key combo, and the BLE GATT transport glue.
//!
//! The CTAP processing path is generic over the key source so the same workflow
//! can run on the host with deterministic key material.

mod backend;
pub(crate) mod presence;
mod store;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;

use ctap2::{
    Authenticator, AuthenticatorConfig, Bytes, Presence, PresenceError, PresenceRequest, UserPresence, UvPolicy,
};

#[cfg(feature = "esp32c6_ble")]
use ctap2::{AsyncAuthenticator, AsyncUserPresence, Status};
use embassy_sync::channel::Channel;
use embedded_storage_async::nor_flash::MultiwriteNorFlash as AsyncMultiwriteNorFlash;

#[cfg(feature = "esp32c6_ble")]
use core::ops::Range;
#[cfg(feature = "esp32c6_ble")]
use embassy_futures::select::{Either, Either3, select, select3};
#[cfg(feature = "esp32c6_ble")]
use embassy_time::{Duration, Instant, Timer};
#[cfg(feature = "esp32c6_ble")]
use embedded_storage::nor_flash::MultiwriteNorFlash;
#[cfg(feature = "esp32c6_ble")]
use esp_hal::hmac::{Hmac, KeyId};

pub use presence::FIDO2_PRESENCE_USER_ID;
#[cfg(feature = "esp32c6_ble")]
use store::AsyncFidoStore;
pub use store::{FidoStore, MAX_CREDENTIALS};

const DEBUG_TOKEN_LEN: usize = 32;
const ENABLE_JTAG_PREFIX: &[u8] = b"enable_jtag ";

/// Parse the `enable_jtag <64 hex chars>` command used by the authenticated USB
/// debug profile.
pub fn parse_debug_token(line: &[u8]) -> Option<[u8; DEBUG_TOKEN_LEN]> {
    let hex = line.strip_prefix(ENABLE_JTAG_PREFIX)?;
    if hex.len() != DEBUG_TOKEN_LEN * 2 {
        return None;
    }

    let mut token = [0u8; DEBUG_TOKEN_LEN];
    for (index, slot) in token.iter_mut().enumerate() {
        *slot = (hex_nibble(hex[index * 2])? << 4) | hex_nibble(hex[index * 2 + 1])?;
    }
    Some(token)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(feature = "esp32c6_ble")]
use self::backend::{AsyncFidoBackend, AsyncKeyDerivation, C6KeyDerivation};
use self::backend::{FidoBackend, KeyDerivation};
#[cfg(feature = "esp32c6_ble")]
use self::presence::PRESENCE_EVENTS;
use crate::RawMutex;
#[cfg(feature = "esp32c6_ble")]
use crate::core_traits::Runnable;
#[cfg(feature = "esp32c6_ble")]
use crate::event::{FidoStatus, FidoStatusEvent, publish_event};
#[cfg(feature = "esp32c6_ble")]
use crate::storage::{FlashMutex, SharedFlash};

/// CTAPHID packets from GATT writes: `(BLE profile id, 64-byte packet)`.
pub(crate) static FIDO_REQUEST: Channel<RawMutex, (u8, [u8; 64]), 8> = Channel::new();
/// CTAPHID packets to send as GATT notifications: `(BLE profile id, 64-byte packet)`.
pub(crate) static FIDO_RESPONSE: Channel<RawMutex, (u8, [u8; 64]), 16> = Channel::new();
/// BLE profile ids whose CTAPHID state must be reset after disconnect.
pub(crate) static FIDO_RESET: Channel<RawMutex, u8, 8> = Channel::new();

#[cfg(feature = "esp32c6_ble")]
const PRESENCE_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(feature = "esp32c6_ble")]
const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(1000);

#[cfg(feature = "esp32c6_ble")]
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

fn is_silent_get_assertion(request: &Bytes) -> bool {
    let Some(payload) = request.slice(1..request.len()) else {
        return false;
    };
    let Ok(value) = ctap2::cbor::decode(&payload) else {
        return false;
    };
    let Some(options) = value.get(0x05) else {
        return false;
    };
    if !matches!(options.get_text("up").and_then(|v| v.as_bool().ok()), Some(false)) {
        return false;
    }
    // Match se-fido's silent-authentication policy: without an allow list the
    // authenticator would reject the request instead of asking for presence.
    matches!(value.get(0x03).and_then(|v| v.as_array().ok()), Some(ids) if !ids.is_empty())
}

fn needs_presence(request: &Bytes, allow_silent_auth: bool) -> bool {
    let Some(&command) = request.first() else {
        return false;
    };
    if !matches!(
        command,
        ctap2::command::MAKE_CREDENTIAL
            | ctap2::command::GET_ASSERTION
            | ctap2::command::RESET
            | ctap2::command::SELECTION
    ) {
        return false;
    }
    !(allow_silent_auth && command == ctap2::command::GET_ASSERTION && is_silent_get_assertion(request))
}

fn authenticator_config() -> AuthenticatorConfig {
    AuthenticatorConfig {
        // No PIN or built-in UV is implemented, so do not advertise `uv`.
        default_uv_policy: UvPolicy::None,
        ..Default::default()
    }
}

/// Run one CTAP request through the real store and authenticator core.
///
/// Firmware and host tests differ only in the [`KeyDerivation`] implementation.
fn process_ctap_request<'flash, F, K, P>(
    derivation: K,
    store: FidoStore<'flash, F>,
    presence: P,
    request: &Bytes,
    now_ms: u64,
) -> Vec<u8>
where
    F: AsyncMultiwriteNorFlash + 'flash,
    K: KeyDerivation,
    P: UserPresence,
{
    let backend = FidoBackend::new(derivation, store.clone());
    Authenticator::new(backend, store, presence, authenticator_config()).process(request, now_ms)
}

#[cfg(feature = "esp32c6_ble")]
fn reset_ctaphid_server(ctaphid: &mut [ctaphid::Server], profile_id: u8) {
    if let Some(server) = ctaphid.get_mut(profile_id as usize) {
        *server = ctaphid::Server::new(ctaphid::Config::default());
    }
}

#[cfg(feature = "esp32c6_ble")]
async fn send_packets(profile_id: u8, packets: Vec<[u8; 64]>) {
    for packet in packets {
        FIDO_RESPONSE.send((profile_id, packet)).await;
    }
}

#[cfg(feature = "esp32c6_ble")]
async fn process_ctap_request_async<'flash, F, K, P>(
    derivation: K,
    store: FidoStore<'flash, F>,
    presence: P,
    request: &Bytes,
    now_ms: u64,
) -> Vec<u8>
where
    F: AsyncMultiwriteNorFlash + 'flash,
    K: AsyncKeyDerivation,
    P: AsyncUserPresence,
{
    let store = AsyncFidoStore::new(store);
    store.ensure_initialized().await;
    let backend = AsyncFidoBackend::new(derivation, store.clone());
    AsyncAuthenticator::new(backend, store, presence, authenticator_config())
        .process(request, now_ms)
        .await
}

/// FIDO2 background service.
///
/// Add this to `run_all!` on the ESP32-C6 master. The flash partition must be
/// dedicated to FIDO2 and must not overlap RMK's own storage partition.
#[cfg(feature = "esp32c6_ble")]
pub struct FidoService<'flash, 'hw, F>
where
    F: MultiwriteNorFlash,
{
    flash: &'flash FlashMutex<F>,
    flash_range: Range<u32>,
    hmac: Hmac<'hw>,
    key_id: KeyId,
    allow_silent_auth: bool,
}

#[cfg(feature = "esp32c6_ble")]
impl<'flash, 'hw, F> FidoService<'flash, 'hw, F>
where
    F: MultiwriteNorFlash,
{
    /// `allow_silent_auth` opts into CTAP `up=false` assertions that name a
    /// credential in the request's allow list. Other interactive commands
    /// always require the two-key combo.
    pub fn new(
        flash: &'flash FlashMutex<F>,
        flash_range: Range<u32>,
        hmac: Hmac<'hw>,
        key_id: KeyId,
        allow_silent_auth: bool,
    ) -> Self {
        Self {
            flash,
            flash_range,
            hmac,
            key_id,
            allow_silent_auth,
        }
    }
}

#[cfg(feature = "esp32c6_ble")]
impl<F> Runnable for FidoService<'_, '_, F>
where
    F: MultiwriteNorFlash,
{
    async fn run(&mut self) -> ! {
        let mut ctaphid = core::array::from_fn::<_, { crate::NUM_BLE_PROFILES as usize + 1 }, _>(|_| {
            ctaphid::Server::new(ctaphid::Config::default())
        });

        loop {
            let (profile_id, packet) = match select(FIDO_REQUEST.receive(), FIDO_RESET.receive()).await {
                Either::First(request) => request,
                Either::Second(reset_profile_id) => {
                    reset_ctaphid_server(&mut ctaphid, reset_profile_id);
                    continue;
                }
            };
            let packet_now_ms = now_ms();
            let action = {
                let Some(server) = ctaphid.get_mut(profile_id as usize) else {
                    continue;
                };
                server.handle_report(&packet, packet_now_ms)
            };
            match action {
                ctaphid::Action::None => {}
                ctaphid::Action::Send(packets) | ctaphid::Action::Wink(packets) => {
                    send_packets(profile_id, packets).await;
                }
                ctaphid::Action::Cancel { cid } => {
                    // A CANCEL outside the presence wait has no CTAP operation
                    // to interrupt yet; keep the channel abort behavior.
                    publish_event(FidoStatusEvent(FidoStatus::Cancelled));
                    if let Some(server) = ctaphid.get_mut(profile_id as usize) {
                        server.abort(cid);
                    }
                }
                ctaphid::Action::Process { cid, cmd, payload } => {
                    let request = Bytes::copy_from_slice(&payload);
                    let presence_gated = needs_presence(&request, self.allow_silent_auth);
                    publish_event(FidoStatusEvent(if presence_gated {
                        FidoStatus::WaitingForPresence
                    } else {
                        FidoStatus::Working
                    }));
                    if presence_gated {
                        presence::clear_pending();
                        let deadline = Instant::now() + PRESENCE_TIMEOUT;
                        let mut keepalive_at = Instant::now() + KEEPALIVE_INTERVAL;
                        let mut accepted = false;
                        let mut cancelled = false;
                        let mut disconnected = false;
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
                            let presence_or_tick = select(Timer::after_millis(100), PRESENCE_EVENTS.receive());
                            match select3(presence_or_tick, FIDO_REQUEST.receive(), FIDO_RESET.receive()).await {
                                Either3::First(Either::First(_)) => {}
                                Either3::First(Either::Second(())) => {
                                    accepted = true;
                                    break;
                                }
                                Either3::Second((report_profile_id, packet)) => {
                                    let report_now_ms = now_ms();
                                    let action = {
                                        let Some(report_server) = ctaphid.get_mut(report_profile_id as usize) else {
                                            continue;
                                        };
                                        report_server.handle_report(&packet, report_now_ms)
                                    };
                                    match action {
                                        ctaphid::Action::Cancel { cid: cancel_cid } if cancel_cid == cid => {
                                            cancelled = true;
                                            break;
                                        }
                                        ctaphid::Action::Send(packets) | ctaphid::Action::Wink(packets) => {
                                            send_packets(report_profile_id, packets).await;
                                        }
                                        _ => {}
                                    }
                                }
                                Either3::Third(reset_profile_id) => {
                                    reset_ctaphid_server(&mut ctaphid, reset_profile_id);
                                    if reset_profile_id == profile_id {
                                        disconnected = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if disconnected {
                            continue;
                        }
                        if cancelled {
                            publish_event(FidoStatusEvent(FidoStatus::Cancelled));
                            let response = ctaphid
                                .get_mut(profile_id as usize)
                                .and_then(|server| server.response(cid, cmd, &[Status::KeepaliveCancel.code()]).ok());
                            if let Some(packets) = response {
                                send_packets(profile_id, packets).await;
                            }
                            continue;
                        }
                        if !accepted {
                            publish_event(FidoStatusEvent(FidoStatus::Timeout));
                            let response = ctaphid
                                .get_mut(profile_id as usize)
                                .and_then(|server| server.response(cid, cmd, &[Status::UserActionTimeout.code()]).ok());
                            if let Some(packets) = response {
                                send_packets(profile_id, packets).await;
                            }
                            continue;
                        }
                        publish_event(FidoStatusEvent(FidoStatus::Working));
                    }

                    let flash = SharedFlash::new(self.flash);
                    let store = FidoStore::new_uninitialized(flash, self.flash_range.clone());
                    let derivation = C6KeyDerivation::new(&mut self.hmac, self.key_id);
                    let response =
                        process_ctap_request_async(derivation, store, ReadyPresence, &request, packet_now_ms).await;
                    let status = match Status::from_code(response[0]) {
                        Some(Status::Ok) => FidoStatus::Success,
                        Some(Status::KeepaliveCancel) => FidoStatus::Cancelled,
                        Some(Status::UserActionTimeout) => FidoStatus::Timeout,
                        _ => FidoStatus::Failed,
                    };
                    publish_event(FidoStatusEvent(status));

                    let reply = ctaphid
                        .get_mut(profile_id as usize)
                        .and_then(|server| server.response(cid, cmd, &response).ok());
                    match reply {
                        Some(packets) => send_packets(profile_id, packets).await,
                        None => {
                            if let Some(server) = ctaphid.get_mut(profile_id as usize) {
                                server.abort(cid);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Clear FIDO state when a BLE connection ends.
pub(crate) fn on_disconnect(profile_id: u8) {
    presence::reset_on_disconnect();
    #[cfg(feature = "esp32c6_ble")]
    {
        let _ = FIDO_RESET.try_send(profile_id);
        publish_event(FidoStatusEvent(FidoStatus::Idle));
    }
}
