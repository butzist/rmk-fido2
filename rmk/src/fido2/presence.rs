//! User presence from a dedicated two-key combo.
//!
//! Assign `Action::User(FIDO2_PRESENCE_USER_ID)` to two physical keys. The FIDO
//! service accepts a presence request only while both positions are held.

use core::cell::RefCell;

use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::channel::Channel;
use heapless::Vec;

use crate::RawMutex;
use crate::event::{KeyboardEvent, KeyboardEventSource};
use crate::fido2::FIDO_REQUEST;

/// Reserved user-action id for the FIDO2 presence combo.
pub const FIDO2_PRESENCE_USER_ID: u8 = 31;

/// One presence assertion per satisfied combo.
pub(crate) static PRESENCE_EVENTS: Channel<RawMutex, (), 1> = Channel::new();

/// Currently held positions assigned to the reserved user action.
static HELD_KEYS: BlockingMutex<RawMutex, RefCell<Vec<KeyboardEventSource, 4>>> =
    BlockingMutex::new(RefCell::new(Vec::new()));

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
pub(crate) fn note_user_key(event: KeyboardEvent) {
    let Some(source) = physical_source(event.source) else {
        return;
    };
    HELD_KEYS.lock(|slot| {
        let mut held = slot.borrow_mut();
        if event.pressed {
            if held.contains(&source) || held.push(source).is_err() {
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
    });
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

#[cfg(test)]
pub(crate) fn reset_for_test() {
    clear_pending();
    HELD_KEYS.lock(|slot| slot.borrow_mut().clear());
}
