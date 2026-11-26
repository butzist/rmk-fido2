//! ESP32-C6 key backend for the CTAP2 authenticator.
//!
//! The HMAC root key lives in a read-protected eFuse block. Each credential's
//! private scalar is derived from that key and the credential's opaque handle,
//! used once for an ECDSA signature, then zeroized.

use alloc::string::String;
use alloc::vec::Vec;
use core::marker::PhantomData;

use ctap2::{Backend, BackendError, NewKey, UvPolicy};
use embedded_storage_async::nor_flash::MultiwriteNorFlash as AsyncMultiwriteNorFlash;
use esp_hal::hmac::{Hmac, HmacPurpose, KeyId};
use p256::PublicKey;
use p256::ecdsa::DerSignature;
use p256::ecdsa::SigningKey;
use p256::ecdsa::signature::Signer;
use zeroize::Zeroize;

use super::store::FidoStore;

const KEY_DERIVATION_DOMAIN: &[u8] = b"rmk-fido2/p256/v1";
const RANDOM_DOMAIN: &[u8] = b"rmk-fido2/random/v1";
const DERIVED_KEY_LEN: usize = 32;

/// Backend backed by the C6 HMAC peripheral and software P-256 signing.
pub struct C6Backend<'hmac, 'hw, 'flash, F>
where
    F: AsyncMultiwriteNorFlash + 'flash,
{
    hmac: &'hmac mut Hmac<'hw>,
    key_id: KeyId,
    store: FidoStore<'flash, F>,
    _flash: PhantomData<F>,
}

impl<'hmac, 'hw, 'flash, F> C6Backend<'hmac, 'hw, 'flash, F>
where
    F: AsyncMultiwriteNorFlash + 'flash,
{
    pub fn new(hmac: &'hmac mut Hmac<'hw>, key_id: KeyId, store: FidoStore<'flash, F>) -> Self {
        Self {
            hmac,
            key_id,
            store,
            _flash: PhantomData,
        }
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
            let mut remaining = part;
            while !remaining.is_empty() {
                match self.hmac.update(remaining) {
                    Ok(rest) => remaining = rest,
                    Err(_) => {}
                }
            }
        }
        loop {
            match self.hmac.finalize(out) {
                Ok(()) => return Ok(()),
                Err(_) => {}
            }
        }
    }

    /// Recreate a private scalar from an opaque key handle.
    fn signing_key(&mut self, handle: &[u8]) -> Result<SigningKey, BackendError> {
        for counter in 0u8..=u8::MAX {
            let mut seed = [0u8; DERIVED_KEY_LEN];
            self.hmac3(KEY_DERIVATION_DOMAIN, handle, &[counter], &mut seed)?;
            let key = SigningKey::from_slice(&seed).ok();
            seed.zeroize();
            if let Some(key) = key {
                return Ok(key);
            }
        }
        Err(BackendError::Failed(String::from(
            "eFuse HMAC did not yield a valid P-256 scalar",
        )))
    }
}

impl<'hmac, 'hw, 'flash, F> Backend for C6Backend<'hmac, 'hw, 'flash, F>
where
    F: AsyncMultiwriteNorFlash + 'flash,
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
                .hmac3(RANDOM_DOMAIN, &counter_bytes, &[], &mut block)
                .is_err()
            {
                chunk.fill(0);
                continue;
            }
            chunk.copy_from_slice(&block[..chunk.len()]);
            block.zeroize();
        }
    }

    fn create_key(
        &mut self,
        _rp_id: &str,
        _user_id: &[u8],
        _uv: UvPolicy,
    ) -> Result<NewKey, BackendError> {
        let mut handle = [0u8; ctap2::CREDENTIAL_ID_LEN];
        self.random(&mut handle);
        let signing_key = self.signing_key(&handle)?;
        let public_key = PublicKey::from_sec1_bytes(
            signing_key.verifying_key().to_encoded_point(false).as_bytes(),
        )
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
