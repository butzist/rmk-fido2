# FIDO2 architecture and security notes

This fork adds optional FIDO2/WebAuthn support to RMK firmware on the ESP32-C6.
It is not part of upstream RMK. The implementation uses the standard FIDO GATT
service over BLE and runs only on the master half of a split keyboard.

## Scope

- Chip: ESP32-C6 only. The `fido2` feature fails to compile with other chip
  features.
- Transport: BLE GATT service `0xFFFD` with Control Point `0xF1D0`, Status
  `0xF1DA`, and Protocol Version `0xF1DB`.
- CTAP2 core: `se-fido-ctap2` from our
  [`butzist/se-fido` fork](https://github.com/butzist/se-fido) `master` branch,
  declared in `rmk/Cargo.toml`. CTAPHID framing uses `se-fido-ctaphid` from the
  same fork.
- User presence: two keys assigned to `Action::User(31)`. A simultaneous press
  satisfies presence. There is no PIN or built-in user verification in this
  release, so authenticators do not claim `uv`.
- Topology: the split peripheral keeps the stock RMK master/slave link. Only the
  master exposes the FIDO service.

## Key storage and derivation

The root key is a 256-bit HMAC key burned into a read-protected ESP32-C6 eFuse
key block with purpose `HMAC_UP`. Firmware selects the key id with
`esp_hal::hmac::KeyId` and never reads the key bytes.

Per-credential private scalars are derived as:

```text
HMAC-SHA256(root_key, "rmk-fido2/p256/v1" || key_handle || counter)
```

The result is interpreted as a P-256 scalar. Invalid scalars are retried with
the next counter. The scalar exists transiently in RAM, is used once for DER
ECDSA signing with the `p256` crate, and is zeroized afterwards.

Flash contains only credential IDs, relying-party and user metadata, opaque key
handles, public keys, and counters. It contains no private keys and no root key.
A global signature counter is persisted before each assertion.

## Workflows

These activity diagrams describe the current implementation. Update them in the
same change that modifies a workflow; `FIDO_STATUS.md` tracks the ADRs, TODOs,
TECHDEBT, and status behind them.

### Host provisioning

```mermaid
flowchart TD
    A["Generate 32-byte key on host"] --> B["espefuse burn-key BLOCK_KEY0 with HMAC_UP"]
    B --> C["Review confirmation and choose BURN"]
    C --> D{"Read and write protection enabled?"}
    D -- "No" --> E["Stop: do not deploy this key"]
    D -- "Yes" --> F["Set matching Hmac KeyId in firmware"]
    F --> G["Flash firmware"]
    G --> H["Delete or archive the key file"]
```

### BLE and CTAPHID transport

```mermaid
flowchart TD
    A["Host writes FIDO Control Point 0xF1D0"] --> B{"Current BLE profile?"}
    B -- "No" --> X["Ignore write"]
    B -- "Yes" --> C["Copy at most 64 bytes into padded packet"]
    C --> D{"FIDO_REQUEST queue has space?"}
    D -- "No" --> E["Drop packet and warn"]
    D -- "Yes" --> F["Queue profile id plus packet"]
    F --> G["FidoService calls ctaphid.handle_report"]
    G --> H{"CTAPHID action"}
    H -- "None" --> A
    H -- "Send or Wink" --> I["Send reply packets to FIDO_RESPONSE"]
    H -- "Cancel" --> J["ctaphid.abort(cid); pending CTAP still finishes"]
    H -- "Process CBOR" --> K["CTAP command dispatch"]
    K --> I
    I --> L["GATT loop receives response"]
    L --> M{"Profile matches active connection?"}
    M -- "No" --> L
    M -- "Yes" --> N["Notify FIDO Status 0xF1DA"]
    N --> A
    O["BLE disconnect"] --> P["Clear pending presence and FIDO_REQUEST"]
```

### User presence

```mermaid
flowchart TD
    A["Keyboard action dispatcher"] --> B{"Action::User(31)?"}
    B -- "No" --> Z["Ignore"]
    B -- "Yes" --> C{"Physical Key event?"}
    C -- "No" --> Z
    C -- "Press" --> D{"Position already held?"}
    D -- "Yes" --> Z
    D -- "No" --> E["Add position to HELD_KEYS"]
    E --> F{"Two distinct positions held?"}
    F -- "No" --> G["Continue waiting"]
    F -- "Yes" --> H["Clear HELD_KEYS"]
    H --> I["Queue one presence event"]
    C -- "Release" --> J["Remove position from HELD_KEYS"]
    K["Presence-gated command starts"] --> L["Clear stale presence event"]
```

### CTAP command dispatch

```mermaid
flowchart TD
    A["CTAPHID Process action"] --> B["Copy payload into CTAP request Bytes"]
    B --> C{"Command byte requires presence?"}
    C -- "No" --> N["Publish FIDO WORKING; build store and authenticator"]
    C -- "Yes" --> D["Publish FIDO PRESENCE; clear stale presence event"]
    D --> E["Start 30s deadline and 1s KEEPALIVE timer"]
    E --> F{"Presence event received?"}
    F -- "Yes" --> N
    F -- "No" --> G{"Deadline reached?"}
    G -- "Yes" --> H["Publish FIDO TIMEOUT; send CTAP UserActionTimeout"]
    G -- "No" --> I{"KEEPALIVE due?"}
    I -- "Yes" --> J["Send KEEPALIVE UP_NEEDED"]
    I -- "No" --> K["Wait up to 100ms"]
    J --> K
    K --> F
    H --> Q["Enqueue CTAPHID error reply"]
    N --> O["Authenticator::process"]
    O --> R["Publish FIDO OK or FIDO FAILED"]
    R --> P["Fragment response with ctaphid.response"]
    P --> Q
```

### Credential registration

```mermaid
flowchart TD
    A["MAKE_CREDENTIAL reaches Authenticator::process"] --> B["ReadyPresence returns UP true, UV false"]
    B --> C["C6Backend::create_key"]
    C --> D["Persist next counter and HMAC it into a 32-byte key handle"]
    D --> E["Derive P-256 scalar from eFuse HMAC and key handle"]
    E --> F["Compute public key and zeroize seed"]
    F --> G["Create credential id and consume sign counter"]
    G --> H["Sign authData plus clientDataHash for packed self attestation"]
    H --> I["Store public credential metadata in flash"]
    I --> J["Return authenticatorMakeCredential response"]
```

### Assertion

```mermaid
flowchart TD
    A["GET_ASSERTION reaches Authenticator::process"] --> B["ReadyPresence returns UP true, UV false"]
    B --> C{"allowList present?"}
    C -- "Yes" --> D["Look up credential ids and require matching RP"]
    C -- "No" --> E["List discoverable credentials for RP"]
    D --> F{"Credentials remain?"}
    E --> F
    F -- "No" --> G["Return NoCredentials"]
    F -- "Yes" --> H["Increment and persist global sign counter"]
    H --> I["Build authenticatorData with counter and UP flag"]
    I --> J["C6Backend::sign re-derives scalar and DER-signs authData plus clientDataHash"]
    J --> K["Zeroize derived scalar"]
    K --> L["Return assertion with id, authData, signature, and counter"]
```

### E-ink status refresh

```mermaid
flowchart TD
    A["Keyboard status event"] --> B["DisplayProcessor coalesces for 1s"]
    B --> C["Weact29Renderer draws BinaryColor framebuffer"]
    C --> D{"Connection signature changed?"}
    D -- "Yes" --> E["Request full refresh"]
    D -- "No" --> F{"Partial refresh budget left?"}
    F -- "No" --> E
    E --> G["Write BW RAM and blank red RAM"]
    F -- "Yes" --> H["Write BW RAM and blank red RAM"]
    G --> I["Update control 0xF7 and activate"]
    H --> J["Update control 0x0C and activate"]
    I --> K["Wait for busy to clear, then sleep"]
    J --> K
```

## Security properties

### Against eFuse key extraction

The key block is written with `HMAC_UP` purpose and, by default, read- and
write-protection. The HMAC peripheral consumes the key internally and returns
only the derived output. Firmware has no register path that returns the eFuse
key bytes.

This raises the bar against ordinary firmware reads and bootloader dumping. It
is not a defense against a determined physical attacker with chip-decapping or
fault-injection capability. Such an attacker could still recover the root key;
treat the eFuse key as a device secret with residual physical risk. Burning a
new key invalidates all existing credentials.

### Against reading keys from RAM

The root key is never copied into RAM. Only derived per-credential scalars are
created in memory during `makeCredential` and `getAssertion`, and those are
zeroized after use. Disclosing a snapshot of flash therefore cannot produce a
signature.

A debugger or malicious code running at the same privilege level can still
observe a derived scalar while it is in use. Production boards should disable
JTAG and use the chip's read-protection features. This is a residual risk, not
something the firmware can eliminate while performing software P-256 signing.

### Against BLE stack memory corruption

FIDO state lives in dedicated static channels and a single CTAP task. CTAPHID
packets are copied into fixed-size buffers before processing, and the
authenticator does not retain pointers into BLE stack memory. A memory-safety
bug in the BLE stack should therefore not directly expose the HMAC key or flash
credential store.

A compromised BLE stack can still deliver attacker-controlled FIDO requests.
User presence is required for registration and assertion, so a host cannot mint
a signature without the two-key combo. Because `clientPin` is not implemented,
an attacker with physical access to the keys can still authorize a request;
this is the main residual risk of the presence-only policy.

## Provisioning

Generate and burn the key on the host before flashing firmware. `BLOCK_KEY0`
corresponds to `KeyId::Key0`; change both together if another block is used.

```sh
head -c 32 /dev/urandom > hmac_key.bin
espefuse --port /dev/ttyUSB0 --chip esp32c6 burn-key BLOCK_KEY0 hmac_key.bin HMAC_UP
```

Do not pass `--no-read-protect`. Burning eFuses is irreversible; review the
`espefuse` confirmation output before typing `BURN`. Store `hmac_key.bin`
offline or delete it after verification. Firmware only needs the key id.

## Build and flash

From the dev shell:

```sh
cd examples/use_rust/esp32c6_ble
cargo check
cargo build --release
espflash flash --monitor target/riscv32imac-unknown-none-elf/release/rmk-esp32c6
```

Nix users can build the same firmware from the repository root:

```sh
nix build .#firmware --extra-experimental-features 'nix-command flakes'
espflash flash --monitor result/firmware/rmk-esp32c6
```

The firmware enables `fido2`, uses the flash sector `0x3e0000..0x3f0000` for
credentials, and maps two keys in the example keymap to the FIDO presence combo.
Change the flash range only if it overlaps RMK's own storage configuration.

## E-ink status display

The fork also supports the WeAct 2.9" black/white/red panel (128x296,
SSD1680/SSD1683 command set). The driver and renderer are behind
`rmk/eink_weact_29`; the ESP32-C6 example exposes an opt-in
`eink_weact_29` feature that is **not** enabled in the default firmware:

```sh
cargo build --release --features eink_weact_29
```

The example skeleton uses these pins; they are free in the example keymap but
may conflict with a real board, so change them in `main.rs` as needed:

| Panel signal | ESP32-C6 GPIO |
| --- | --- |
| SPI SCK | GPIO10 |
| SPI MOSI | GPIO11 |
| CS | GPIO12 |
| DC | GPIO13 |
| RST | GPIO14 |
| BUSY | GPIO15 |

`Weact29Eink` implements RMK's `DisplayDriver` over an async `SpiBus<u8>` and
keeps a binary framebuffer. `Weact29Renderer` shows layer, WPM, battery
level/charging state, the active USB/BLE link, and FIDO2 status. The red plane
is currently kept blank because the renderer uses `BinaryColor`.

```mermaid
flowchart LR
    A["FidoService"] --> B["FidoStatusEvent"]
    B --> C["DisplayProcessor"]
    C --> D["RenderContext.fido_status"]
    D --> E["Weact29Renderer"]
    E --> F["E-paper panel"]
```

The renderer shows `IDLE`, `PRESENCE`, `WORKING`, `OK`, `FAILED`, `TIMEOUT`, or
`CANCELLED`. Completed statuses stay visible until the next FIDO2 event or BLE
disconnect.

`DisplayProcessor` coalesces events with a one-second minimum render interval.
The renderer requests a full refresh when the connection signature changes; the
driver also forces a full refresh after eight partial refreshes to limit
ghosting. Every flush writes both the black and red RAM planes, waits for the
panel's busy line, and puts the panel to sleep. Refresh timing and image quality
still need hardware validation.

## Known limitations

- Presence is requested for the command byte before CTAP options are parsed.
  `MAKE_CREDENTIAL`, `GET_ASSERTION`, `RESET`, and `SELECTION` always require the
  two-key combo, including requests that set `up=false`.
- CTAPHID CANCEL maps to `ctaphid.abort(cid)` and does not interrupt an
  in-progress CTAP operation. KEEPALIVE is sent while waiting for user presence.
- Only one concurrent CTAPHID session is supported; the channel state is shared
  by the BLE profiles.
- The credential store holds at most 16 credentials.
- The e-paper renderer uses `BinaryColor`; the red plane is blank, and partial
  refresh timing and ghosting are not yet hardware-validated.
- The firmware build and release build pass, but hardware validation of
  WebAuthn registration/authentication, split coexistence, e-paper timing,
  eFuse read-protection, and JTAG state is still pending.
