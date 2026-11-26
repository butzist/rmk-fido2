//! FIDO2 authenticator status events.

use rmk_macro::event;

/// User-visible state of the FIDO2 authenticator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum FidoStatus {
    /// No FIDO2 operation is in progress.
    #[default]
    Idle,
    /// Waiting for the two-key presence combo.
    WaitingForPresence,
    /// Processing a CTAP command.
    Working,
    /// The last CTAP command completed successfully.
    Success,
    /// The last CTAP command failed.
    Failed,
    /// The presence wait timed out.
    Timeout,
    /// The host cancelled the operation.
    Cancelled,
}

/// FIDO2 status changed event.
#[event(channel_size = 4, pubs = 1, subs = 1)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct FidoStatusEvent(pub FidoStatus);

impl_payload_wrapper!(FidoStatusEvent, FidoStatus);
