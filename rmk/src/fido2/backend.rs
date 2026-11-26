//! Key backend for the CTAP2 authenticator.
//!
//! The firmware key source is the ESP32-C6 eFuse HMAC peripheral. Keeping the
//! HMAC calls behind [`KeyDerivation`] lets host tests exercise the same
//! credential workflow with deterministic key material.

use alloc::string::String;
use alloc::vec::Vec;

use ctap2::{AsyncBackend, Backend, BackendError, NewKey, UvPolicy};
use embedded_storage_async::nor_flash::MultiwriteNorFlash as AsyncMultiwriteNorFlash;
use p256::PublicKey;
use p256::ecdsa::DerSignature;
use p256::ecdsa::SigningKey;
use p256::ecdsa::signature::Signer;
use zeroize::Zeroize;

#[cfg(feature = "esp32c6_ble")]
use embassy_time::Timer;
#[cfg(feature = "esp32c6_ble")]
use esp_hal::hmac::{Hmac, HmacPurpose, KeyId};

use super::store::{AsyncFidoStore, FidoStore};

const KEY_DERIVATION_DOMAIN: &[u8] = b"rmk-fido2/p256/v1";
const RANDOM_DOMAIN: &[u8] = b"rmk-fido2/random/v1";
const DERIVED_KEY_LEN: usize = 32;
#[cfg(feature = "esp32c6_ble")]
const HMAC_POLL_LIMIT: usize = 1024;

/// Deterministic key material source, backed by eFuse HMAC in firmware.
pub(crate) trait KeyDerivation {
    fn derive(&mut self, domain: &[u8], a: &[u8], b: &[u8], out: &mut [u8]) -> Result<(), BackendError>;
}

#[allow(async_fn_in_trait)]
pub(crate) trait AsyncKeyDerivation {
    async fn derive(&mut self, domain: &[u8], a: &[u8], b: &[u8], out: &mut [u8]) -> Result<(), BackendError>;
}

/// CTAP2 backend using derived P-256 scalars and software ECDSA signing.
pub(crate) struct FidoBackend<'flash, F, K>
where
    F: AsyncMultiwriteNorFlash + 'flash,
    K: KeyDerivation,
{
    derivation: K,
    store: FidoStore<'flash, F>,
}

impl<'flash, F, K> FidoBackend<'flash, F, K>
where
    F: AsyncMultiwriteNorFlash + 'flash,
    K: KeyDerivation,
{
    pub(crate) fn new(derivation: K, store: FidoStore<'flash, F>) -> Self {
        Self { derivation, store }
    }

    /// Recreate a private scalar from an opaque key handle.
    fn signing_key(&mut self, handle: &[u8]) -> Result<SigningKey, BackendError> {
        for counter in 0u8..=u8::MAX {
            let mut seed = [0u8; DERIVED_KEY_LEN];
            self.derivation
                .derive(KEY_DERIVATION_DOMAIN, handle, &[counter], &mut seed)?;
            let key = SigningKey::from_slice(&seed).ok();
            seed.zeroize();
            if let Some(key) = key {
                return Ok(key);
            }
        }
        Err(BackendError::Failed(String::from(
            "key derivation did not yield a valid P-256 scalar",
        )))
    }
}

impl<F, K> Backend for FidoBackend<'_, F, K>
where
    F: AsyncMultiwriteNorFlash,
    K: KeyDerivation,
{
    fn random(&mut self, out: &mut [u8]) {
        let counter = match self.store.next_random_counter() {
            Ok(counter) => counter,
            Err(_) => {
                // CTAP Backend::random cannot fail. With a shared flash mutex,
                // reaching this branch means the store is unrecoverable.
                out.fill(0);
                return;
            }
        };
        for (chunk_idx, chunk) in out.chunks_mut(DERIVED_KEY_LEN).enumerate() {
            let counter_bytes = (counter.wrapping_add(chunk_idx as u64)).to_be_bytes();
            let mut block = [0u8; DERIVED_KEY_LEN];
            if self
                .derivation
                .derive(RANDOM_DOMAIN, &counter_bytes, &[], &mut block)
                .is_err()
            {
                chunk.fill(0);
                continue;
            }
            chunk.copy_from_slice(&block[..chunk.len()]);
            block.zeroize();
        }
    }

    fn create_key(&mut self, _rp_id: &str, _user_id: &[u8], _uv: UvPolicy) -> Result<NewKey, BackendError> {
        let mut handle = [0u8; ctap2::CREDENTIAL_ID_LEN];
        Backend::random(self, &mut handle);
        let signing_key = self.signing_key(&handle)?;
        let public_key = PublicKey::from_sec1_bytes(signing_key.verifying_key().to_encoded_point(false).as_bytes())
            .map_err(|_| BackendError::Failed(String::from("invalid derived public key")))?;
        Ok(NewKey {
            handle: ctap2::Bytes::copy_from_slice(&handle),
            public_key,
        })
    }

    /// ECDSA P-256 SHA-256 over `message`, DER encoded as CTAP2 expects.
    fn sign(&mut self, handle: &[u8], message: &[u8]) -> Result<Vec<u8>, BackendError> {
        let signing_key = self.signing_key(handle)?;
        let signature: DerSignature = signing_key.sign(message);
        Ok(signature.to_bytes().to_vec())
    }

    /// Private keys are derived, so removing the credential is sufficient.
    fn delete_key(&mut self, _handle: &[u8]) -> Result<(), BackendError> {
        Ok(())
    }
}

/// Async CTAP2 backend for firmware. Flash and HMAC waits can yield here.
pub(crate) struct AsyncFidoBackend<'flash, F, K>
where
    F: AsyncMultiwriteNorFlash + 'flash,
    K: AsyncKeyDerivation,
{
    derivation: K,
    store: AsyncFidoStore<'flash, F>,
}

impl<'flash, F, K> AsyncFidoBackend<'flash, F, K>
where
    F: AsyncMultiwriteNorFlash + 'flash,
    K: AsyncKeyDerivation,
{
    pub(crate) fn new(derivation: K, store: AsyncFidoStore<'flash, F>) -> Self {
        Self { derivation, store }
    }

    async fn signing_key(&mut self, handle: &[u8]) -> Result<SigningKey, BackendError> {
        for counter in 0u8..=u8::MAX {
            let mut seed = [0u8; DERIVED_KEY_LEN];
            self.derivation
                .derive(KEY_DERIVATION_DOMAIN, handle, &[counter], &mut seed)
                .await?;
            let key = SigningKey::from_slice(&seed).ok();
            seed.zeroize();
            if let Some(key) = key {
                return Ok(key);
            }
        }
        Err(BackendError::Failed(String::from(
            "key derivation did not yield a valid P-256 scalar",
        )))
    }
}

impl<F, K> AsyncBackend for AsyncFidoBackend<'_, F, K>
where
    F: AsyncMultiwriteNorFlash,
    K: AsyncKeyDerivation,
{
    async fn random(&mut self, out: &mut [u8]) {
        let counter = match self.store.next_random_counter().await {
            Ok(counter) => counter,
            Err(_) => {
                out.fill(0);
                return;
            }
        };
        for (chunk_idx, chunk) in out.chunks_mut(DERIVED_KEY_LEN).enumerate() {
            let counter_bytes = (counter.wrapping_add(chunk_idx as u64)).to_be_bytes();
            let mut block = [0u8; DERIVED_KEY_LEN];
            if self
                .derivation
                .derive(RANDOM_DOMAIN, &counter_bytes, &[], &mut block)
                .await
                .is_err()
            {
                chunk.fill(0);
                continue;
            }
            chunk.copy_from_slice(&block[..chunk.len()]);
            block.zeroize();
        }
    }

    async fn create_key(&mut self, _rp_id: &str, _user_id: &[u8], _uv: UvPolicy) -> Result<NewKey, BackendError> {
        let mut handle = [0u8; ctap2::CREDENTIAL_ID_LEN];
        self.random(&mut handle).await;
        let signing_key = self.signing_key(&handle).await?;
        let public_key = PublicKey::from_sec1_bytes(signing_key.verifying_key().to_encoded_point(false).as_bytes())
            .map_err(|_| BackendError::Failed(String::from("invalid derived public key")))?;
        Ok(NewKey {
            handle: ctap2::Bytes::copy_from_slice(&handle),
            public_key,
        })
    }

    async fn sign(&mut self, handle: &[u8], message: &[u8]) -> Result<Vec<u8>, BackendError> {
        let signing_key = self.signing_key(handle).await?;
        let signature: DerSignature = signing_key.sign(message);
        Ok(signature.to_bytes().to_vec())
    }

    async fn delete_key(&mut self, _handle: &[u8]) -> Result<(), BackendError> {
        Ok(())
    }
}

/// eFuse HMAC key source for ESP32-C6 firmware.
#[cfg(feature = "esp32c6_ble")]
pub(crate) struct C6KeyDerivation<'hmac, 'hw> {
    hmac: &'hmac mut Hmac<'hw>,
    key_id: KeyId,
}

#[cfg(feature = "esp32c6_ble")]
impl<'hmac, 'hw> C6KeyDerivation<'hmac, 'hw> {
    pub(crate) fn new(hmac: &'hmac mut Hmac<'hw>, key_id: KeyId) -> Self {
        Self { hmac, key_id }
    }

    /// HMAC-SHA256 with the eFuse key, split into up to three message parts.
    fn hmac3(&mut self, a: &[u8], b: &[u8], c: &[u8], out: &mut [u8]) -> Result<(), BackendError> {
        self.hmac.init();
        if self.hmac.configure(HmacPurpose::ToUser, self.key_id).is_err() {
            return Err(BackendError::Failed(String::from(
                "HMAC eFuse key is missing or has the wrong purpose",
            )));
        }
        for part in [a, b, c] {
            if part.is_empty() {
                continue;
            }
            let mut remaining = part;
            for _ in 0..HMAC_POLL_LIMIT {
                match self.hmac.update(remaining) {
                    Ok(rest) => {
                        remaining = rest;
                        if remaining.is_empty() {
                            break;
                        }
                    }
                    Err(_) => core::hint::spin_loop(),
                }
            }
            if !remaining.is_empty() {
                return Err(BackendError::Failed(String::from("HMAC busy timeout")));
            }
        }
        for _ in 0..HMAC_POLL_LIMIT {
            if self.hmac.finalize(out).is_ok() {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(BackendError::Failed(String::from("HMAC busy timeout")))
    }

    async fn hmac3_async(&mut self, a: &[u8], b: &[u8], c: &[u8], out: &mut [u8]) -> Result<(), BackendError> {
        self.hmac.init();
        if self.hmac.configure(HmacPurpose::ToUser, self.key_id).is_err() {
            return Err(BackendError::Failed(String::from(
                "HMAC eFuse key is missing or has the wrong purpose",
            )));
        }
        for part in [a, b, c] {
            if part.is_empty() {
                continue;
            }
            let mut remaining = part;
            for _ in 0..HMAC_POLL_LIMIT {
                match self.hmac.update(remaining) {
                    Ok(rest) => {
                        remaining = rest;
                        if remaining.is_empty() {
                            break;
                        }
                    }
                    Err(_) => {}
                }
                Timer::after_micros(10).await;
            }
            if !remaining.is_empty() {
                return Err(BackendError::Failed(String::from("HMAC busy timeout")));
            }
        }
        for _ in 0..HMAC_POLL_LIMIT {
            if self.hmac.finalize(out).is_ok() {
                return Ok(());
            }
            Timer::after_micros(10).await;
        }
        Err(BackendError::Failed(String::from("HMAC busy timeout")))
    }
}

#[cfg(feature = "esp32c6_ble")]
impl KeyDerivation for C6KeyDerivation<'_, '_> {
    fn derive(&mut self, domain: &[u8], a: &[u8], b: &[u8], out: &mut [u8]) -> Result<(), BackendError> {
        self.hmac3(domain, a, b, out)
    }
}

#[cfg(feature = "esp32c6_ble")]
impl AsyncKeyDerivation for C6KeyDerivation<'_, '_> {
    async fn derive(&mut self, domain: &[u8], a: &[u8], b: &[u8], out: &mut [u8]) -> Result<(), BackendError> {
        self.hmac3_async(domain, a, b, out).await
    }
}

#[cfg(feature = "esp32c6_ble")]
pub(crate) type C6Backend<'hmac, 'hw, 'flash, F> = FidoBackend<'flash, F, C6KeyDerivation<'hmac, 'hw>>;

#[cfg(feature = "esp32c6_ble")]
pub(crate) type AsyncC6Backend<'hmac, 'hw, 'flash, F> = AsyncFidoBackend<'flash, F, C6KeyDerivation<'hmac, 'hw>>;
