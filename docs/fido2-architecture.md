# FIDO2 architecture and security notes

This fork adds optional FIDO2/WebAuthn support to RMK firmware on the ESP32-C6.
It is not part of upstream RMK. The implementation uses the standard FIDO GATT
service over BLE and runs only on the master half of a split keyboard. For the
ordered production signing, encryption, and eFuse runbook, see
[Firmware signing and flash encryption](../examples/use_rust/esp32c6_ble/firmware-provisioning.md).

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
    A["Generate a unique 32-byte key on a secure host"] --> B["espefuse summary: confirm a free BLOCK_KEYn"]
    B --> C["burn-key BLOCK_KEYn key.bin HMAC_UP"]
    C --> D["Review output; verify purpose and read/write protection"]
    D -- "Wrong or unprotected" --> X["Stop: do not deploy this key"]
    D -- "OK" --> E["Set matching KeyId::Keyn in firmware"]
    E --> F["Flash firmware and verify FIDO registration"]
    F --> G["Archive key offline or delete it"]
    G --> H{"Production board?"}
    H -- "No" --> I["Development-only board"]
    H -- "Yes, no field debug" --> J["Follow firmware-provisioning.md hard lockout stages"]
    H -- "Yes, keep USB debug/update" --> L["Burn separate HMAC_DOWN_JTAG key; set SOFT_DIS_JTAG 1; keep USB/download fuses unset"]
    L --> M["Follow runbook: dev mode, token test, Secure Boot, release mode"]
    M --> N["Pre-encrypt each update with the board key; unlock JTAG only with the token"]
    J --> K["Verify signed boot and final eFuse summary"]
    N --> K
```

### Authenticated JTAG re-enable

```mermaid
flowchart TD
    A["Build example with jtag_debug"] --> B["Open USB Serial/JTAG with espflash monitor or a terminal"]
    B --> C["Send enable_jtag with 64 hex characters"]
    C --> D{"Valid token and JTAG not hard-disabled?"}
    D -- "No" --> X["Firmware rejects command"]
    D -- "Yes" --> E["ROM HMAC/JTAG enable sequence using BLOCK_KEY3"]
    E --> F["Firmware disables the HMAC block"]
    F --> G["Check debugger; response does not prove JTAG is on"]
    G --> H["Debug signed firmware with hardware breakpoints"]
    H --> I["Send disable_jtag or reset"]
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
    F --> G["FidoService selects server for profile id"]
    G --> H{"CTAPHID action"}
    H -- "None" --> A
    H -- "Send or Wink" --> I["Send reply packets to FIDO_RESPONSE"]
    H -- "Cancel" --> J["abort idle channel; during presence wait, answer KEEPALIVE_CANCEL"]
    H -- "Process CBOR" --> K["CTAP command dispatch"]
    K --> I
    I --> L["GATT loop receives response"]
    L --> M{"Profile matches active connection?"}
    M -- "No" --> L
    M -- "Yes" --> N["Notify FIDO Status 0xF1DA"]
    N --> A
    O["BLE disconnect"] --> P["Clear pending presence and FIDO_REQUEST"]
    P --> Q["Reset only that profile's CTAPHID server"]
```

Each BLE profile has its own CTAPHID server. A disconnect resets only that
profile's server; other profiles keep their channel state.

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
    B --> S{"silent_auth enabled, GET_ASSERTION, up=false, allowList present?"}
    S -- "Yes" --> N["Publish FIDO WORKING; build store and authenticator"]
    S -- "No" --> C{"Command byte requires presence?"}
    C -- "No" --> N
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
    K -. "CANCEL for cid" .-> X["Publish FIDO CANCELLED; send KEEPALIVE_CANCEL"]
    H --> Q["Enqueue CTAPHID error reply"]
    N --> O["AsyncAuthenticator::process"]
    O --> R["Publish FIDO OK or FIDO FAILED"]
    R --> P["Fragment response with ctaphid.response"]
    P --> Q
```

Firmware runs `AsyncAuthenticator` so credential-store and HMAC waits yield to
the executor. The synchronous authenticator path remains for host tests.

### Credential registration

```mermaid
flowchart TD
    A["MAKE_CREDENTIAL reaches AsyncAuthenticator::process"] --> B["ReadyPresence returns UP true, UV false"]
    B --> C["AsyncC6Backend::create_key"]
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
    A["GET_ASSERTION reaches AsyncAuthenticator::process"] --> B["ReadyPresence returns UP true, UV false"]
    B --> C{"allowList present?"}
    C -- "Yes" --> D["Look up credential ids and require matching RP"]
    C -- "No" --> E["List discoverable credentials for RP"]
    D --> F{"Credentials remain?"}
    E --> F
    F -- "No" --> G["Return NoCredentials"]
    F -- "Yes" --> H["Increment and persist global sign counter"]
    H --> I["Build authenticatorData with counter and UP flag"]
    I --> J["AsyncC6Backend::sign re-derives scalar and DER-signs authData plus clientDataHash"]
    J --> K["Zeroize derived scalar"]
    K --> L["Return assertion with id, authData, signature, and counter"]
```

### E-ink status refresh

```mermaid
flowchart TD
    A["Keyboard status event"] --> B["DisplayProcessor coalesces for 1s"]
    B --> C["Weact154Renderer draws Weact154Color framebuffer"]
    C --> D["Pack two bits per pixel"]
    D --> E["Reset and reinitialize the JD79660 controller"]
    E --> F["Write the full frame"]
    F --> G["Trigger a full refresh"]
    G --> H["Wait for busy to clear, then sleep"]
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
observe a derived scalar while it is in use. Production boards should follow the
[debug interface lockout](#debug-interface-lockout) below. This is a residual
risk, not something the firmware can eliminate while performing software P-256
signing.

### Against BLE stack memory corruption

FIDO state lives in dedicated static channels and a single CTAP task. CTAPHID
packets are copied into fixed-size buffers before processing, and the
authenticator does not retain pointers into BLE stack memory. A memory-safety
bug in the BLE stack should therefore not directly expose the HMAC key or flash
credential store.

A compromised BLE stack can still deliver attacker-controlled FIDO requests.
By default, user presence is required for registration and assertion, so a host
cannot mint a signature without the two-key combo. Building with `silent_auth`
allows `up=false` assertions that name a credential in the request's allow list;
this lets a host mint those assertions without a new key press. Because
`clientPin` is not implemented, an attacker with physical access to the keys can
still authorize a request; that is the residual risk of the presence-only
policy.

## Provisioning

All key provisioning happens on a host before flashing firmware. Firmware never
burns eFuses. The file generated below is the HMAC root key, not a P-256 private
key; per-credential scalars are derived from it inside the chip.

### Generate the root key

Use a fresh 256-bit key for every board. Reusing a key across boards means a
credential ID from one board can be recognized by another.

```sh
PORT=/dev/ttyUSB0
KEY=fido_hmac_key.bin
openssl rand -out "$KEY" 32
chmod 600 "$KEY"
```

Generate the key on a trusted machine with a good entropy source. Do not add it
to the repository, CI artifacts, or firmware images.

### Check the target key block

`BLOCK_KEY0` maps to `KeyId::Key0`, `BLOCK_KEY1` to `KeyId::Key1`, and so on.
The example firmware uses `KeyId::Key0`; change `FidoService::new(...)` in the
board source if you choose another block.

```sh
espefuse --port "$PORT" --chip esp32c6 summary --file efuse-before.json
espefuse --port "$PORT" --chip esp32c6 summary KEY_PURPOSE_0 BLOCK_KEY0
```

Choose a block whose purpose is still `USER`, whose data is still zero, and
whose read/write protection bits are unset. Stop if `KEY_PURPOSE_0` is already
`HMAC_UP` with unknown key material, or if another purpose owns the block. Do
not use `--force-write-always`.

### Burn and verify

```sh
espefuse --port "$PORT" --chip esp32c6 burn-key BLOCK_KEY0 "$KEY" HMAC_UP
espefuse --port "$PORT" --chip esp32c6 summary KEY_PURPOSE_0 BLOCK_KEY0
```

`espefuse` sets the purpose to `HMAC_UP`, write-protects the key and purpose,
and read-protects the key block by default. Do not pass `--no-read-protect` or
`--no-write-protect`. Verify that the summary shows `KEY_PURPOSE_0 = HMAC_UP`
and that `BLOCK_KEY0` is read-protected (`??` instead of key bytes). Review the
full confirmation output before typing `BURN`; the operation is irreversible.

If `RD_DIS` is already write-protected, the tool cannot read-protect this key.
Stop and reprovision with a fresh board; do not deploy a readable root key.

After flashing, register a test credential. A `KeyPurposeMismatch` error means
the firmware `KeyId` and burned block do not match.

### Store or retire the key file

Archive the key offline if you need to preserve existing credentials across a
board reflash. Otherwise delete it after verification. A replacement key cannot
restore credentials created with the old key.

## Firmware signing and flash encryption

The FIDO HMAC key does not require signed firmware. Unsigned development builds
can use it as-is.

For a production authenticator, enable Secure Boot V2 and flash encryption. They
protect different things:

- Secure Boot V2 prevents replacement firmware from using the eFuse HMAC key to
  mint signatures.
- Flash encryption prevents reading and tampering with the credential store.
  It does not expose or protect the HMAC root key; that key is already inside a
  read-protected eFuse block.

Generate a separate Secure Boot signing key. Never reuse the FIDO HMAC key as a
firmware signing key.

```sh
espsecure generate-signing-key --version 2 --scheme rsa3072 secure_boot_signing_key.pem
espsecure digest-sbv2-public-key --keyfile secure_boot_signing_key.pem --output secure_boot_digest.bin
espefuse --port "$PORT" --chip esp32c6 burn-key BLOCK_KEY1 secure_boot_digest.bin SECURE_BOOT_DIGEST0
```

Secure Boot digest blocks must remain readable by design; do not read-protect
them. Burn the FIDO HMAC key and any flash encryption key before write-protecting
`RD_DIS`, because that prevents any later read protection. See Espressif's
[security feature workflows](https://docs.espressif.com/projects/esp-idf/en/stable/esp32c6/security/security-features-enablement-workflows.html)
for the full sequence.

For flash encryption, use another free key block and a unique key per device:

```sh
espsecure generate-flash-encryption-key flash_encryption_key.bin
espefuse --port "$PORT" --chip esp32c6 burn-key BLOCK_KEY2 flash_encryption_key.bin XTS_AES_128_KEY
espefuse --port "$PORT" --chip esp32c6 burn-efuse SPI_BOOT_CRYPT_CNT 7
```

`SPI_BOOT_CRYPT_CNT 7` selects release mode. Use `1` only for a development
board that you may still want to revert. Erase the flash before enabling
encryption on a fresh board.

`examples/use_rust/esp32c6_ble/security/provision.sh` and the example's
`just security-*` recipes automate the host-side pipeline. They build a merged
image, split it into bootloader, partition table, and app, secure-pad the app to
64 KiB, sign both executable images with `espsecure sign-data --version 2`, and
verify the signatures before flashing. The ordered procedure is in
[Firmware signing and flash
encryption](../examples/use_rust/esp32c6_ble/firmware-provisioning.md). The
[external signing workflow](https://docs.espressif.com/projects/esp-idf/en/stable/esp32c6/security/security-features-enablement-workflows.html#enable-secure-boot-v2-externally)
explains why the partition table stays unsigned and why the digest must be
burned before `SECURE_BOOT_EN`.

### Keep USB updates available

Secure Boot authenticates code, not the person holding the USB cable. Leaving
USB Serial/JTAG and ROM download enabled lets anyone write flash, but only images
signed with the eFuse digest will boot. Flash encryption keeps the boot image and
credential store unreadable. If you need to authenticate the updater as a person,
that requires an application-level signed update channel; the ROM download path
has no such handshake.

Do not burn `ENABLE_SECURITY_DOWNLOAD` or `DIS_DOWNLOAD_MODE` on an
update-capable board, and do not burn `DIS_USB_SERIAL_JTAG` if USB is the update
port. Secure Boot and flash encryption disable the ROM USB-OTG CDC/DFU stack;
the separate USB Serial/JTAG controller is the port to keep. In flash-encryption
release mode, serial updates need pre-encrypted images made with the per-device
key, or an OTA path that writes encrypted data on the device. This repository has
no OTA path yet.

## Debug interface lockout

JTAG cannot read the eFuse HMAC key directly, but it can observe derived P-256
scalars in RAM and replace the firmware that uses the key. Choose one of the two
production profiles below before write-protecting security configuration; eFuse
bits are irreversible.

### Hard lockout (no field debug)

Use this profile when the board must never be debugged again. Burn these only
after signed firmware has been verified:

```sh
espefuse --port "$PORT" --chip esp32c6 burn-efuse \
    DIS_PAD_JTAG 1 \
    DIS_USB_JTAG 1 \
    SOFT_DIS_JTAG 1 \
    DIS_DIRECT_BOOT 1 \
    DIS_DOWNLOAD_ICACHE 1
```

`DIS_PAD_JTAG` permanently disables JTAG on the physical pins. `DIS_USB_JTAG`
disables the USB-to-JTAG switch, while `DIS_USB_SERIAL_JTAG` disables the USB
Serial/JTAG peripheral entirely; leave the latter unset until USB flashing and
logging are no longer needed. `SOFT_DIS_JTAG` is ineffective once JTAG is hard
disabled.

With flash encryption enabled, also burn `DIS_DOWNLOAD_MANUAL_ENCRYPT`. At the
very end, `ENABLE_SECURITY_DOWNLOAD` switches to the restricted ROM download
mode and `DIS_DOWNLOAD_MODE` disables ROM download entirely. Do not burn those
until no more eFuse programming or normal flashing is needed; this firmware has
no OTA update path. Write-protect the security configuration only after
reviewing the full `espefuse` output, since one write-protect bit can cover a
group of eFuses.

### Authenticated USB debug/update

Use this profile when signed field updates and token-gated JTAG must remain
possible. The FIDO `HMAC_UP` key cannot re-enable JTAG, and a Secure Boot digest
is not secret, so burn a separate key for this purpose:

```sh
JTAG_KEY=jtag_hmac_key.bin
openssl rand -out "$JTAG_KEY" 32
chmod 600 "$JTAG_KEY"
espefuse --port "$PORT" --chip esp32c6 burn-key BLOCK_KEY3 "$JTAG_KEY" HMAC_DOWN_JTAG
python3 -c 'import hashlib, hmac; print(hmac.new(open("jtag_hmac_key.bin","rb").read(), bytes(32), hashlib.sha256).hexdigest())' > jtag_token.txt
chmod 600 jtag_token.txt
espefuse --port "$PORT" --chip esp32c6 burn-efuse SOFT_DIS_JTAG 1
espefuse --port "$PORT" --chip esp32c6 summary KEY_PURPOSE_3 BLOCK_KEY3 SOFT_DIS_JTAG DIS_PAD_JTAG DIS_USB_JTAG DIS_USB_SERIAL_JTAG DIS_DOWNLOAD_MODE ENABLE_SECURITY_DOWNLOAD
```

`HMAC_DOWN_JTAG` makes the key usable only for JTAG re-enable. The token is
`HMAC-SHA256(key, 32 zero bytes)`; possession of it grants JTAG access until the
next reset or explicit disable, so treat it as a password. Keep `BLOCK_KEY3`
read-protected and do not pass `--no-read-protect`.

Do not burn `DIS_PAD_JTAG`, `DIS_USB_JTAG`, or `DIS_USB_SERIAL_JTAG` in this
profile, and do not burn download-disable fuses (see
[Keep USB updates available](#keep-usb-updates-available)). Do not use an IDF
build option that burns a hard JTAG disable on first boot; verify after first
boot that `DIS_PAD_JTAG` is still unset. Burn
`DIS_DOWNLOAD_MANUAL_ENCRYPT` only when flash-encryption release mode is active
and the per-device key is archived for pre-encrypting updates. Leave
`SOFT_DIS_JTAG` at an odd value. It is a 3-bit counter: odd disables JTAG, even
enables it. Because bits only go from 0 to 1, plan each re-disable step (1, 3,
7) instead of trying to return to an earlier value.

The example firmware implements this flow behind the `jtag_debug` Cargo feature.
Build with `--features jtag_debug`, connect over USB Serial/JTAG, and open the
port with `espflash monitor` (or any terminal that can send input). espflash has
no token-unlock subcommand and does not expose the HMAC/JTAG token flow; the
monitor forwards what you type to the firmware console. Send:

```text
enable_jtag <64 hex chars>
```

Use the token from `jtag_token.txt` without the trailing newline. The firmware
accepts exactly 32 bytes of hex, rejects a hard-disabled JTAG, runs the ROM
enable sequence with `BLOCK_KEY3`, and disables the HMAC block afterwards. It
never echoes or logs the token. A successful ROM status does not prove JTAG is
enabled; check the debugger. JTAG returns to soft-disabled after reset or when
you send `disable_jtag`.

When debugging signed firmware, use hardware breakpoints. OpenOCD software
breakpoints patch flash and invalidate the app signature after reset; start
OpenOCD with `-c 'set ESP_FLASH_SIZE 0'` if software breakpoints must be avoided.

Finish with a per-board record: MAC address, signed image digests, and the
`espefuse summary --format json --file efuse-after.json` output. The summary
contains no raw key bytes for read-protected blocks.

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

These are development flashing commands only. A production board must use the
signed and encrypted image flow in
[Firmware signing and flash encryption](#firmware-signing-and-flash-encryption).

The firmware enables `fido2`, uses the flash sector `0x3e0000..0x3f0000` for
credentials, and maps two keys in the example keymap to the FIDO presence combo.
Change the flash range only if it overlaps RMK's own storage configuration.

## E-ink status display

The fork also supports the WeAct 1.54" black/white/yellow/red panel (200x200,
JD79660AA controller). The driver and renderer are behind
`rmk/eink_weact_154`; the ESP32-C6 example exposes an opt-in
`eink_weact_154` feature that is **not** enabled in the default firmware:

```sh
cargo build --release --features eink_weact_154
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

`Weact154Eink` implements RMK's `DisplayDriver` over an async `SpiBus<u8>` and
packs the quad-color framebuffer at two bits per pixel. Command sequences and
busy handling come from the `epdsi` crate, which drives the JD79660AA
controller. `Weact154Renderer` shows layer, WPM, battery level/charging state,
the active USB/BLE link, and FIDO2 status. Normal fields are black, an
in-progress FIDO2 request is yellow, and failure, timeout, or cancellation text
is red.

```mermaid
flowchart LR
    A["FidoService"] --> B["FidoStatusEvent"]
    B --> C["DisplayProcessor"]
    C --> D["RenderContext.fido_status"]
    D --> E["Weact154Renderer"]
    E --> F["E-paper panel"]
```

The renderer shows `IDLE`, `PRESENCE`, `WORKING`, `OK`, `FAILED`, `TIMEOUT`, or
`CANCELLED`, with `PRESENCE` and `WORKING` in yellow and the last three in red.
Completed statuses stay visible until the next FIDO2 event or BLE disconnect.
Layout mockups: [idle](eink-mockups/status_idle.png),
[detailed BLE state](eink-mockups/status_bt_detail.png),
[FIDO presence](eink-mockups/status_fido_presence.png),
[FIDO failed](eink-mockups/status_fido_failed.png), and
[sleeping](eink-mockups/status_sleeping.png). These are generated layout
mockups, not hardware captures.

### Renderer layout

`Weact154Renderer` draws the layer and WPM in `FONT_6X12`, the selected BLE
profile beside a Bluetooth icon, the FIDO state beside a key icon, and one
compact entry per active or bonded BLE profile (`P1 CONN`, `P2 ADV B`). Held
Shift/Ctrl/Alt/GUI modifiers appear as pills, with active modifiers filled
yellow, and caps/num lock show lock icons.

On split builds the battery area has `L` and `R` columns: `ctx.battery` is the
left/central half and `ctx.peripheral_batteries[0]` is the right half. Non-split
builds show a single full-width `BAT` column. Percentages use `FONT_5X8` labels
and sit above the battery icons so low values do not collide with the bars.
Charging is a yellow bolt. Levels are red at 20% or less, yellow from 21-50%,
and black above 50%.

The bottom row shows `LAYER n` beside a layers icon. `RenderContext` does not
carry the total number of layers, so the renderer cannot show `n/total` without
new event plumbing. Time and pairing requests are excluded for the same reason:
neither is surfaced through `RenderContext` (ADR-040, TODO-040).

`DisplayProcessor` coalesces events with a one-second minimum render interval.
The panel only supports full refresh, so every flush resets and reinitializes
the controller, sends the complete frame, waits for the panel's busy line, and
puts the panel back to sleep. A full refresh takes roughly 20 seconds; refresh
timing and image quality still need hardware validation.

## Known limitations

- Presence is normally requested from the command byte before CTAP options are
  parsed. `MAKE_CREDENTIAL`, `RESET`, and `SELECTION` always require the
  dedicated two-key combo. `GET_ASSERTION` also requires it unless the firmware
  is built with `silent_auth` and the request sets `up=false` with a non-empty
  allow list (ADR-036).
- CTAPHID CANCEL interrupts the presence wait and answers `KeepaliveCancel`.
  `AsyncAuthenticator` yields during store and HMAC work, but a CTAP operation
  already in progress still finishes: dropping its future could interrupt a
  flash write. KEEPALIVE is sent while waiting for user presence.
- Only the selected BLE profile is served. CTAPHID state is isolated per
  profile, but concurrent FIDO sessions from multiple profiles remain
  unsupported.
- The credential store holds at most 16 credentials.
- The e-paper renderer uses `Weact154Color` for black/white/yellow/red output,
  but full-refresh timing and image quality are not yet hardware-validated.
- The firmware build and release build pass, but hardware validation of
  WebAuthn registration/authentication, split coexistence, e-paper timing,
  eFuse read-protection, and JTAG state is still pending.
