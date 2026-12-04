# Downloadable installer actions: branch validation

Implemented on `downloadable-installer-core` across installer, mobile-app,
NBTFoundry.github.io and the manager's offline kit builder.

## Checked locally

- Rust workspace tests, including the shared legacy SSH executor and generic
  coding parser. A real mock SSH server checks raw action results. The ignored
  native-launcher integration test was run separately: install followed by update
  through SSH with the manager's host launcher passed.
- Thirteen JS workflow tests cover native bulk sources, staging cleanup, failed
  bootstrap, failed staging-folder creation, staged updates, coding backup,
  read-back failure, restoration, unknown coding values, controller input and
  partial collection failures. Two Python packaging tests check signatures,
  tampering, lengths and version sequences.
- Phone TypeScript, lint, Jest and host-worker contract checks; native Android
  module tests, debug APK and release APK builds. Native verifier tests cover
  tampering, incompatible hosts, rollback, wrong key and duplicate fields.
- On the Android 16 Pixel_6 emulator, an isolated release application using
  Hermes/R8 loaded the signed offline action core and reached the normal
  installer screen. Replacing the core payload with tampered bytes showed the
  verification/retry state instead. The production app installation was kept.
- Catalog tests, independent verification of a locally signed artifact, and
  equality of all three committed installer-core public keys.
- Manager pre-commit checks passed. Its Python suite reported 420 tests, four
  skips, and OK; the shell wrapper returned 143 after that result. The phone
  contract test and native-launcher integration passed separately.

## Signing setup

A dedicated RSA-3072 installer-core key was generated in the approved keys
folder and stored in Bitwarden. `INSTALLER_CORE_SIGNING_KEY` is installed in the
installer repository's protected `release` environment, restricted to `v*`
tags with maintainer review. No signing deployment was approved and no release
was published.

## Remaining release acceptance

The full installer needs a release carrying its signed `.nbtc`, followed by a
verified catalog entry, before a store build uses downloaded actions. This
branch has not been landed or released. Actual Wi-Fi ENET/cable install,
update, coding and restore, and comparative transfer timing on the car, remain
unverified. No head unit was contacted during this implementation.

## Second pass

The recheck found and corrected the ignored native public key, a mock-command
broken-pipe panic, staging cleanup after a failed launcher upload, incomplete
coding backups, an asynchronous loader/session race, cancellation-time release
buffer ownership and loss of older native interfaces from the catalog window.
Each now has a focused regression check. JS install/update and coding/restore
also run over the real Rust SSH executor against the same mock head unit as the
desktop flow, including failure outcomes.

Connection orchestration (discovery, activation retry policy and SSH target
classification) still lives in Rust. This is a remaining difference from the
original plan's JS connection-policy proposal; downloaded command actions and
coding data are implemented. Actual-car acceptance and release publication
remain pending.
