---
name: installer-change
description: Change the NBT Manager installer (NBTFoundry/installer) - the Rust core shared by the desktop window and the phone app, remote commands on the head unit, the release check, the test tools - with its tests and the phone app's rebuild. Use for any installer change, including a new manager release format or launcher mode it must follow.
---
<!-- SPDX-License-Identifier: MPL-2.0 -->
# Changing the installer

Read `README.md` first; `NBTFoundry/manager: docs/install-flow.md` is the
contract with the launcher.

| Crate | Path | Holds |
| --- | --- | --- |
| `nbt-installer-core` | `core/` | SSH session, Install, Update, test tools, gateway discovery, activation relay, head-unit search, the embedded release (`core/src/bundle.rs`); every socket through `core/src/net.rs` |
| `nbt-manager-installer` | `.` | the egui window and the terminal launcher |
| `nbt-installer-mobile` | `mobile/` | the core for the phone app through UniFFI |

Rules:

- **Remote commands** (`core/src/ssh.rs`): a login shell (`/bin/sh -l -c '…'`);
  on QNX units only the shell's built-ins plus `mkdir`, `cat`, `chmod`, `rm`, `mount`,
  `sloginfo`, `OnOffDSICommander`, `sysetshellevo`, `on`; no `printf`, no `rmdir` (the head unit has
  neither; a test keeps them out); never chain on `rm`'s exit status; every
  command ends with an `echo` acknowledgement the installer checks; no user
  input in a command line (data travels on standard input). Multi-host SSH
  sweeps probe and prefer `hu-omap` over `hu-jacinto`, and when SSH lands on
  `hu-jacinto` with `/net/hu-omap` reachable, remote commands execute via
  `on -f hu-omap /bin/sh -l -c '…'`.
- **Install and Update** run the release's own launcher from a private
  `/tmp/nbt-manager-<random>`; remount the plugin partition read-only and
  remove the staging folder after a failure too. The installed launcher is
  never run.
- **Head units**: whatever differs between the NBT EVO, the NBT and the EntryNav2
  (platform, CPU, plugin folder, remount, capture shim, file tag, and `System`:
  QNX's or Linux's commands) comes from
  `core/src/unit.rs` `PROFILES` and its mirror `js/common.js` `UNITS`
  (`js/actions.test.mjs` compares them). Never write a unit's path or name
  anywhere else. Another unit's release is refused before anything is sent.
- **EntryNav2**: SSH is unlocked by a paid service, never by us, and its root
  password is the owner's: never build one in or name one in a text, a test or
  a log. BusyBox has no `head -40` form and few options: try a new command on
  the simulator.
- **Release format** (`core/src/release.rs`) checks what the manager's C
  verifier checks, independently. After a format change in the manager,
  rebuild the fixtures: `NBT_MANAGER_DIR=../manager python3
  core/tests/fixtures/release/regenerate.py`. A new manifest field breaks
  older installers: say so to the user before adding one.
- **Never reboot the head unit on its own**, never log passwords, never
  remove anything outside NBT Manager's own folders.
- **Enabling SSH** (`core/src/ssh.rs`): the head unit chosen in the window
  selects the method. NBT Evo first uses the vehicle-gateway activation relay.
  If that does not open SSH, the desktop installer offers a second, separately
  confirmed offline unlock (`ActivationMethod::EvoOffline`,
  `core/src/evo_ssh.rs`): the L3 flash bootloader (`27 11`/`27 12`) writes a
  no-signature WOODOO container to `/fs/sda0/opt/sys/etc/starter.cfg`. Use our
  inetd-only variant, not Xayanix's full debug package: `OPT_DEBUG` stays
  `STOP` and only `devc-pty` + `inetd` move to `ONOFF`, giving stock
  sshd/telnetd with the root password and leaving qconn/srm/debug off. It is
  persistent, supports NBT Evo 007.xxx only (not 001_05x), restarts the head
  unit, and is not offered on the phone. Never write it without that separate
  confirmation and its acknowledgement checkbox; `validate_container` re-checks
  the embedded SHA-256, target path and package layout before any connection is
  opened.
  Original NBT uses the network diagnostic-service race in
  `core/src/original_ssh.rs` (CVE-2018-9322, `31 01 FD EE 34..38` on port
  6801) with the embedded BMW-signed SDARS job. It opens inetd/telnet/qconn as
  root until restart, writes nothing persistent, and may let the signed job
  set `SDARS_TRANSPORT_MODE=0` if the race misses. The confirmation text
  differs by method; never use the NBT Evo relay for an original NBT or run
  the diagnostic race without the user's confirmation.
- **Pairing** (`core/src/ssh_pair.rs`): `--pair-phone`'s `QR` line holds the
  car's Wi-Fi key. Keep none of its output (`max_stdout` 0), send the code
  only as `pair::Step::Code` to the window, never in a note, detail, report
  or error (`WifiCode` prints `..`); a test checks the log.
- **Coding** (`core/src/coding.rs`): read only. Writing is off
  (`coding::WRITES`, `js/coding.js` `CODING_WRITES`, the phone's
  `CODING_WRITES`): `setc` + `store` left a Supra's coding faulty after the
  restart. Never turn it on without a car run that proves the write survives
  a restart (manager `docs/bench-checklist.md` 12b) and the user's go; tests
  of the write path hold `coding::test_writes::hold`. When on: only
  `REMOTE_HMI`, `A4A`, `A4A_REMOTE_APPS`, only `nicht_aktiv` to `aktiv` and
  back from the backup, only after the user confirms; values come from the
  head unit's own `dumpc` output, validated, on standard input; the values
  are read again after every write. Errors the user can act on go through
  `known_error` in `ssh.rs`. Coding checked (`bench::Action::CodingChecked`,
  JS `codingChecked`) is not a write: it deletes the installer's backup folder
  only (`drop_backup_command`), so the `CHECK` note stops; the JS core
  advertises it with `dismissible` in its `coding` event, and the phone shows
  the button only then (older cores lack the tool).
- **Phone:** the same core runs in the phone app. After a core change,
  changing the Rust installer core requires moving `INSTALLER_REF` in
  `NBTFoundry/mobile-app`'s `eas/pins.env` and tagging a `vX.Y.Z` store
  release on `NBTFoundry/mobile-app` (`.github/workflows/release.yml`) — not
  `yarn ota`, because `libnbt_installer.so` is compiled native code. Locally,
  the app rebuilds it with `yarn installer-core` (NBTFoundry/mobile-app,
  `scripts/build-installer-core.sh`); a changed UniFFI interface changes its
  Kotlin binding and `modules/car-install`.

Check:

```sh
cargo test --locked --workspace
make -C ../manager build/launcher-host
NBT_TEST_LAUNCHER_HOST="$(realpath ../manager/build/launcher-host)" \
  cargo test --locked -p nbt-installer-core native_install_then_update_over_ssh -- --ignored
```

A change to a remote command: also `actions_on_a_head_unit` on the simulator
(README, "Build and test").

CI (`.github/workflows/ci.yml`) also tests Windows and macOS. A change to the
window: `tools/capture_window.sh` renews `docs/assets/installer.png`. The
user's in-car steps are the manager's `docs/in-car-procedure.md`; a kit with
the new installer: manager-kit (manager repository).
