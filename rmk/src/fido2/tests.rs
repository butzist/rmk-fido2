use embassy_embedded_hal::adapter::BlockingAsync;
use p256::ecdsa::VerifyingKey;
use p256::ecdsa::signature::Verifier;

use super::*;
use crate::event::KeyboardEvent;
use crate::test_support::InMemoryFlash;
use ctap2::authdata::{FLAG_AT, FLAG_UP};
use ctap2::cbor::{Out, Value, decode, encode};
use ctap2::{Bytes, CredentialStore, Status, command, der};

const FLASH_SIZE: usize = 64 * 1024;
type TestFlash = InMemoryFlash<FLASH_SIZE, 4096, 4>;

/// Deterministic stand-in for the eFuse HMAC key source.
#[derive(Clone, Copy)]
struct TestKeyDerivation {
    secret: [u8; 32],
}

impl Default for TestKeyDerivation {
    fn default() -> Self {
        Self { secret: [0x5a; 32] }
    }
}

impl KeyDerivation for TestKeyDerivation {
    fn derive(&mut self, domain: &[u8], a: &[u8], b: &[u8], out: &mut [u8]) -> Result<(), ctap2::BackendError> {
        let mut state = [0u8; 32];
        let mut idx = 0usize;
        for &byte in domain.iter().chain(a).chain(b).chain(&self.secret) {
            state[idx] ^= byte.rotate_left((idx % 8) as u32).wrapping_add(idx as u8);
            idx = (idx + 1) % state.len();
        }
        for i in 0..state.len() {
            state[i] ^= state[(i + 7) % state.len()].rotate_left(5).wrapping_add(0x9e + i as u8);
            state[i] = state[i].rotate_left(1).wrapping_mul(31).wrapping_add(i as u8);
        }
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = state[i % state.len()];
        }
        Ok(())
    }
}

fn test_store(flash: &TestFlash) -> FidoStore<'static, BlockingAsync<TestFlash>> {
    FidoStore::new(BlockingAsync::new(flash.clone()), 0..FLASH_SIZE as u32)
}

fn request(command: u8, params: &Out<'_>) -> Bytes {
    let mut bytes = Vec::with_capacity(1);
    bytes.push(command);
    bytes.extend_from_slice(&encode(params));
    Bytes::copy_from_slice(&bytes)
}

fn make_credential_request(client_hash: &[u8], user_id: &[u8]) -> Bytes {
    request(
        command::MAKE_CREDENTIAL,
        &Out::Map(vec![
            (Out::Int(0x01), Out::Bytes(client_hash)),
            (
                Out::Int(0x02),
                Out::Map(vec![
                    (Out::Text("id"), Out::Text("example.com")),
                    (Out::Text("name"), Out::Text("Example")),
                ]),
            ),
            (
                Out::Int(0x03),
                Out::Map(vec![
                    (Out::Text("id"), Out::Bytes(user_id)),
                    (Out::Text("name"), Out::Text("ada")),
                ]),
            ),
            (
                Out::Int(0x04),
                Out::Array(vec![Out::Map(vec![
                    (Out::Text("type"), Out::Text("public-key")),
                    (Out::Text("alg"), Out::Int(-7)),
                ])]),
            ),
            (Out::Int(0x07), Out::Map(vec![(Out::Text("rk"), Out::Bool(true))])),
        ]),
    )
}

fn get_assertion_request(client_hash: &[u8], credential_id: &[u8]) -> Bytes {
    request(
        command::GET_ASSERTION,
        &Out::Map(vec![
            (Out::Int(0x01), Out::Text("example.com")),
            (Out::Int(0x02), Out::Bytes(client_hash)),
            (
                Out::Int(0x03),
                Out::Array(vec![Out::Map(vec![
                    (Out::Text("id"), Out::Bytes(credential_id)),
                    (Out::Text("type"), Out::Text("public-key")),
                ])]),
            ),
        ]),
    )
}

fn assert_status(response: &[u8], expected: Status) {
    assert!(!response.is_empty(), "empty CTAP response");
    assert_eq!(Status::from_code(response[0]), Some(expected), "unexpected CTAP status");
}

fn response_value(response: &[u8]) -> Value {
    let body = Bytes::copy_from_slice(&response[1..]);
    decode(&body).expect("valid CBOR response")
}

fn bytes_field(value: &Value, key: i64) -> Vec<u8> {
    value
        .get(key)
        .unwrap_or_else(|| panic!("missing CBOR field {key}"))
        .as_bytes()
        .unwrap_or_else(|_| panic!("CBOR field {key} is not a byte string"))
        .as_slice()
        .to_vec()
}

fn credential_id_from_auth_data(auth_data: &[u8]) -> Vec<u8> {
    assert!(auth_data.len() >= 55, "short authenticator data");
    let len = u16::from_be_bytes([auth_data[53], auth_data[54]]) as usize;
    assert!(auth_data.len() >= 55 + len, "truncated credential id");
    auth_data[55..55 + len].to_vec()
}

fn sign_count(auth_data: &[u8]) -> u32 {
    u32::from_be_bytes(auth_data[33..37].try_into().unwrap())
}

fn verify_signature(public_key: &[u8], message: &[u8], signature: &[u8]) {
    let key = VerifyingKey::from_sec1_bytes(public_key).expect("valid stored public key");
    let signature = der::decode(signature).expect("DER signature");
    key.verify(message, &signature).expect("valid signature");
}

#[test]
fn registration_and_assertion_persist_credentials_and_verify_signatures() {
    let flash = TestFlash::new();
    let registration_hash = [0xa5; 32];
    let assertion_hash = [0x5a; 32];

    let registration = {
        let store = test_store(&flash);
        process_ctap_request(
            TestKeyDerivation::default(),
            store,
            ReadyPresence,
            &make_credential_request(&registration_hash, b"user-1"),
            0,
        )
    };
    assert_status(&registration, Status::Ok);
    let registration_value = response_value(&registration);
    let registration_auth = bytes_field(&registration_value, 0x02);
    assert_ne!(registration_auth[32] & FLAG_UP, 0);
    assert_ne!(registration_auth[32] & FLAG_AT, 0);
    assert_eq!(registration_auth[32] & 0x04, 0, "UV must not be advertised");
    assert_eq!(sign_count(&registration_auth), 1);
    let credential_id = credential_id_from_auth_data(&registration_auth);

    let (public_key, key_handle) = {
        let store = test_store(&flash);
        let credential = store
            .get(&credential_id)
            .expect("store read")
            .expect("registered credential");
        (
            credential.public_key.as_slice().to_vec(),
            credential.key_handle.as_slice().to_vec(),
        )
    };
    assert_eq!(key_handle.len(), ctap2::CREDENTIAL_ID_LEN);

    let attestation_sig = registration_value
        .get(0x03)
        .expect("attestation statement")
        .get_text("sig")
        .expect("packed self attestation signature")
        .as_bytes()
        .expect("signature bytes");
    let mut signed = registration_auth.clone();
    signed.extend_from_slice(&registration_hash);
    verify_signature(&public_key, &signed, attestation_sig.as_slice());

    // Rebuild the store from the same flash bytes to simulate a reboot before use.
    let assertion = {
        let store = test_store(&flash);
        process_ctap_request(
            TestKeyDerivation::default(),
            store,
            ReadyPresence,
            &get_assertion_request(&assertion_hash, &credential_id),
            1_000,
        )
    };
    assert_status(&assertion, Status::Ok);
    let assertion_value = response_value(&assertion);
    let asserted_id = assertion_value
        .get(0x01)
        .expect("asserted credential")
        .get_text("id")
        .expect("asserted credential id")
        .as_bytes()
        .expect("credential id bytes");
    assert_eq!(asserted_id.as_slice(), credential_id);
    let assertion_auth = bytes_field(&assertion_value, 0x02);
    assert_ne!(assertion_auth[32] & FLAG_UP, 0);
    assert_eq!(assertion_auth[32] & 0x04, 0);
    assert_eq!(sign_count(&assertion_auth), 2);

    let signature = bytes_field(&assertion_value, 0x03);
    let mut signed = assertion_auth.clone();
    signed.extend_from_slice(&assertion_hash);
    verify_signature(&public_key, &signed, &signature);
}

#[test]
fn repeated_registration_never_reuses_a_credential_id() {
    let flash = TestFlash::new();
    let mut ids = Vec::new();
    for user_id in [b"user-1".as_slice(), b"user-2".as_slice()] {
        let response = {
            let store = test_store(&flash);
            process_ctap_request(
                TestKeyDerivation::default(),
                store,
                ReadyPresence,
                &make_credential_request(&[0x11; 32], user_id),
                0,
            )
        };
        assert_status(&response, Status::Ok);
        let value = response_value(&response);
        ids.push(credential_id_from_auth_data(&bytes_field(&value, 0x02)));
    }
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn presence_gating_only_applies_to_interactive_commands() {
    for command in [
        command::MAKE_CREDENTIAL,
        command::GET_ASSERTION,
        command::RESET,
        command::SELECTION,
    ] {
        assert!(needs_presence(&Bytes::copy_from_slice(&[command, 0xa0]), false));
    }
    for command in [
        command::GET_INFO,
        command::GET_NEXT_ASSERTION,
        command::CLIENT_PIN,
        0xff,
    ] {
        assert!(!needs_presence(&Bytes::copy_from_slice(&[command, 0xa0]), false));
    }
    assert!(!needs_presence(&Bytes::empty(), false));
}

#[test]
fn silent_auth_requires_opt_in_and_allow_list() {
    // GET_ASSERTION with `up=false` and a non-empty allowList.
    let silent = Bytes::copy_from_slice(&[
        command::GET_ASSERTION,
        0xa2,
        0x03,
        0x81,
        0xa1,
        0x62,
        b'i',
        b'd',
        0x41,
        0x01,
        0x05,
        0xa1,
        0x62,
        b'u',
        b'p',
        0xf4,
    ]);
    assert!(needs_presence(&silent, false));
    assert!(!needs_presence(&silent, true));

    let no_allow_list = Bytes::copy_from_slice(&[command::GET_ASSERTION, 0xa1, 0x05, 0xa1, 0x62, b'u', b'p', 0xf4]);
    assert!(needs_presence(&no_allow_list, true));

    let malformed = Bytes::copy_from_slice(&[
        command::GET_ASSERTION,
        0xa2,
        0x03,
        0x81,
        0xa1,
        0x62,
        b'i',
        b'd',
        0x41,
        0x01,
        0x05,
        0xa1,
        0x62,
        b'u',
        b'p',
    ]);
    assert!(needs_presence(&malformed, true));

    let make_credential = Bytes::copy_from_slice(&[command::MAKE_CREDENTIAL, 0xa1, 0x62, b'u', b'p', 0xf4]);
    assert!(needs_presence(&make_credential, true));
}

#[test]
fn presence_requires_two_distinct_configured_physical_keys() {
    presence::reset_for_test();

    // A single configured key is not enough.
    presence::note_user_key(KeyboardEvent::key(3, 1, true));
    assert!(presence::PRESENCE_EVENTS.try_receive().is_err());
    // Repeated presses of the same position must not count as a second key.
    presence::note_user_key(KeyboardEvent::key(3, 1, true));
    assert!(presence::PRESENCE_EVENTS.try_receive().is_err());

    // The second configured position completes the combo exactly once.
    presence::note_user_key(KeyboardEvent::key(3, 2, true));
    assert!(presence::PRESENCE_EVENTS.try_receive().is_ok());
    assert!(presence::PRESENCE_EVENTS.try_receive().is_err());
    presence::note_user_key(KeyboardEvent::key(3, 3, true));
    assert!(presence::PRESENCE_EVENTS.try_receive().is_err());

    // Non-physical key sources are never part of the presence combo.
    presence::note_user_key(KeyboardEvent::virtual_key(31, true));
    assert!(presence::PRESENCE_EVENTS.try_receive().is_err());

    presence::reset_for_test();
}

#[test]
fn debug_token_parser_accepts_exactly_32_hex_bytes() {
    let hex = b"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    let mut line = b"enable_jtag ".to_vec();
    line.extend_from_slice(hex);

    assert_eq!(
        parse_debug_token(&line),
        Some([
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x00, 0x11,
            0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        ])
    );

    let mut upper = b"enable_jtag ".to_vec();
    upper.extend_from_slice(b"ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789");
    assert!(parse_debug_token(&upper).is_some());
}

#[test]
fn debug_token_parser_rejects_bad_length_and_format() {
    assert_eq!(parse_debug_token(b"enable_jtag 00"), None);
    assert_eq!(parse_debug_token(b"enable_jtag "), None);
    assert_eq!(parse_debug_token(b"jtag "), None);

    let mut invalid = b"enable_jtag ".to_vec();
    invalid.extend_from_slice(b"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeg");
    assert_eq!(parse_debug_token(&invalid), None);
}
