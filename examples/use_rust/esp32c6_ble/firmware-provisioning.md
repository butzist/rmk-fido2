# Firmware signing and flash encryption runbook

This is the ordered host-side provisioning procedure for the ESP32-C6 FIDO2
example. It applies to the authenticated USB debug/update profile: signed
firmware, encrypted flash, soft-disabled JTAG with a separate HMAC token, and
pre-encrypted serial updates. For a board that never needs field debugging, see
[Hard lockout](#hard-lockout-alternative).

eFuses control all three security states:

- `SPI_BOOT_CRYPT_CNT` controls flash encryption. An odd bit count enables it.
  `1` is development mode; `7` plus write protection is release mode.
- `SECURE_BOOT_EN` plus a public-key digest in a `SECURE_BOOT_DIGESTn` key block
  enables Secure Boot V2.
- `SOFT_DIS_JTAG` soft-disables JTAG. An odd value disables it; the
  `HMAC_DOWN_JTAG` token can temporarily re-enable it.

All eFuse operations are irreversible. Use a disposable board first, keep stable
power, and read the `espefuse` confirmation output before typing `BURN`. The
scripts print a dry-run summary and refuse to burn until `CONFIRM_EFUSE=1` is
set. `espefuse` still asks for its own confirmation.

## Prerequisites

Install `just`, `cargo espflash`, `esptool`, `espefuse`, `espsecure`, and
`python3`, and run from the `nix develop` shell. Commands below assume this
example directory and a board at `/dev/ttyACM0`:

```sh
export PORT=/dev/ttyACM0
export BOARD=board-001
export FEATURES=jtag_debug
just security-runbook
just --list
```

`BOARD` selects a separate key directory under `keys/$BOARD`. Never reuse the
flash-encryption key between boards; `espsecure encrypt-flash-data` binds the
ciphertext to both the key and the flash address.

## Key blocks

| Block | Purpose | File | Notes |
| --- | --- | --- | --- |
| `BLOCK_KEY0` | `HMAC_UP` | `fido_hmac.key` | Matches `KeyId::Key0` in the firmware |
| `BLOCK_KEY1` | `SECURE_BOOT_DIGEST0` | `secure_boot_v2.pem` | Public digest stays readable |
| `BLOCK_KEY2` | `XTS_AES_128_KEY` | `flash_encryption.key` | Read-protected; unique per board |
| `BLOCK_KEY3` | `HMAC_DOWN_JTAG` | `jtag_hmac.key` | Read-protected; not the FIDO key |

`jtag_token.txt` is `HMAC-SHA256(jtag_hmac.key, 32 zero bytes)`. Treat it as a
password.

## 1. Check the board

```sh
just security-check
```

Confirm the key purposes are still `USER`, `SPI_BOOT_CRYPT_CNT` is disabled,
`SOFT_DIS_JTAG` is unset, and no hard-download or USB-disable fuses are burned.
For this profile, keep `DIS_USB_SERIAL_JTAG`, `DIS_USB_JTAG`, `DIS_PAD_JTAG`,
`DIS_DOWNLOAD_MODE`, and `ENABLE_SECURITY_DOWNLOAD` unset.

## 2. Generate keys

```sh
just security-keys
```

The script refuses to overwrite an existing key directory. `keys/` is
gitignored; keep the generated directory offline. `flash_encryption.key` is
required for every later release update.

## 3. Burn key blocks

```sh
CONFIRM_EFUSE=1 just security-burn-keys
```

The `HMAC_UP`, flash-encryption, and JTAG keys are read- and write-protected by
default. The Secure Boot digest is readable and write-protected. Stop if the
summary shows a different purpose, an already-used block, or an unprotected
HMAC/flash key. Do not use `--force-write-always`.

## 4. Build and sign images

```sh
just security-images
```

This builds the ESP32-C6 example with `FEATURES`, then:

1. splits `espflash`'s merged image into bootloader, partition table, and app;
2. secures-pads the app to 64 KiB;
3. signs the bootloader and app with `espsecure sign-data --version 2`;
4. verifies both signatures with `espsecure verify-signature`.

Inspect `keys/$BOARD/images/layout.txt`. With the current partition table the
bootloader is at `0x0`, the partition table at `0x8000`, and the app at
`0x10000`. The partition table is not signed or encrypted.

For the hard-lockout profile, build without the console:

```sh
FEATURES= just security-images
```

## 5. Flash and test signed plaintext images

```sh
CONFIRM_FLASH=1 just security-flash-signed
```

The images are signed but still plaintext. Boot the board, check the console,
and register a test WebAuthn credential. Do not continue if the FIDO key or
credential store does not work.

## 6. Enable flash encryption development mode

```sh
CONFIRM_EFUSE=1 just security-dev-mode
just security-check
```

`SPI_BOOT_CRYPT_CNT=1` enables encryption in development mode. On the next boot
the bootloader encrypts the bootloader, app, and app-partition contents in
place. Re-test FIDO after that boot. Plaintext updates still work in this mode;
the board is not locked down yet.

## 7. Lock JTAG

For the authenticated debug/update profile:

```sh
CONFIRM_EFUSE=1 just security-jtag-lock
just security-check
```

Build with the console enabled and test the token over USB Serial/JTAG:

```sh
cargo espflash flash --release --features jtag_debug --monitor
```

In the monitor, paste the contents of `keys/$BOARD/jtag_token.txt` as:

```text
enable_jtag <64 hex chars>
disable_jtag
```

A successful ROM response does not prove JTAG is enabled; confirm with a
debugger. Use hardware breakpoints on signed firmware. `SOFT_DIS_JTAG` is a
counter: once `1` is burned, later re-disable steps are `3` and `7`, not back to
`1`.

## 8. Enable Secure Boot V2

```sh
CONFIRM_EFUSE=1 just security-secure-boot
just security-check
```

Reboot and confirm that signed images boot. Only after that, consider revoking
unused digest slots:

```sh
CONFIRM_EFUSE=1 just security-revoke-unused-digests
```

Do not revoke slots if you still need keys 1 or 2. All read-protected keys must
already be burned before this stage: enabling Secure Boot blocks further
read-protection changes.

## 9. Switch to flash encryption release mode

```sh
CONFIRM_EFUSE=1 just security-release
just security-check
```

This burns `SPI_BOOT_CRYPT_CNT=7` and write-protects it. Plaintext serial
updates no longer produce a bootable image. Keep the ROM download path available
and archive the per-board `flash_encryption.key`.

If you no longer need ROM-assisted encrypt/decrypt during download, also burn:

```sh
CONFIRM_EFUSE=1 just security-no-manual-encrypt
```

Pre-encrypted serial updates still work; plaintext updates do not.

## 10. Update encrypted firmware

```sh
CONFIRM_FLASH=1 just security-update
```

The update recipe rebuilds, signs, pre-encrypts, and flashes:

- bootloader ciphertext encrypted for `0x0`;
- partition table plaintext at `0x8000`;
- app ciphertext encrypted for `0x10000`.

`flash-encrypted` passes `esptool --force` only because those files are
ciphertext. Never use that flag with plaintext. If the board uses a non-default
`FLASH_CRYPT_CONFIG`, set `FLASH_CRYPT_CONF` before `security-update`.

There is no OTA path. Release-mode serial updates require the matching
per-device key and address. Secure Boot authenticates the images, not the person
holding the cable; flash writes can still be used for denial of service.

## Hard lockout alternative

After stages 1–3, use this only when field debugging and serial updates are not
needed:

```sh
FEATURES= just security-images
CONFIRM_FLASH=1 just security-flash-signed
CONFIRM_EFUSE=1 just security-dev-mode
CONFIRM_EFUSE=1 just security-jtag-hard-lock
CONFIRM_EFUSE=1 just security-secure-boot
CONFIRM_EFUSE=1 just security-release
```

`security-jtag-hard-lock` burns `DIS_PAD_JTAG` and `DIS_USB_JTAG`. Do not burn
`DIS_USB_SERIAL_JTAG` while USB is the update port. Do not burn
`DIS_DOWNLOAD_MODE` or `ENABLE_SECURITY_DOWNLOAD` until no more flashing is
needed; this firmware has no OTA path.

## Final record

For each board, archive:

- MAC address and `BOARD` identifier;
- signed image digests from `espsecure signature-info-v2`;
- `espefuse summary --format json --file efuse-after.json` output;
- the offline key directory, especially `flash_encryption.key`.

The eFuse summary contains no raw bytes for read-protected blocks.
