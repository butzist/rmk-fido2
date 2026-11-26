#!/usr/bin/env bash

# Host-side ESP32-C6 provisioning and signed/encrypted image pipeline.
# Every eFuse stage is a dry run until CONFIRM_EFUSE=1 is set explicitly.

set -euo pipefail

die() {
    echo "error: $*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
Usage: ./security/provision.sh <command> [options]

Environment:
  PORT          Serial port (default: /dev/ttyUSB0)
  BOARD         Board identifier used under KEYS_DIR (default: prototype)
  KEYS_DIR      Key and image directory (default: keys/$BOARD)
  IMAGES_DIR    Image directory (default: $KEYS_DIR/images)
  FEATURES      Cargo features for the example (default: jtag_debug)
  CONFIRM_EFUSE Set to 1 to actually burn eFuses; otherwise stages are dry runs
  CONFIRM_FLASH Set to 1 to allow write-flash
  FLASH_CRYPT_CONF  Passed to espsecure when the eFuse value is not 0xf

Commands:
  check                 Print eFuse and security state
  keys                  Generate per-board keys and the JTAG token
  burn-keys             Burn HMAC_UP, Secure Boot digest, flash key, JTAG key
  images                Build, split, secure-pad, sign, and verify images
  flash-signed          Flash plaintext signed bootloader/app and partition table
  dev-mode              Burn SPI_BOOT_CRYPT_CNT=1 (flash encryption development)
  jtag-lock             Burn SOFT_DIS_JTAG=1 for token-gated JTAG
  jtag-hard-lock        Permanently disable pad/USB JTAG; no field debugging
  secure-boot           Burn SECURE_BOOT_EN=1
  revoke-unused-digests Revoke Secure Boot digest slots 1 and 2
  release               Burn SPI_BOOT_CRYPT_CNT=7 and write-protect it
  no-manual-encrypt     Burn DIS_DOWNLOAD_MANUAL_ENCRYPT after release mode
  encrypt               Pre-encrypt signed bootloader and app for this board
  flash-encrypted       Flash pre-encrypted images with esptool --force
  update                images + encrypt + flash-encrypted

The authenticated debug/update profile keeps USB Serial/JTAG and ROM download
enabled. Do not burn DIS_USB_SERIAL_JTAG, DIS_DOWNLOAD_MODE, or
ENABLE_SECURITY_DOWNLOAD for that profile.
EOF
}

example_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
split_script="$example_dir/security/split_esp_image.py"
chip=esp32c6
bootloader_addr=0x0
partition_addr=0x8000
app_addr=0x10000

PORT=${PORT:-/dev/ttyUSB0}
BOARD=${BOARD:-prototype}
KEYS_DIR=${KEYS_DIR:-$example_dir/keys/$BOARD}
IMAGES_DIR=${IMAGES_DIR:-$KEYS_DIR/images}
FEATURES=${FEATURES:-jtag_debug}

need() {
    command -v "$1" >/dev/null 2>&1 || die "missing required tool: $1"
}

require_keys() {
    local name
    for name in fido_hmac.key flash_encryption.key secure_boot_v2.pem jtag_hmac.key jtag_token.txt; do
        [[ -s "$KEYS_DIR/$name" ]] || die "missing $KEYS_DIR/$name; run the keys command first"
    done
}

require_images() {
    local name
    for name in bootloader-signed.bin partition-table.bin app-signed.bin; do
        [[ -s "$IMAGES_DIR/$name" ]] || die "missing $IMAGES_DIR/$name; run the images command first"
    done
}

confirm_efuse() {
    [[ ${CONFIRM_EFUSE:-0} == 1 ]] || die "irreversible eFuse stage; set CONFIRM_EFUSE=1 after reviewing the dry run"
}

confirm_flash() {
    [[ ${CONFIRM_FLASH:-0} == 1 ]] || die "write-flash stage; set CONFIRM_FLASH=1 when the target port is correct"
}

efuse() {
    need espefuse
    espefuse --chip "$chip" --port "$PORT" "$@"
}

flash() {
    need esptool
    esptool --chip "$chip" --port "$PORT" "$@"
}

summary_fields() {
    efuse summary \
        KEY_PURPOSE_0 BLOCK_KEY0 \
        KEY_PURPOSE_1 BLOCK_KEY1 \
        KEY_PURPOSE_2 BLOCK_KEY2 \
        KEY_PURPOSE_3 BLOCK_KEY3 \
        SPI_BOOT_CRYPT_CNT SECURE_BOOT_EN SOFT_DIS_JTAG \
        SECURE_BOOT_KEY_REVOKE1 SECURE_BOOT_KEY_REVOKE2 \
        DIS_PAD_JTAG DIS_USB_JTAG DIS_USB_SERIAL_JTAG \
        DIS_DOWNLOAD_MODE ENABLE_SECURITY_DOWNLOAD DIS_DOWNLOAD_MANUAL_ENCRYPT
}

cmd=${1:-}
[[ $# -eq 0 ]] || shift

case "$cmd" in
    check)
        summary_fields
        flash get-security-info
        ;;

    keys)
        need espsecure
        need python3
        key=
        for key in fido_hmac.key flash_encryption.key secure_boot_v2.pem jtag_hmac.key jtag_token.txt; do
            [[ ! -e "$KEYS_DIR/$key" ]] || die "$KEYS_DIR/$key already exists; choose a fresh KEYS_DIR/BOARD"
        done
        mkdir -p "$KEYS_DIR"
        chmod 700 "$KEYS_DIR"
        umask 077
        espsecure generate-flash-encryption-key "$KEYS_DIR/fido_hmac.key"
        espsecure generate-flash-encryption-key "$KEYS_DIR/jtag_hmac.key"
        espsecure generate-flash-encryption-key "$KEYS_DIR/flash_encryption.key"
        espsecure generate-signing-key --version 2 --scheme rsa3072 "$KEYS_DIR/secure_boot_v2.pem"
        python3 - "$KEYS_DIR/jtag_hmac.key" "$KEYS_DIR/jtag_token.txt" <<'PY'
import hashlib
import hmac
import sys
from pathlib import Path

key = Path(sys.argv[1]).read_bytes()
if len(key) != 32:
    raise SystemExit("JTAG HMAC key must be 32 bytes")
token = hmac.new(key, bytes(32), hashlib.sha256).hexdigest()
Path(sys.argv[2]).write_text(token + "\n")
PY
        chmod 600 "$KEYS_DIR"/*
        cat > "$KEYS_DIR/README.txt" <<EOF
Board: $BOARD
FIDO root key: BLOCK_KEY0 / HMAC_UP (KeyId::Key0)
Secure Boot digest: BLOCK_KEY1 / SECURE_BOOT_DIGEST0
Flash encryption key: BLOCK_KEY2 / XTS_AES_128_KEY (unique per board)
JTAG HMAC key: BLOCK_KEY3 / HMAC_DOWN_JTAG
JTAG token: jtag_token.txt (password; send over USB Serial/JTAG console)
EOF
        echo "Generated keys in $KEYS_DIR"
        ;;

    burn-keys)
        require_keys
        summary_fields
        confirm_efuse
        efuse burn-key BLOCK_KEY0 "$KEYS_DIR/fido_hmac.key" HMAC_UP
        efuse burn-key-digest BLOCK_KEY1 "$KEYS_DIR/secure_boot_v2.pem" SECURE_BOOT_DIGEST0
        efuse burn-key BLOCK_KEY2 "$KEYS_DIR/flash_encryption.key" XTS_AES_128_KEY
        efuse burn-key BLOCK_KEY3 "$KEYS_DIR/jtag_hmac.key" HMAC_DOWN_JTAG
        summary_fields
        ;;

    images)
        need cargo
        need espsecure
        need python3
        mkdir -p "$IMAGES_DIR"
        espflash_args=(save-image --chip "$chip" --release --merge)
        if [[ -n "$FEATURES" ]]; then
            espflash_args+=(--features "$FEATURES")
        fi
        (
            cd "$example_dir"
            cargo espflash "${espflash_args[@]}" "$IMAGES_DIR/merged.bin"
        )
        python3 "$split_script" "$IMAGES_DIR/merged.bin" "$IMAGES_DIR"
        espsecure sign-data --version 2 \
            --keyfile "$KEYS_DIR/secure_boot_v2.pem" \
            --output "$IMAGES_DIR/bootloader-signed.bin" \
            "$IMAGES_DIR/bootloader.bin"
        espsecure sign-data --version 2 \
            --keyfile "$KEYS_DIR/secure_boot_v2.pem" \
            --output "$IMAGES_DIR/app-signed.bin" \
            "$IMAGES_DIR/app.bin"
        espsecure verify-signature --version 2 \
            --keyfile "$KEYS_DIR/secure_boot_v2.pem" \
            "$IMAGES_DIR/bootloader-signed.bin"
        espsecure verify-signature --version 2 \
            --keyfile "$KEYS_DIR/secure_boot_v2.pem" \
            "$IMAGES_DIR/app-signed.bin"
        espsecure signature-info-v2 "$IMAGES_DIR/bootloader-signed.bin"
        espsecure signature-info-v2 "$IMAGES_DIR/app-signed.bin"
        ;;

    flash-signed)
        require_images
        confirm_flash
        flash write-flash \
            "$bootloader_addr" "$IMAGES_DIR/bootloader-signed.bin" \
            "$partition_addr" "$IMAGES_DIR/partition-table.bin" \
            "$app_addr" "$IMAGES_DIR/app-signed.bin"
        ;;

    dev-mode)
        summary_fields
        confirm_efuse
        efuse burn-efuse SPI_BOOT_CRYPT_CNT 1
        summary_fields
        ;;

    jtag-lock)
        summary_fields
        confirm_efuse
        efuse burn-efuse SOFT_DIS_JTAG 1
        summary_fields
        ;;

    jtag-hard-lock)
        summary_fields
        confirm_efuse
        efuse burn-efuse DIS_PAD_JTAG 1 DIS_USB_JTAG 1
        summary_fields
        ;;

    secure-boot)
        summary_fields
        confirm_efuse
        efuse burn-efuse SECURE_BOOT_EN 1
        summary_fields
        ;;

    revoke-unused-digests)
        summary_fields
        confirm_efuse
        efuse burn-efuse SECURE_BOOT_KEY_REVOKE1 1 SECURE_BOOT_KEY_REVOKE2 1
        summary_fields
        ;;

    release)
        summary_fields
        confirm_efuse
        efuse burn-efuse SPI_BOOT_CRYPT_CNT 7
        efuse write-protect-efuse SPI_BOOT_CRYPT_CNT
        summary_fields
        ;;

    no-manual-encrypt)
        summary_fields
        confirm_efuse
        efuse burn-efuse DIS_DOWNLOAD_MANUAL_ENCRYPT 1
        summary_fields
        ;;

    encrypt)
        require_keys
        require_images
        crypt_conf_args=()
        if [[ -n ${FLASH_CRYPT_CONF:-} ]]; then
            crypt_conf_args+=(--flash-crypt-conf "$FLASH_CRYPT_CONF")
        fi
        espsecure encrypt-flash-data \
            --keyfile "$KEYS_DIR/flash_encryption.key" \
            --address "$bootloader_addr" \
            --output "$IMAGES_DIR/bootloader-signed-enc.bin" \
            "${crypt_conf_args[@]}" \
            "$IMAGES_DIR/bootloader-signed.bin"
        espsecure encrypt-flash-data \
            --keyfile "$KEYS_DIR/flash_encryption.key" \
            --address "$app_addr" \
            --output "$IMAGES_DIR/app-signed-enc.bin" \
            "${crypt_conf_args[@]}" \
            "$IMAGES_DIR/app-signed.bin"
        ;;

    flash-encrypted)
        require_images
        [[ -s "$IMAGES_DIR/bootloader-signed-enc.bin" && -s "$IMAGES_DIR/app-signed-enc.bin" ]] ||
            die "missing encrypted images; run the encrypt command first"
        confirm_flash
        # --force bypasses esptool's plaintext warning; these files are ciphertext.
        flash write-flash --force \
            "$bootloader_addr" "$IMAGES_DIR/bootloader-signed-enc.bin" \
            "$partition_addr" "$IMAGES_DIR/partition-table.bin" \
            "$app_addr" "$IMAGES_DIR/app-signed-enc.bin"
        ;;

    update)
        bash "$0" images
        bash "$0" encrypt
        bash "$0" flash-encrypted
        ;;

    *)
        usage
        [[ -z "$cmd" ]] || die "unknown command: $cmd"
        ;;
esac
