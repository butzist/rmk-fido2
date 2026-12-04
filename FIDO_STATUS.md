# Work state — RMK FIDO2 fork

This tracked file records the fork's progress, decisions, priorities, and known
debt. Tracked security and design docs remain in `docs/` and the ESP32-C6
example.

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
7. Keep this file at the repository root; do not recreate a duplicate
   work-state file under `target/`.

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
  --target riscv32imac-unknown-none-elf --features eink_weact_154
cargo build --release --manifest-path examples/use_rust/esp32c6_ble/Cargo.toml \
  --target riscv32imac-unknown-none-elf --features eink_weact_154

# Nix package
nix build .#firmware --extra-experimental-features 'nix-command flakes'
# output: result/firmware/rmk-esp32c6
```

Tracked documentation: `docs/fido2-architecture.md` and
`examples/use_rust/esp32c6_ble/firmware-provisioning.md`, linked from the root
`README.md`. Hardware validation steps are in those documents and in TODO-016
through TODO-019 below.

## ADRs

### ADR-001 — Fork base: Accepted

Fork RMK (not ZMK). Rust, ESP32-C6 BLE, split support, and the existing storage
and display abstractions match the target better than ZMK.

### ADR-002 — CTAP2 core: Accepted

Use `se-fido-ctap2` 0.2.0 and `se-fido-ctaphid` from our `butzist/se-fido` fork's
`master` branch, based on `pathscale/se-fido@10d60fe` plus the additive async API
and Linux check fix. Do not implement CTAP2 from scratch. Keep the upstream PRs
available for later integration.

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

Support the WeAct 1.54" black/white/yellow/red panel (200x200, JD79660AA
controller) through RMK's `DisplayDriver`/`DisplayProcessor`, with a renderer for
battery level/charging state and USB/BLE connectivity.

### ADR-013 — E-ink refresh policy: Accepted

E-paper is slow and has limited refresh life. Use event-driven refresh,
coalesced by `DisplayProcessor::with_min_render_interval`. The JD79660AA panel
only supports full refresh, so every flush resets and reinitializes the
controller, writes the complete frame, waits for busy, and puts the panel back
to sleep. Timing and image quality still need hardware validation (TODO-018).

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
assertions require presence by default. ADR-036 adds an explicit build-time
opt-in for silent `GET_ASSERTION`.

### ADR-020 — CANCEL semantics: Accepted

Map CTAPHID CANCEL to `ctaphid.abort(cid)` outside the presence wait. While
waiting for the key combo, `FidoService` keeps draining `FIDO_REQUEST`; a CANCEL
for the busy channel ends the wait and answers `KeepaliveCancel`. A CTAP
operation already inside the synchronous `Authenticator::process` still finishes.
Do not claim full CTAPHID CANCEL conformance until that call is restructured.

### ADR-021 — Nix dependency fetching: Accepted

Use `cargoLock.allowBuiltinFetchGit = true` instead of output hashes. Git
dependencies are already pinned by revision in `Cargo.lock`, and this avoids
tracking hashes for several Embassy/trouble/se-fido sources. Prune unused
`[patch.crates-io]` entries from the example manifest so Cargo's offline vendor
mode does not try to resolve patch sources absent from the lock file.

### ADR-022 — E-ink driver interface: Accepted

Implement `Weact154Eink` over `embedded_hal_async::spi::SpiBus<u8>` with
discrete CS/DC/RST/BUSY pins and an owned 2-bits-per-pixel framebuffer. Command
sequences come from the `epdsi` crate's JD79660 controller. The initial
`BinaryColor` framebuffer was superseded by ADR-038.

### ADR-023 — E-ink example wiring: Accepted

Expose `eink_weact_154` as an opt-in feature of the ESP32-C6 example, with
SCK=GPIO10, MOSI=GPIO11, CS=GPIO12, DC=GPIO13, RST=GPIO14, BUSY=GPIO15. Do not
enable it in the default firmware because those pins can conflict with real
board wiring.

### ADR-024 — E-ink renderer testing: Accepted

Test `Weact154Renderer` through the existing generic `DisplayRenderer`/
`DrawTarget` boundary with an in-memory 200x200 color target. Do not mock the
SPI bus for renderer tests; panel command timing stays hardware validation.

### ADR-025 — Host FIDO test seam: Accepted

Put eFuse HMAC calls behind `KeyDerivation` and keep CTAP request handling in
`process_ctap_request`, generic over the key source. Firmware uses
`C6KeyDerivation`; host tests use deterministic key material and
`InMemoryFlash`. The `std` test feature relaxes the C6 compile guard; firmware
builds stay C6-only.

### ADR-026 — E-ink FIDO status: Accepted

Publish `FidoStatusEvent` from `FidoService` through RMK's existing event bus.
`DisplayProcessor` copies it into `RenderContext.fido_status`, and
`Weact154Renderer` draws the last status with the existing `DisplayRenderer`/
`DrawTarget` boundary. Completed statuses stay latched until the next FIDO event
or BLE disconnect.

### ADR-027 — Bounded HMAC polling: Accepted

Limit esp-hal HMAC busy polling to a fixed attempt count and fail the CTAP
request if the peripheral never becomes ready. The bounded loop remains the
backstop for the async path added in ADR-037, which yields between polls.

### ADR-028 — Async CTAP API prototype: Accepted

Prototype additive `AsyncBackend`, `AsyncCredentialStore`, `AsyncUserPresence`,
and `AsyncAuthenticator::process` in `butzist/se-fido` on branch
`async-ctap-api`. Keep the synchronous API unchanged and provide blanket
adapters for existing synchronous implementations. The branch was merged into
the fork's `master`; ADR-037 adopts it in firmware.

### ADR-029 — Upstream Linux check fix: Accepted

Fix the pre-existing `transport-mac` Linux build break on
`butzist/se-fido@fix-transport-mac-linux-check` and open
`pathscale/se-fido#2`. Gate macOS-only modules/dependencies, keep dry-run
options cross-platform, and merge both topic branches into the fork's `master`
without deleting them.

### ADR-030 — FIDO dependency source: Accepted

Point `rmk`'s `ctaphid` and `ctap2` git dependencies at `butzist/se-fido`
`master`. Lockfiles currently resolve that branch to merge commit `544a975`.
Switch back to `pathscale/se-fido` once the upstream PRs land.

### ADR-031 — Single tracked work-state file: Accepted

Use `FIDO_STATUS.md` as the only work-state file. The ignored
`target/fido2-status.md` scratchpad duplicated the tracked file and offered no
benefit, so remove it and update references to the tracked file.

### ADR-032 — CI coverage for FIDO/e-ink tests: Accepted

Add the FIDO and e-ink feature combinations to `RMK_TEST_FEATURESETS` so the
host CTAP workflow and renderer tests run in the standard test matrix. The
`std` feature relaxes the firmware-only C6 guard for host tests.

### ADR-033 — Production provisioning documentation: Accepted

Document host generation and eFuse burning of the HMAC root key, separate Secure
Boot V2 signing material, flash encryption, and JTAG lockout in
`docs/fido2-architecture.md`. Provisioning stays host-side; firmware never burns
keys. The signed/encrypted image pipeline remains unimplemented automation
(TD-010), and the checklist still needs hardware validation (TODO-033).

### ADR-034 — Authenticated USB debug/update profile: Accepted

Support two production profiles. Boards that need field service keep USB
Serial/JTAG and ROM download available; Secure Boot V2 authenticates images and
flash encryption protects flash contents. JTAG is soft-disabled and re-enabled
only by a firmware command that verifies the `HMAC_DOWN_JTAG` token. Boards that
do not need field service use the hard-disable profile instead. The opt-in
`jtag_debug` example console implements the token command; ROM authentication,
not updater authentication, protects the download path, and there is still no
OTA update path (TD-010).

### ADR-035 — Provisioning runbook automation: Accepted

Provide `examples/use_rust/esp32c6_ble/security/provision.sh`, that example's
`justfile`, and `firmware-provisioning.md` for the ordered host-side pipeline.
Keep every eFuse stage a dry run until `CONFIRM_EFUSE=1`, keep write-flash gated by
`CONFIRM_FLASH=1`, and let `espefuse` prompt for its own final `BURN`. Build
signed images from `espflash save-image --merge`, secure-pad the app to 64 KiB,
and pre-encrypt bootloader/app per board and flash address for release updates.

### ADR-036 — Opt-in silent assertions: Accepted

Allow CTAP `up=false` assertions only when the firmware is built with the
example's `silent_auth` feature. The gate accepts a request only when it is
`GET_ASSERTION`, the options map sets `up=false`, and a non-empty allow list is
present; all other interactive commands still require the two-key combo. Do not
derive this decision from transient device status. The allow-list and CBOR checks
fail closed, and `se-fido` independently rejects silent requests without an
allow list.

### ADR-037 — Async firmware CTAP processing: Accepted

Use `AsyncAuthenticator` in the ESP32-C6 FIDO task with async credential-store,
backend, and HMAC-polling adapters. Initialize the credential store
asynchronously before processing a request. Keep the synchronous API for host
tests and other callers. Do not cancel an in-flight CTAP operation by dropping
its future: a flash write could be interrupted. CANCEL still ends only the
presence wait (ADR-020, TD-004).

### ADR-038 — Quad-color e-ink renderer: Accepted

Represent panel pixels as `Weact154Color` (`Black`, `White`, `Yellow`, `Red`) and
pack them at two bits per pixel into the JD79660 frame. Draw normal status text
and the battery bar in black, in-progress FIDO `PRESENCE`/`WORKING` text in
yellow, and FIDO `FAILED`, `TIMEOUT`, and `CANCELLED` text in red. Panel refresh
timing still needs hardware validation (TD-008).

### ADR-039 — Per-profile CTAPHID state: Accepted

Keep one `ctaphid::Server` per BLE profile, including the dongle slot, and
index it by the profile id carried in `FIDO_REQUEST`. Only the selected profile's
writes are queued. On disconnect, signal `FIDO_RESET` and replace only that
profile's server. Concurrent FIDO sessions from multiple profiles remain
unsupported.

### ADR-040 — E-ink status fields: Accepted

Extend `Weact154Renderer` with held modifiers (Shift/Ctrl/Alt/GUI), both split-half
battery levels, detailed BLE connection state, and charge status. Keep the
existing layer, WPM, lock indicators, and FIDO status. Show charging with a bolt
icon; color battery levels red at 20% or less, yellow from 21-50%, and black
above 50%. Place percentages above compact battery icons so low values never
overlap the bars. Use icons for FIDO, Bluetooth, locks, and charging, with
`FONT_6X12` for primary text and `FONT_5X8` for labels.
Do not add a clock or a pairing-request field: neither time nor pairing state is
surfaced through `RenderContext`, so both would need new event plumbing outside
this change.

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

- [x] TODO-013: Add `eink_weact_154` feature and a JD79660-backed SPI driver.
- [x] TODO-014: Add battery/connectivity renderer for the e-paper display.
- [x] TODO-015: Add an opt-in example wiring skeleton; default firmware leaves those pins unused.
- [x] TODO-040: Add held modifiers, both split-half battery levels, detailed BLE connection state, charge-status icons, severity-colored batteries, an icon-led layout, `LAYER n`, and larger fonts to `Weact154Renderer`. Keep battery labels clear of the bars. Do not add time or pairing request; neither is surfaced in `RenderContext`.

### P2 — Validation

- [ ] TODO-016: Hardware WebAuthn registration and authentication test.
- [ ] TODO-017: Verify split peripheral coexistence with FIDO2 master service.
- [ ] TODO-018: Hardware e-paper refresh timing and image quality test.
- [ ] TODO-019: Review eFuse read-protection and JTAG state on production boards.
- [x] TODO-020: Run `cargo build --release` for the C6 target.
- [x] TODO-021: Verify `fido2` fails to compile when `esp32c6_ble` is absent (`check-guard-6.txt`).
- [x] TODO-022: Audit and synchronize the Mermaid diagrams in `docs/fido2-architecture.md` (FIDO2 workflows plus e-ink refresh) with the current implementation. Repeat after every later workflow change.
- [x] TODO-023: Add host-side `Weact154Renderer` tests using an in-memory `DrawTarget`; no SPI or panel driver is involved.
- [x] TODO-024: Add host FIDO workflow tests with a test key source and `InMemoryFlash`; cover registration, assertion, signature verification, counter persistence, duplicate IDs, and presence gating.
- [x] TODO-025: Audit async use in the new FIDO/e-ink code; keep real waits async and remove the needless async key-presence hook.
- [x] TODO-026: Publish FIDO status events and render the last status on the opt-in e-paper display, with host renderer coverage.
- [x] TODO-027: Bound HMAC busy polling so a wedged peripheral fails instead of spinning forever.
- [x] TODO-028: Prototype additive async CTAP traits and `AsyncAuthenticator` on a fork branch for a possible upstream PR.
- [x] TODO-029: Fix `transport-mac` Linux workspace checks, open upstream PR #2, and merge both topic branches into the fork's `master`.
- [x] TODO-030: Repoint RMK's CTAPHID/CTAP2 dependencies to `butzist/se-fido@master` and refresh lockfiles.
- [x] TODO-031: Remove the redundant `target/fido2-status.md` scratchpad and point references at `FIDO_STATUS.md`.
- [x] TODO-032: Run FIDO/e-ink tests in CI via `RMK_TEST_FEATURESETS`.
- [ ] TODO-033: Validate the provisioning, Secure Boot, flash encryption, and JTAG lockout checklist on production hardware.
- [x] TODO-034: Implement a protected firmware command that accepts an `HMAC_DOWN_JTAG` token and runs the hardware JTAG-enable sequence for the authenticated USB debug profile.
- [x] TODO-035: Provide scripts, `just` recipes, and an ordered runbook for key generation, eFuse burning, signed images, JTAG/Secure Boot lockdown, flash-encryption release mode, and encrypted updates.
- [x] TODO-036: Support CTAP `up=false` assertions behind the example's `silent_auth` feature, with allow-list and CBOR checks covered by host tests.
- [x] TODO-037: Switch ESP32-C6 firmware to `AsyncAuthenticator` with async store/backend adapters and yielding HMAC polls.
- [x] TODO-038: Replace the e-paper `BinaryColor` framebuffer with quad-color `Weact154Color`, using yellow for in-progress states and red for FIDO alerts.
- [x] TODO-039: Keep CTAPHID state per BLE profile and reset only the disconnected profile's server.

## TECHDEBT

### TD-001 — Synchronous bridge in FIDO store (resolved for firmware)

Firmware now uses `AsyncFidoStore` and `AsyncAuthenticator`; store initialization,
credential operations, and HMAC waits no longer call `block_on`. The synchronous
`CredentialStore` adapter remains for host tests and uses per-operation
`block_on`. Never add a path that holds the flash mutex across a CTAP operation.

### TD-002 — CTAPHID channel state is global (resolved)

`FidoService` keeps one CTAPHID server per BLE profile and resets only the
disconnected profile's server. Only the selected profile is served; concurrent
FIDO sessions from multiple profiles remain unsupported.

### TD-003 — E-paper color initially unused (resolved)

The driver now uses `Weact154Color` and packs the full quad-color frame at two
bits per pixel. The renderer draws in-progress FIDO states in yellow and failure,
timeout, and cancellation text in red; host tests cover pixel packing and color
output. Refresh timing remains unvalidated (TD-008).

### TD-004 — CANCEL cannot interrupt CTAP processing after presence (accepted)

CANCEL now interrupts the presence wait and answers `KeepaliveCancel` (ADR-020).
`AsyncAuthenticator` can yield during store and HMAC work, but `FidoService`
awaits the whole operation. Dropping that future at an arbitrary await could
cancel a flash write mid-sequence, so cancellation needs explicit safe points.
Do not claim full CTAPHID CANCEL conformance.

### TD-005 — `/tmp` scratch clones (resolved)

`/tmp/opencode/se-fido` and `/tmp/opencode/esp-hal` were reference clones used
during implementation and have been deleted.

### TD-006 — Presence gate ignores CTAP options (resolved)

Default firmware still requires the dedicated combo for every interactive
command. ADR-036 adds `silent_auth` for `GET_ASSERTION` with `up=false` and a
non-empty allow list; host tests cover both policies and fail-closed parsing.

### TD-007 — Vendored `trouble-host` README stub

`flake.nix` writes a placeholder README into the vendored source root because
`trouble-host` declares `readme = "../README.md"` and Cargo's vendored git
source omits that file. The upstream `main` still declares the same path as of
2026-11-26, so keep the stub until that metadata is fixed upstream.

### TD-008 — E-paper full refresh is unvalidated

The JD79660AA panel only supports full refresh, so every flush resets and
reinitializes the controller, writes the complete frame, waits for busy, and
puts the panel back to sleep. No timing measurement or image-quality assessment
has been done on hardware. Treat refresh behavior as provisional until TODO-018
passes.

### TD-009 — HMAC busy polling yields in firmware

`C6KeyDerivation` has a bounded synchronous path for host-facing use and an
`AsyncKeyDerivation` path for ESP32-C6 firmware. The async path yields for 10 µs
between polls and keeps the 1024-attempt cap as a backstop.

### TD-010 — Signed/encrypted image pipeline is unvalidated on hardware

The build and Nix outputs are ordinary unsigned ESP-IDF images. ADR-035 adds
host-side scripts for secure padding, Secure Boot V2 signing, per-device flash
encryption, and staged eFuse burning, but no board has run the full pipeline.
There is still no OTA path, so release-mode updates require pre-encrypted
images and the archived per-board key.

## Notes / constraints

- `se-fido-ctap2` default feature `std` must stay disabled.
- The FIDO credential partition must not overlap RMK's storage partition.
- `Action::User(31)` is reserved for FIDO presence and must not be assigned another meaning.

## Status

- FIDO2: implemented; `cargo check`, `cargo build --release`, the non-C6 compile
  guard check, and the all-feature ESP32-C6 example build pass (2026-11-26).
  Seven host tests pass with `InMemoryFlash` and a deterministic key source:
  registration, assertion,
  signature verification, counter persistence, distinct IDs, presence gating,
  silent-auth gating, and JTAG debug-token parsing. CTAPHID state is isolated
  per BLE profile and reset on disconnect (ADR-039).
- Documentation: architecture notes and Mermaid activity diagrams are current;
  root `README.md` links to them. The provisioning guide covers HMAC eFuse
  burning, Secure Boot V2/flash encryption, hard JTAG lockout, and the
  token-gated USB debug/update profile (ADR-033, ADR-034). The ordered
  signed/encrypted pipeline is in
  `examples/use_rust/esp32c6_ble/firmware-provisioning.md`, with that example's
  `security/provision.sh` and `just security-*` recipes (ADR-035).
- Build/package: `nix build .#firmware` passes after the final code changes and
  produces a RISC-V ELF. The `trouble-host` README stub remains upstream-blocked
  (TD-007).
- E-ink: driver, renderer, documentation, and opt-in example wiring are
  implemented. `cargo check` and `cargo build --release` pass with
  `eink_weact_154`; the combined `eink_weact_154,silent_auth,jtag_debug` example
  build also passes. Host unit tests cover 2-bits-per-pixel packing and renderer
  output (sleeping/status fields/battery bar/FIDO status, yellow in-progress and
  red FIDO alerts). No SPI driver is mocked.
- Async audit: FIDO GATT/channel/timer waits and e-paper SPI/timer waits are
  genuinely async. Presence key tracking is synchronous. Firmware runs
  `AsyncAuthenticator` with async store and HMAC adapters (ADR-037); the
  synchronous `CredentialStore` adapter remains for host tests only. HMAC busy
  polling yields between polls and stays bounded to 1024 attempts (TD-009).
  The separate `transport-mac` fix is upstream PR `pathscale/se-fido#2`
  (TD-029).
- Dependency: `ctaphid` and `ctap2` now come from `butzist/se-fido@master`,
  resolved to `544a975` in `rmk/Cargo.lock` and the ESP32-C6 example lockfile
  (TD-030).
- CI: FIDO and e-ink feature combinations are in `RMK_TEST_FEATURESETS`, so
  `scripts/test_all.sh` exercises the host CTAP and renderer tests (TD-032).
- Hardware: no WebAuthn, split-coexistence, e-paper, eFuse, or JTAG validation
  has been performed, including the production provisioning checklist
  (TODO-033). The `jtag_debug` console builds for ESP32-C6 and its parser has
  host tests, but the token unlock and disable sequences are untested on hardware.
- Publication: the public remote is `butzist/rmk-fido2`. Pushes are made over
  HTTPS with the `gh auth git-credential` helper because the session token lacks
  the `workflow` scope required for `.github/workflows`.

## Current focus

All tractable code-level debt is complete or explicitly accepted: TD-004 is an
accepted CANCEL boundary, TD-007 is upstream-blocked, and TD-001/002/003/006/009
are resolved. Remaining work is P2 hardware validation: WebAuthn
registration/authentication, split coexistence, e-paper timing/image quality,
eFuse read protection, JTAG state, token-gated JTAG unlock, and both production
provisioning profiles. The signing and encryption pipeline is scripted but still
needs hardware validation (TD-010).

## Next command

With a board attached, enter `examples/use_rust/esp32c6_ble`, run
`just PORT=<port> BOARD=<id> security-check`, then follow
`firmware-provisioning.md` in order and work through TODO-016 through TODO-019
and TODO-033. Validate the `jtag_debug` token flow and the pre-encrypted update
path before shipping boards that keep USB debug/update access.
