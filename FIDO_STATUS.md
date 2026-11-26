# Work state — RMK FIDO2 fork

This file is a tracked snapshot of the working scratchpad at
`target/fido2-status.md`. It is included for context in the published fork;
tracked security and design docs remain in `docs/`.

Updated: 2026-11-26

## Instructions for the next session

Read this file first, before editing any code. It is the source of truth for
progress, decisions, priorities, and known debt in this fork. When you finish a
unit of work:

1. Mark the matching TODO done and record the commit/change that closed it.
2. Add a new numbered ADR for every new accepted or rejected decision.
3. Add a numbered TECHDEBT item when you take a deliberate shortcut.
4. Update the Mermaid workflow diagrams in `docs/fido2-architecture.md` whenever
   a workflow changes. Keep them consistent with the ADRs, TODOs, TECHDEBT, and
   status below.
5. Keep the "Status" summary current: build/compile state, documentation state,
   and which hardware validation is still pending.
6. Update "Current focus" and "Next command" at the bottom.
7. Keep this file inside `target/`; it must remain gitignored.

## Build and test

The dev shell comes from `flake.nix`; after changing it, reload with `direnv
reload` or leave and re-enter `nix develop`.

```sh
# Firmware check/build (from repo root; the example config sets the target).
# Checking rmk/Cargo.toml alone does not activate esp-hal's chip feature,
# so always check the ESP32-C6 example instead.
cargo check --manifest-path examples/use_rust/esp32c6_ble/Cargo.toml \
  --target riscv32imac-unknown-none-elf
cargo build --release --manifest-path examples/use_rust/esp32c6_ble/Cargo.toml \
  --target riscv32imac-unknown-none-elf

# Opt-in e-paper wiring
cargo check --manifest-path examples/use_rust/esp32c6_ble/Cargo.toml \
  --target riscv32imac-unknown-none-elf --features eink_weact_29
cargo build --release --manifest-path examples/use_rust/esp32c6_ble/Cargo.toml \
  --target riscv32imac-unknown-none-elf --features eink_weact_29

# Nix package
nix build .#firmware --extra-experimental-features 'nix-command flakes'
# output: result/firmware/rmk-esp32c6
```

Tracked documentation: `docs/fido2-architecture.md`, linked from the root
`README.md`. Hardware validation steps are in that document and in TODO-016
through TODO-019 below.

## ADRs

### ADR-001 — Fork base: Accepted

Fork RMK (not ZMK). Rust, ESP32-C6 BLE, split support, and the existing storage
and display abstractions match the target better than ZMK.

### ADR-002 — CTAP2 core: Accepted

Use `se-fido-ctap2` 0.2.0 from `pathscale/se-fido`, pinned at git rev
`10d60fe44183022984cef958f915343bb2b27fce`. Do not implement CTAP2 from
scratch. Add `se-fido-ctaphid` for CTAPHID 64-byte packet framing.

### ADR-003 — Root key: Accepted

Burn a 256-bit HMAC key into a read-protected ESP32-C6 eFuse key block
(`HMAC_UP` purpose). Firmware only selects the key id; it never reads or stores
the root key.

### ADR-004 — Per-credential keys: Accepted

Derive per-credential P-256 private scalars as
`HMAC(root_key, "rmk-fido2/p256/v1" || key_handle || counter)`. Reject invalid
scalars and retry with the next counter. The derived scalar exists transiently
and is zeroized after signing.

### ADR-005 — Signer: Accepted

Use the `p256` crate for ECDSA P-256/SHA-256 signing. esp-hal 1.2.2 ECC exposes
point arithmetic but no complete ECDSA sign primitive; software signing is
correct and testable. HMAC key derivation still uses C6 hardware.

### ADR-006 — Provisioning: Accepted

The host burns the eFuse with `espefuse` before flashing. No key-burning code
ships in firmware.

### ADR-007 — User presence: Accepted

Dedicated two-key combo. Reserve `Action::User(31)` on two physical keys;
simultaneous presses satisfy user presence. No `clientPin` in the first release.

### ADR-008 — Topology: Accepted

FIDO2 runs only on the master. Split peripherals keep the stock RMK
master/slave link and expose no FIDO GATT service.

### ADR-009 — Build gating: Accepted

`fido2` compiles only with `esp32c6_ble`. Other chip/BLE combinations fail at
compile time.

### ADR-010 — Credential storage: Accepted

Keep credentials in a dedicated flash partition managed by `sequential_storage`.
Store public metadata and opaque key handles only; never private keys or the
root key. ADR-017 supersedes the original "hold the mutex for the whole store"
wording.

### ADR-011 — BLE transport: Accepted

Standard FIDO GATT service `0xFFFD`: Control Point `0xF1D0` (write 64-byte
CTAPHID packets), Status `0xF1DA` (notify response packets), Protocol Version
`0xF1DB` (read `0x01`).

### ADR-012 — E-ink display: Accepted

Support the WeAct 2.9" black/white/red panel (128x296, SSD1680/SSD1683 family)
through RMK's `DisplayDriver`/`DisplayProcessor`, with a renderer for battery
level/charging state and USB/BLE connectivity.

### ADR-013 — E-ink refresh policy: Accepted

E-paper is slow and has limited refresh life. Use event-driven refresh,
coalesced by `DisplayProcessor::with_min_render_interval`, and use a full
refresh on connection changes, the first refresh, or after eight partial
updates. The implementation follows this policy; timing and ghosting still need
hardware validation (TODO-018).

### ADR-014 — Presence cancellation: Partially implemented

KEEPALIVE is sent once per second while waiting for the key combo. CANCEL is
handled by the CTAPHID server but does not interrupt a CTAP operation already in
progress. ADR-020 records the accepted CANCEL semantics.

### ADR-015 — Rejected: hardware ECDSA via ECC accelerator

Rejected. esp-hal 1.2.2 does not expose a complete ECDSA P-256 sign operation.
Building one from point multiplication plus scalar math would be harder to
validate and still needs software scalar work. Use ADR-005 instead.

### ADR-016 — Rejected: firmware burns the eFuse key

Rejected. Burning keys in firmware would create provisioning variants, risk
accidental bricking, and make key custody unclear. Use ADR-006.

### ADR-017 — Shared flash access: Accepted

Use `SharedFlash`, a second async view of the same `FlashMutex`, for the FIDO
store. Each sequential-storage operation locks the mutex for its own duration;
do not hold a guard across an `Authenticator::process` call. This supersedes the
"hold one guard for the whole store" wording in ADR-010.

### ADR-018 — DER signatures: Accepted

Use `p256::ecdsa::DerSignature` for the CTAP2 signature. `se-fido` parses DER and
rejects raw 64-byte signatures, so no custom DER encoder is needed.

### ADR-019 — Presence gate granularity: Accepted

Gate on the CTAP command byte before `Authenticator::process`, so
`MAKE_CREDENTIAL`, `GET_ASSERTION`, `RESET`, and `SELECTION` always require the
two-key combo. This is stricter than CTAP option handling: even `up=false`
assertions require presence. Revisit only with hardware/browser evidence that
silent assertions are needed.

### ADR-020 — CANCEL semantics: Accepted

Map CTAPHID CANCEL to `ctaphid.abort(cid)`. The pending CTAP operation is not
interrupted because the FIDO task does not poll CANCEL while calling the
synchronous authenticator. Do not claim full CTAPHID CANCEL conformance until
this is restructured.

### ADR-021 — Nix dependency fetching: Accepted

Use `cargoLock.allowBuiltinFetchGit = true` instead of output hashes. Git
dependencies are already pinned by revision in `Cargo.lock`, and this avoids
tracking hashes for several Embassy/trouble/se-fido sources. Prune unused
`[patch.crates-io]` entries from the example manifest so Cargo's offline vendor
mode does not try to resolve patch sources absent from the lock file.

### ADR-022 — E-ink driver interface: Accepted

Implement `Weact29Eink` over `embedded_hal_async::spi::SpiBus<u8>` with discrete
CS/DC/RST/BUSY pins and an owned `BinaryColor` framebuffer. Keep the red plane
blank instead of adding a tri-color renderer; TD-003 tracks the limitation.

### ADR-023 — E-ink example wiring: Accepted

Expose `eink_weact_29` as an opt-in feature of the ESP32-C6 example, with
SCK=GPIO10, MOSI=GPIO11, CS=GPIO12, DC=GPIO13, RST=GPIO14, BUSY=GPIO15. Do not
enable it in the default firmware because those pins can conflict with real
board wiring.

## Prioritized TODOs

### P0 — FIDO2 feature

- [x] TODO-001: Add `fido2` Cargo feature, compile-time C6/BLE guard, and dependencies.
- [x] TODO-002: Add `FidoService` with CTAPHID packet channels and GATT wiring.
- [x] TODO-003: Add HMAC eFuse backend and p256 software signer.
- [x] TODO-004: Add sequential-storage credential store and global sign counter.
- [x] TODO-005: Add `Action::User(31)` two-key presence tracking and async wait.
- [x] TODO-006: Enable `fido2` in `examples/use_rust/esp32c6_ble` and update lockfile.
- [x] TODO-007: Run `cargo check` for the C6 target.

### P0 — Build/package

- [x] TODO-008: Make `flake.nix` resolve all locked dependencies (`allowBuiltinFetchGit`, pruned unused Embassy patches).
- [x] TODO-009: Verify `nix build .#firmware`; output is a RISC-V ELF at `result/firmware/rmk-esp32c6`.

### P1 — Documentation

- [x] TODO-010: Write `docs/fido2-architecture.md` covering eFuse extraction, RAM disclosure, BLE stack memory corruption, credential storage, and residual risks. Diagrams cover provisioning, BLE/CTAPHID transport, presence, CTAP dispatch, registration, and assertion.
- [x] TODO-011: Document host eFuse provisioning commands and key-id configuration.
- [x] TODO-012: Document e-ink wiring, feature flag, and refresh behavior in `docs/fido2-architecture.md`.

### P1 — E-ink status display

- [x] TODO-013: Add `eink_weact_29` feature and SSD1680-compatible SPI driver.
- [x] TODO-014: Add battery/connectivity renderer for the e-paper display.
- [x] TODO-015: Add an opt-in example wiring skeleton; default firmware leaves those pins unused.

### P2 — Validation

- [ ] TODO-016: Hardware WebAuthn registration and authentication test.
- [ ] TODO-017: Verify split peripheral coexistence with FIDO2 master service.
- [ ] TODO-018: Hardware e-paper refresh timing and image quality test.
- [ ] TODO-019: Review eFuse read-protection and JTAG state on production boards.
- [x] TODO-020: Run `cargo build --release` for the C6 target.
- [x] TODO-021: Verify `fido2` fails to compile when `esp32c6_ble` is absent (`check-guard-6.txt`).
- [x] TODO-022: Audit and synchronize the Mermaid diagrams in `docs/fido2-architecture.md` (FIDO2 workflows plus e-ink refresh) with the current implementation. Repeat after every later workflow change.

## TECHDEBT

### TD-001 — Synchronous bridge in FIDO store

`se-fido` traits are synchronous while RMK flash access is async. The FIDO store
calls `embassy_futures::block_on` around `SharedFlash` operations, which acquire
the shared mutex per operation. Acceptable on single-core C6; never add a path
that holds the mutex across `Authenticator::process`.

### TD-002 — CTAPHID channel state is global

The CTAPHID server is a single state machine shared across BLE profiles. Only
the selected profile should be served; multi-profile concurrent FIDO sessions
are not supported.

### TD-003 — E-paper red plane initially unused

The driver uses BinaryColor for compatibility with RMK renderers. Every flush
writes a blank red RAM plane; a dedicated tri-color renderer is needed before
the red channel can show status.

### TD-004 — CTAPHID CANCEL does not interrupt CTAP

CANCEL currently maps to `ctaphid.abort(cid)` (ADR-020), while KEEPALIVE is sent
during the presence wait. A CTAP operation already inside `Authenticator::process`
still finishes. Track before claiming full CTAPHID conformance.

### TD-005 — `/tmp` scratch clones (resolved)

`/tmp/opencode/se-fido` and `/tmp/opencode/esp-hal` were reference clones used
during implementation and have been deleted.

### TD-006 — Presence gate ignores CTAP options

The FIDO task gates on the command byte before option parsing, so silent
`GET_ASSERTION` requests still require the key combo. This is deliberate for the
first release (ADR-019) but is stricter than CTAP option handling.

### TD-007 — Vendored `trouble-host` README stub

`flake.nix` writes a placeholder README into the vendored source root because
`trouble-host` declares `readme = "../README.md"` and Cargo's vendored git
source omits that file. Remove the stub if the upstream crate fixes its package
metadata.

### TD-008 — E-paper partial refresh is unvalidated

The driver uses the SSD1680-compatible partial-update control byte `0x0C` and
forces a full refresh after eight partials. No panel LUT tuning, timing
measurement, or ghosting assessment has been done on hardware. Treat the
partial path as provisional until TODO-018 passes.

## Notes / constraints

- `se-fido-ctap2` default feature `std` must stay disabled.
- The FIDO credential partition must not overlap RMK's storage partition.
- `Action::User(31)` is reserved for FIDO presence and must not be assigned another meaning.

## Status

- FIDO2: implemented; `cargo check`, `cargo build --release`, and the
  non-C6 compile guard check pass (2026-11-26).
- Documentation: architecture notes and Mermaid activity diagrams are current;
  root `README.md` links to them.
- Build/package: `nix build .#firmware` passes and produces a RISC-V ELF.
- E-ink: driver, renderer, documentation, and opt-in example wiring are
  implemented. `cargo check` and `cargo build --release` pass with
  `eink_weact_29`; the framebuffer bit-packing unit test passes.
- Hardware: no WebAuthn, split-coexistence, e-paper, eFuse, or JTAG validation
  has been performed.
- Publication: work committed as `41c3c9d0`. Public repo
  `butzist/rmk-fido2` was created; the push is being done manually because the
  session token lacks the `workflow` scope required for `.github/workflows`.

## Current focus

P2 hardware validation: WebAuthn registration/authentication, split
coexistence, e-paper timing/image quality, eFuse read protection, and JTAG
state. All software TODOs are complete.

## Next command

With a board attached, follow the provisioning and WebAuthn steps in
`docs/fido2-architecture.md` and work through TODO-016 through TODO-019.
