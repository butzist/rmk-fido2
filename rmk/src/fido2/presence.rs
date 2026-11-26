//! User presence from a dedicated two-key combo.
//!
//! Assign `Action::User(FIDO2_PRESENCE_USER_ID)` to two physical keys. The FIDO
//! service accepts a presence request only while both positions are held.

use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex;
use heapless::Vec;

use crate::event::{KeyboardEvent, KeyboardEventSource};
use crate::fido2::FIDO_REQUEST;
use crate::RawMutex;

/// Reserved user-action id for the FIDO2 presence combo.
pub const FIDO2_PRESENCE_USER_ID: u8 = 31;

/// One presence assertion per satisfied combo.
pub(crate) static PRESENCE_EVENTS: Channel<RawMutex, (), 1> = Channel::new();

/// Currently held positions assigned to the reserved user action.
static HELD_KEYS: Mutex<RawMutex, Vec<KeyboardEventSource, 4>> = Mutex::new(Vec::new());

fn physical_source(source: KeyboardEventSource) -> Option<KeyboardEventSource> {
    match source {
        KeyboardEventSource::Key(_) => Some(source),
        _ => None,
    }
}

/// Feed a reserved user-key event into presence tracking.
///
/// Called from the keyboard action dispatcher. Releases remove their position;
/// two simultaneous distinct positions produce one presence event.
pub(crate) async fn note_user_key(event: KeyboardEvent) {
    let Some(source) = physical_source(event.source) else {
        return;
    };
    let mut held = HELD_KEYS.lock().await;
    if event.pressed {
        if held.contains(&source) {
            return;
        }
        if held.push(source).is_err() {
            return;
        }
        if held.len() >= 2 {
            held.clear();
            let _ = PRESENCE_EVENTS.try_send(());
        }
    } else {
        let mut idx = 0;
        while idx < held.len() {
            if held[idx] == source {
                held.remove(idx);
            } else {
                idx += 1;
            }
        }
    }
}

/// Drop a stale presence event left over from a previous operation.
pub(crate) fn clear_pending() {
    while PRESENCE_EVENTS.try_receive().is_ok() {}
}

/// Ensure the request channel does not carry a request while the GATT task is gone.
pub(crate) fn reset_on_disconnect() {
    clear_pending();
    FIDO_REQUEST.clear();
}
