#!/usr/bin/env python3
"""Split espflash's merged ESP32-C6 image into signable images."""

from __future__ import annotations

import argparse
import struct
from pathlib import Path

BOOTLOADER_OFFSET = 0x0
PARTITION_TABLE_OFFSET = 0x8000
PARTITION_TABLE_SIZE = 0x1000
APP_SECURE_PAD = 0x10000
SIGNATURE_BLOCK_SIZE = 0x1000
ESP_IMAGE_MAGIC = 0xE9
PARTITION_MAGIC = b"\xaa\x50"


def image_length(data: bytes) -> int:
    """Return the byte length of one ESP-IDF application image."""
    if len(data) < 24 or data[0] != ESP_IMAGE_MAGIC:
        raise ValueError("missing ESP-IDF image magic")

    segments = data[1]
    hash_appended = data[23]
    offset = 24

    for _ in range(segments):
        if offset + 8 > len(data):
            raise ValueError("truncated segment header")
        _, length = struct.unpack_from("<II", data, offset)
        offset += 8 + length
        if offset > len(data):
            raise ValueError("truncated segment payload")

    offset += 1
    offset += (-offset) % 16
    if hash_appended:
        offset += 32
    if offset > len(data):
        raise ValueError("truncated image checksum or digest")
    return offset


def factory_partition(data: bytes) -> tuple[int, int]:
    """Return the factory app offset and size from a partition table image."""
    table = data[PARTITION_TABLE_OFFSET : PARTITION_TABLE_OFFSET + PARTITION_TABLE_SIZE]
    offset = 0

    while offset + 32 <= len(table) and table[offset : offset + 2] == PARTITION_MAGIC:
        entry = table[offset : offset + 32]
        if entry[2] == 0 and entry[3] == 0:
            app_offset, app_size = struct.unpack_from("<II", entry, 4)
            return app_offset, app_size
        offset += 32

    raise ValueError("factory app partition not found")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("merged_image", type=Path)
    parser.add_argument("output_dir", type=Path)
    args = parser.parse_args()

    merged = args.merged_image.read_bytes()
    bootloader_length = image_length(merged[BOOTLOADER_OFFSET:])
    app_offset, app_size = factory_partition(merged)
    app_length = image_length(merged[app_offset:])

    if bootloader_length + SIGNATURE_BLOCK_SIZE > PARTITION_TABLE_OFFSET:
        raise ValueError("signed bootloader does not fit before the partition table")

    bootloader = merged[BOOTLOADER_OFFSET : BOOTLOADER_OFFSET + bootloader_length]
    partition_table = merged[
        PARTITION_TABLE_OFFSET : PARTITION_TABLE_OFFSET + PARTITION_TABLE_SIZE
    ]
    app = merged[app_offset : app_offset + app_length]
    app_padded = app + b"\xff" * ((-len(app)) % APP_SECURE_PAD)

    if len(app_padded) + SIGNATURE_BLOCK_SIZE > app_size:
        raise ValueError("secure-padded signed app does not fit in the factory partition")

    args.output_dir.mkdir(parents=True, exist_ok=True)
    (args.output_dir / "bootloader.bin").write_bytes(bootloader)
    (args.output_dir / "partition-table.bin").write_bytes(partition_table)
    (args.output_dir / "app.bin").write_bytes(app_padded)
    (args.output_dir / "layout.txt").write_text(
        f"bootloader={BOOTLOADER_OFFSET:#x} len={bootloader_length:#x}\n"
        f"partition_table={PARTITION_TABLE_OFFSET:#x} len={len(partition_table):#x}\n"
        f"app={app_offset:#x} unsigned_len={app_length:#x} "
        f"secure_padded_len={len(app_padded):#x}\n"
    )


if __name__ == "__main__":
    main()
