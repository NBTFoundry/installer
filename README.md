<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img src="docs/assets/logo-light.svg" alt="NBTFoundry" height="44">
  </picture>
</p>

<h1 align="center">NBT Manager Installer</h1>

> **Warning: installing or modifying this software can brick your head unit. Recovery may require professional service or replacement, at your expense. Provided AS IS; use at your own risk, subject to applicable law.** [Read the risk and liability disclaimer](DISCLAIMER.md).

<p align="center">
  <b>Put NBT Manager on the car from a laptop,</b><br>
  over the ENET cable: install, update, diagnose.
</p>

<p align="center">
  <img src="docs/assets/installer.png" width="620"
       alt="The installer's window: connection settings, Connect, Install and Update, test tools and the log">
</p>

Installs, updates and removes NBT Manager on a BMW NBT EVO (iDrive 6), NBT or
EntryNav2 head unit over SSH, from a computer on the car's ENET cable or a Wi-Fi ENET adapter. A Rust
desktop application (egui) and the installer core it shares with the NBT Manager
phone app.

**Supported head units:** BMW NBT EVO (iDrive 6); the NBT (x86) and the
EntryNav2 (Linux) in a first beta each.

Part of [NBTFoundry](https://github.com/NBTFoundry):
[manager](https://github.com/NBTFoundry/manager) (what it installs) ·
[mobile-app](https://github.com/NBTFoundry/mobile-app) (phone app, shares the core) ·
[sdk](https://github.com/NBTFoundry/sdk) (application SDK) ·
[nf-doom](https://github.com/NBTFoundry/nf-doom) (example application)

Not affiliated with or endorsed by BMW AG or BlackBerry Limited. BMW, iDrive and
NBT are trademarks of BMW AG; QNX is a trademark of BlackBerry Limited.

- **Install** verifies and streams the signed release it downloaded at start
  (the newest stable one, the newest beta with **Beta releases** ticked, or an older one chosen),
  provisions the manager and registers its iDrive plugin.
- **Update** stages a signed release on an existing installation with the
  release's own launcher, whatever launcher is installed. The update is confirmed
  once the manager GUI and worker stay healthy for 30 seconds.
- **Test tools** collect diagnostics, manage the debug log, install a test
  application, edit the controller settings, restart the head unit and remove NBT
  Manager.

```mermaid
flowchart LR
  A["Connect<br/>SSH to the head unit"] -->|refused or unreachable| B["Find the vehicle gateway<br/>(HSFZ discovery)"]
  B --> C["Enable SSH, after the user agrees<br/>NBT EVO: activation relay, offline flash fallback<br/>NBT: diagnostic-service unlock"]
  C --> A
  A -->|uname -s = QNX| D["Install or Update"]
  D --> E["Upload the release's launcher<br/>to a private /tmp folder"]
  E --> F["Launcher verifies the signed release<br/>and installs or stages it"]
  F --> G["Clean up, plugin partition read-only"]
  G --> H["Restart the head unit<br/>to load the iDrive plugin"]
```

## Download

[Releases](https://github.com/NBTFoundry/installer/releases): Windows (64-bit),
macOS (Apple silicon and Intel) and Linux (64-bit). They carry no NBT Manager
release: they download the newest at start, so the computer needs internet
(Wi-Fi beside the ENET cable). The programs are not signed by a publisher:
Windows and macOS ask to confirm the first start.

## Build and test

Rust 1.99 or later.

```sh
cargo run --locked                    # development build (no release bundled)
cargo test --locked --workspace
```

The workspace has three crates:

| Crate | Path | Contents |
| --- | --- | --- |
| `nbt-installer-core` | `core/` | Everything but the window: the SSH session with Install, Update and the test tools, gateway discovery, the activation relay, the offline NBT EVO flash unlock, the head-unit search, and the release and test application a test kit embeds at build time (`core/build.rs`, `core/src/bundle.rs`). Feature `fetch` (`core/src/fetch.rs`, the desktop installer only): looking up and downloading the release from the online catalog. Every socket is opened through `core/src/net.rs`. |
| `nbt-manager-installer` | `.` | The egui window and the terminal launcher. |
| `nbt-installer-mobile` (library `nbt_installer`) | `mobile/` | The core for the phone app through UniFFI: a transport `Session` with a `Listener`, `confirm_activation`, `execute` and `disconnect`; verified release handles and generic coding parsing. JS supplies the actions. |

`core/src/release.rs` is tested against packages made by NBT Manager's own
packer (`core/tests/fixtures/release/`). After a change to the release format,
rebuild them with `NBT_MANAGER_DIR=../manager python3
core/tests/fixtures/release/regenerate.py`.

**End-to-end test** against a mock SSH server, with the manager's native host
launcher (from a sibling `NBTFoundry/manager` checkout):

```sh
make -C ../manager build/launcher-host
NBT_TEST_LAUNCHER_HOST="$(realpath ../manager/build/launcher-host)" \
  cargo test --locked -p nbt-installer-core native_install_then_update_over_ssh -- --ignored
```

It installs into an empty manager root, then updates to a second release staged
and applied by the uploaded launcher, with a temporary signing key.

**On a head unit or the simulator**
([NBTFoundry/simulator](https://github.com/NBTFoundry/simulator)), the same
session with real commands (`core/src/ssh_unit_tests.rs`; steps `install`,
`update`, `collect`, `log-on`, `system-log`, `remove`, `restart`):

```sh
NBT_TEST_UNIT=linux3.12-armv7hf NBT_TEST_UNIT_PORT=<port> NBT_TEST_UNIT_PASSWORD=<password> \
NBT_TEST_UNIT_RELEASE=<release.nbtr> NBT_TEST_UNIT_KEY=<public.pem> \
NBT_TEST_UNIT_STEPS=install,collect,remove \
  cargo test --locked -p nbt-installer-core actions_on_a_head_unit -- --ignored --nocapture
```

**README screenshot.** `tools/capture_window.sh` builds the installer with the
test release fixture bundled (into `target/capture`) and renders
`docs/assets/installer.png` under Xvfb (needs Xvfb, xwd and ImageMagick).

## Release builds

A release build carries the manager's public key and no release; the private
key stays on the signing workstation:

```sh
NBT_MANAGER_PUBLIC_KEY=release/manager-public.pem cargo build --release --locked
```

A test kit also embeds a release (`NBT_MANAGER_RELEASE=/path/to/manager.nbtr`):
the build rejects an invalid one, the application verifies it again at start,
goes online only when asked and then takes only a newer release. From the
manager repository, `make release installer-release` builds and signs the
release and then this application (`NBT_INSTALLER_DIR`, default
`../installer`). A test application can be embedded too: `NBT_TEST_APP_PACKAGE`,
`NBT_TEST_APP_KEY` and `NBT_TEST_APP_COMPAT`, all three or none. Development
builds may omit everything and report that no release is bundled. The phone
app's store build is the key alone too ([On a phone](#on-a-phone)).

**Published downloads** come from a `vX.Y.Z` tag (the version in `Cargo.toml`):
`.github/workflows/release.yml` runs `tools/release_build.sh` per platform, with
`release/manager-public.pem` and no release or test application. A manager
release needs no new installer.

## Install and Update

Both send the NBT Manager release named under the buttons, and wait while a
download runs.

- **At start** the installer reads the online catalog
  (`nbtfoundry.github.io/catalog.json`, as the phone app does), picks the
  newest release for the chosen head unit and downloads it from NBT Manager's
  GitHub releases, checked against the catalog's size and SHA-256, into its
  data folder: one file, replaced by the next download, used offline at the
  next start.
- **Head unit** (NBT EVO by default, kept for the next start) chooses whose
  releases are downloaded: NBT EVO's `nbt-manager-<version>.nbtr` (catalog
  `apps`), the NBT's `nbt-manager-<version>-x86.nbtr` (catalog
  `platforms["qnx6.5-x86"].apps`) or the EntryNav2's
  `nbt-manager-<version>-entrynav2.nbtr` (`platforms["linux3.12-armv7hf"].apps`). Connect switches to the unit it finds. Each
  unit keeps its own download and version choice. A release for another unit
  is never sent.
- **Beta releases** (off by default) includes pre-releases. Unticked: the
  newest stable release, even an older one than kept; kept for the next start.
  Until a stable release has the fixes a unit needs (`stable_from` in
  `core/src/unit.rs`: 0.60.6 for the NBT), it gets the newest beta.
- **Version** (Newest by default) picks any release the catalog lists (betas
  only with the box ticked); kept for the next start, back to Newest when the
  box changes or the version leaves the catalog. Update refuses a release older
  than any the car has run: Remove NBT Manager, then Install.
- **Check online** looks again.
- **A `.nbtr` file** dropped on the window, or given as the program's argument,
  is taken instead, for a computer without internet.

Each is used only when it verifies with the built-in key (beside a kit's
embedded release: for the same head unit and not older).

Install takes five steps on NBT EVO, the same every time:

1. Make the iDrive plugin partition writable: `mount -uw /net/hu-omap/fs/sda0`
   (it is mounted read-only at boot).
2. Upload the launcher to a private `/tmp/nbt-manager-<random>` folder.
3. Run it: it verifies the signed release, checks the plugin folder and the
   manager storage, and installs. A refusal names the failed check (for example
   `HMI layout: plugin filesystem is read-only`).
4. Remove the staging folder, also after a failure.
5. Make the plugin partition read-only again, also after a failure
   (`mount -ur /net/hu-omap/fs/sda0`). If that fails the installer says so; the
   partition is read-only again after the next reboot either way.

On the NBT the plugin folder (`/var/opt/hmi/data/rw/Plugins`) is
always writable, so steps 1 and 5 are left out. Some NBT units refuse to
create directories under `/tmp`. For both Install and Update, the installer
creates a private `/var/opt/nbt-manager-stage-<random>` folder and waits for
confirmation before uploading the launcher. If cleanup fails, the installer
reports the path. This folder can survive a reboot.

On the EntryNav2 the folder is on
the root file system: `mount -o remount,rw /`, then `mount -o remount,ro /`.
After a removal, or an update that replaced the plugin, iDrive still holds the
old plugin: Linux then refuses the read-only step until the head unit restarts.

Update takes six on NBT EVO and the EntryNav2 (four on the NBT): the same remount, upload and clean-up around two runs of the
uploaded launcher, `--stage-update <bytes> <sha256>` (the release on stdin,
expects `PENDING`) and `--refresh-setup` (replaces the installed launcher and the
iDrive plugin; `REFRESHED` or `REFRESHED plugin`). The installed launcher is never
run, so an older launcher needs no preparation. On a head unit without NBT
Manager, Update says to use Install.

A failure leaves the connection usable, so Install can be retried at once. After
an install, or an update that replaced the iDrive plugin, the installer offers to
restart the head unit; the application never reboots it on its own.

<a id="original-nbt"></a>

## NBT

A first beta. On every Connect the installer reads the processor (`uname -p`)
and the software build (`/opt/sys/etc/nbt_version.txt`), and picks the unit's
profile (`core/src/unit.rs`, one entry per unit):

| | NBT EVO | NBT |
| --- | --- | --- |
| Processor, builds | `arm…`, `NBTevo_…` | `x86`, `NBT_…` |
| Release | `platform=qnx6.5-armv7le` | `platform=qnx6.5-x86` |
| Plugin folder | `/opt/hmi/ID5/data/ro/Plugins`, remounted writable | `/var/opt/hmi/data/rw/Plugins`, writable |
| Capture shim | yes | no |

A build of one unit on the other's processor, or anything else, is refused
before any change. An NBT EVO without Wi-Fi Direct
(`/opt/conn/bin/wifidir_app`; the early software family) gets a note: the phone
app cannot connect to NBT Manager there.

For a first install on an NBT whose SSH is still off, choose
**NBT** as the head unit before Connect: the Enable SSH window then uses the
NBT network unlock ([Enabling SSH](#enabling-ssh)), finds the head unit
on `169.254.199.99` (ENET cable) or its network address, switches the connection
address to it, and connects. The built-in `169.254.199.119` is the NBT EVO's
address; if SSH is already on, the head-unit search finds the NBT's
address without the unlock.

The EntryNav2 answers at `169.254.1.0` on the ENET cable. When the chosen
unit's own address does not answer, Connect tries the other units' before it
searches or offers to enable SSH: an EntryNav2 is found with NBT EVO chosen.

### Pair a phone

On the NBT, **Pair a phone…** (next to Update) pairs without the car
screen (`core/src/pair.rs`, `core/src/ssh_pair.rs`, `src/pairing.rs`):

- Wi-Fi (iDrive's Wi-Fi access point on) or USB cable (Android).
- Runs the launcher's `--pair-phone wifi|usb --timeout 120` (manager
  `docs/original-nbt.md`); its lines drive the window: the Wi-Fi code as a QR
  code with the network name and key, seconds left, the USB phone, a phone's
  request (name, six-digit code) with Yes and No.
- The answer is a second command, `--pair-phone-answer <id> yes|no`; Stop
  sends SIGTERM to the first (`RESULT STOPPED`).
- The result says what to do: Wi-Fi off, USB only, busy, Update the manager.
- The Wi-Fi code holds the car's Wi-Fi key: it stays in the window. No
  output of `--pair-phone` is kept, logged, put in Collect everything or in an
  error text.
- The phone app's installer core has no pairing (its commands return only at
  their end, and their output goes to the details).

### Car screen

Test tools, NBT: whether NBT Manager uses the car screen, read after
Connect (`--display-status`) and kept in Collect everything. **Turn off**
(`--display-disable`, wins over everything), **Turn on** (`--display-enable`),
**Try again** after a failure (`--display-retry`; off stays off). A change
applies at the manager's next start: the installer offers to restart the head
unit (`core/src/screen.rs`).

<a id="entrynav2"></a>

## EntryNav2

A first beta. The EntryNav2 runs Linux; `uname -s` and the host name tell it
from the QNX units, `/etc/version` gives its software. Its profile:

| | EntryNav2 |
| --- | --- |
| Release | `platform=linux3.12-armv7hf` |
| Plugin folder | `/opt/hmi/data/ro/Plugins`, on `/`, remounted writable |
| Files and data | `/var/local/data/nbt-files`, `/var/local/data/nbt-manager` |
| System log, restart | `journalctl`, `systemctl` |

- **SSH must already be unlocked.** The installer cannot do it and offers no
  Enable SSH: the unlock is a paid service tied to the car's VIN. Enter the
  root password that came with it; none is built in.
- **Coding** is not read: `REMOTE_HMI`, `A4A` and `A4A_REMOTE_APPS` must be
  `aktiv` for App Manager to show in iDrive.
- Pairing without the car screen, the capture shim and the car screen setting
  do not apply.

## Coding for apps

iDrive loads the plugin only on a head unit coded for apps: HU_NBT
`REMOTE_HMI`, `A4A` and `A4A_REMOTE_APPS` set to `aktiv`. A Toyota GR Supra,
and a BMW or MINI without the Apps option, has them off; iDrive then refuses
the plugin without a message and App Manager never appears. Code them with
BimmerCode (expert mode) or E-Sys, then restart the head unit.

- **On every Connect** the installer reads the three values with iDrive's own
  coding shell (`/opt/sys/bin/sysetshellevo`: `dumpc`, read-only; through
  `on -f hu-omap` where SSH lands on `hu-jacinto`) and says whether the head
  unit is coded, with the BimmerCode or E-Sys steps when it is not. Where they
  cannot be read, an installed launcher's `--plugin-status` still tells a head
  unit that never loads the plugin.
- **Code for apps and Restore coding are off** (`core/src/coding.rs` `WRITES`,
  `js/coding.js` `CODING_WRITES`, phone `CODING_WRITES`). On the first car that
  ran Code for apps (GR Supra, NBTevo_T23235J) the values read back `aktiv`
  but were off after the restart, and BimmerCode found the head unit's coding
  faulty; its recovery repaired it. The likely cause: `setc` and `store`
  change the values without the checksum or signature that a diagnostic
  coding job writes with them. Both tools refuse before touching the head
  unit, and the phone's native core refuses a coding script that stores.
- **A head unit Code for apps ran on** (its backup
  `/var/opt/nbt-manager-coding/backup` is there) gets a note on Connect: check
  HU_NBT's coding with BimmerCode or E-Sys; BimmerCode's recovery repairs
  faulty coding. Once checked, **Coding checked** next to the note (asks
  first) deletes the installer's `/var/opt/nbt-manager-coding` folder, never
  the coding, and reads the coding again: the note is gone for the window and
  the phone alike. It runs while writes are off. The phone shows it with a
  core that sends `dismissible` in its `coding` event (`codingChecked` tool).

**On the NBT and the EntryNav2** the coding is not read (no NBT EVO coding shell).
Unless the installed launcher's `--plugin-status` says `loaded`, Connect gives
the hint; for the NBT: HU_NBT `A4A_REMOTE_APPS` or `REMOTE_HMI` set to `aktiv`, or
`TERMINAL_UI` coded.

The write path (backup of the values found, `setc` from `nicht_aktiv` to
`aktiv`, `store`, read-back; restore from the backup) and its tests stay, for
when a car run proves a write that survives a restart (manager
`docs/bench-checklist.md` 12b).

## Test tools

- **Collect everything:** one read-only report over SSH, saved as
  `collect-<time>.txt` in the logs folder. Each section has its command, output,
  standard error and exit status: `uname -a` and `mount`, the debug log,
  `sloginfo`, each application's log (`state/<app>/output.log.1` and
  `output.log`), `audioconn -l`, `pidin arg`, the process manager's overview, the
  capture shim's state and files, `ls -lR` of the manager's folders and
  `/dev/shmem`, and on the NBT the car screen setting. A section that fails or times out is noted and the others still
  run (`core/src/collect.rs`). Read a report before sharing it: the system log can
  hold phone names and Bluetooth or Wi-Fi addresses, and `pidin arg` the head
  unit's MAC address. On the EntryNav2 the commands are Linux's (`journalctl`,
  `ps`, `systemctl`).
- **Debug log:** switch it on (creates `manager/debug.log`), save it, or switch
  it off and delete it.
- **System log:** runs `sloginfo` on the head unit and saves it as
  `slog-<time>.log`. Works with or without NBT Manager installed.
- **Install test application v1** (NBT EVO): provisions the application `test`
  from the embedded signed package through the launcher's `--provision-app`. The
  head unit verifies it and refuses to replace an existing application.
- **Display test** (NBT): runs the installed launcher's
  `--display-probe` (read-only, no window; manager `docs/original-nbt.md`) and
  shows each line in the log. Exit 1: a step failed; 2: the display libraries
  are absent; 3: a call never returned (restart the head unit). A launcher
  without the verb says to Update. When it finds a usable window
  configuration, it offers a test picture (asks first, with a warning: if the
  display service fails, the screen may stay black until the head unit
  restarts): `--window --show --hold 3 --gradient 5`, red then a moving
  gradient, about 10 s. Then it asks what was seen (Yes, Only red, No).
  Collect everything adds the session's runs and the answer.
- **Car screen** (NBT): its state, with Turn off, Turn on or Try
  again ([Car screen](#car-screen)).
- **Shim on / Shim off** (NBT EVO): the capture shim.
- **Controller settings:** edit and write `manager/controller.conf` (prefilled
  with the documented defaults, `core/assets/controller.conf.example`), or remove
  it.
- **Restart the head unit:** runs `OnOffDSICommander appreset`, which restarts the
  whole head unit as switching the car off and on does. SSH goes down with it, so
  the installer disconnects; once the head unit is back, Connect offers to enable
  SSH again.
- **Remove NBT Manager:** after a confirmation, deletes `/var/opt/nbt-manager`,
  the applications' files on the hard disk (`/mnt/share/nbt-manager`) and the
  plugin folders `Plugins/NbtManager` and `Plugins/.NbtManager.setup` in the
  unit's plugin folder, nothing else. Running copies keep their open
  files until the reboot that unloads the plugin.

Logs and reports go to `Documents\NBT Manager logs` on Windows, else the
application data folder.

## Remote commands

Each remote command runs in a login shell (`/bin/sh -l -c '…'`), which has the
session's `PATH` and `LD_LIBRARY_PATH`. Commands use only the QNX shell's
built-ins (`echo`, `test`, `umask`, `:`) and `mkdir`, `cat`, `chmod`, `rm`,
`mount`, `sloginfo`, `OnOffDSICommander`, iDrive's coding shell
`sysetshellevo` and `on`, and contain no user input; the controller settings
and the coding shell's commands travel on standard input. The head unit has no `printf` and
no `rmdir`; a test keeps both out.

## Connection

The default address (`169.254.199.119`), port, user and root password are the
head unit's published defaults, built in (`core/src/lib.rs`); the password field
is plain text so it can be read and corrected. For the EntryNav2 the password
is empty until you enter yours. Passwords are never logged. Every
SSH host key is accepted without a prompt: the installer only talks to a head
unit on the car's own network, and a reflash changes the key. The key's SHA-256
fingerprint is logged.

**Open SSH terminal** (next to Connect) starts `ssh` from the PATH in a new
terminal with the connection settings (`-o HostKeyAlgorithms=+ssh-rsa -m
hmac-sha1`, host keys not recorded, `-p <port> <user>@<address>`). OpenSSH takes no
password argument, so the installer acts as ssh's askpass program
(`SSH_ASKPASS_REQUIRE=force`, OpenSSH 8.4 and later); an older ssh asks for it.
The fields are validated first (letters, digits, `.`, `-`, `_`; port 1–65535).
The terminal: Windows `start`; macOS Terminal, through a private `.command`
script that deletes itself (Terminal does not pass on the installer's
environment); Linux `x-terminal-emulator`, else the first of gnome-terminal,
konsole, xfce4-terminal, kitty, alacritty, foot, wezterm or xterm found.

**The head unit's sshd** predates rsa-sha2, hmac-sha2 and curve25519/ECDH; group
exchange is the only key exchange it shares with a modern client, and it may
answer with the 2048-bit group 14. The client therefore accepts groups from 2048
bits, as OpenSSH does, and appends HMAC-SHA1, the SHA-1 key exchanges and AES-CBC
after the modern algorithms. A test server configured the same way covers this.
After authentication the client probes `uname -s`, `uname -n` and the HMI
filesystem to distinguish `hu-omap` (which mounts `/opt/hmi`), `hu-jacinto` (which
sees `/net/hu-omap/opt/hmi`) and other QNX modules. When SSH lands on `hu-jacinto`
with `/net/hu-omap` reachable, remote commands run on the HMI processor via
`on -f hu-omap /bin/sh -l -c '…'`.

**Progress:** two bars over the log show the operation's steps and the current
step's bytes, speed and time left. Upload progress counts bytes written to the
SSH socket, not bytes queued.

**Debug log** (checkbox, off by default) shows each remote command (fixed commands
with generated paths, sizes, digests and the compatibility token) and, for a
failed step, its exit status, signal, output and error (up to 4 KiB, escaped),
plus host key and handshake errors. Detail is always recorded, so ticking it after
a failure shows what led there. While ticked, the log is also written to
`installer-<time>.log` in the logs folder.

## Enabling SSH

When the SSH connection cannot be opened (refused, unreachable or timed out), the
installer asks whether to enable SSH. Which method it offers depends on the head
unit chosen in the **Head unit** selector (for an NBT, choose
**NBT** before Connect; the EntryNav2 has [none](#entrynav2)):

- **NBT EVO**:
  1. It finds the vehicle gateway by HSFZ discovery (UDP 6811 broadcast). The
     gateway is a different module from the head unit.
  2. It relays between the gateway's port 6801 and the activation service
     (`wss://pretzel.bavarian-aa.uk:8443`), showing the service's status messages.
     It sends diagnostic commands to the vehicle; it does not record vehicle
     messages.
  3. It connects again.
  4. If the activation service cannot be reached or reports failure, and SSH
     still does not answer, an **Offline unlock** path exists as a separate,
     flash-writing fallback. It is **not offered automatically**: the only
     identifier that names the 007.xxx-vs-001_05x firmware family lives in
     `/opt/sys/etc/nbt_version.txt`, reachable only over SSH (i.e. after this
     unlock), so no pre-write diagnostic read can reliably confirm a unit is a
     supported 007.xxx one before the write. The automatic offer is therefore
     compiled out unless the crate is built with the `evo_offline_unlock`
     feature; the flash code and its guard stay compiled and tested either way.
     When the path does run (`core/src/evo_ssh.rs`, the same L3
     bootloader/SWDL path as `Xayanix/nbt-evo-ssh-unlocker`) it first reads the
     head unit's software build over the diagnostic link and **refuses, before
     anything is erased, unless it positively identifies a supported 007.xxx
     family** (`identify_family`; a 001_05x unit or an unreadable build is
     refused). A write is reported successful only after `checkMemory` confirms
     the image; if it does not, the transfer is retried while the bootloader
     session is open, and a write that still cannot be verified is reported as
     a failure that leaves the unit needing power and a retry — never as
     success, and never as "the configuration is intact" once the erase has
     run. On approval it enters the
     head unit's flash bootloader through the gateway, authenticates with the
     published L3 key (`27 11`/`27 12`) and writes a no-signature WOODOO file
     copy to `/fs/sda0/opt/sys/etc/starter.cfg`, then restarts the head unit.
     No pre-SSH offline method avoids touching `starter.cfg`; this uses our
     inetd-only variant from the research notes instead of the full debug
     package:
     `OPT_DEBUG` stays `STOP`, while only `devc-pty` and `inetd` move into the
     normal `ONOFF` package. Stock `/etc/inetd.conf` then starts sshd on 22 and
     telnetd on 23 as root with the head unit's root password; `qconn`, `srm`
     and the debug package stay off. It supports the NBT EVO **007.xxx**
     family (`007_001_016` / `030` / `039` / `049` / `051`); **do not use it on
     a 001_05x unit**, and it replaces the whole `starter.cfg`, so any earlier
     edit there (including NBT Manager's capture-shim `EnvFile`) is lost; use
     it on a stock 007.xxx unit. It is a persistent flash write (an interrupted
     write can leave the unit unable to boot), so the window requires ticking an
     explicit acknowledgement before **Unlock offline** becomes clickable.
     Before opening the gateway connection the installer re-checks the embedded
     container's SHA-256, target path and package layout (and refuses anything
     else). The phone app still uses
     the online-service path only.

- **NBT** (`core/src/original_ssh.rs`): no online service is contacted.
  The NBT's diagnostic service (`NbtDiagHuHighApp`) has a race between
  checking the signature of `/dev/shmem/tunneling` and running that file through
  its root shell (CVE-2018-9322). On approval the installer:
  1. Looks for the NBT diagnostic service on TCP/6801: the configured
     address, its fixed `169.254.199.99` (ENET cable) and `192.168.0.1` (USB
     Ethernet) addresses, and addresses on networks a vehicle gateway answered
     on. A read-only `FDEE 35` (READ_FILE) probe confirms it.
  2. If SSH already answers at that address, uses it without changing anything.
     Otherwise it runs BMW's signed `STEUERN_FIX_SDARS_TRANSPORTMODE_OFF` job
     while a second diagnostic connection rewrites `/dev/shmem/tunneling`
     (`34`/`36`/`37` against `34`): the signature checks the in-memory copy, the
     root shell runs the rewritten file. The payload starts the stock
     `/bin/inetd` (SSH on 22, telnet on 23) and `/bin/qconn` on 8000.
  3. Updates the address to the diagnostic target and connects.

  The unlock opens SSH/telnet/qconn as root until the head unit restarts. It
  writes nothing to flash; `/dev/shmem/tunneling`, `temp.scr` and `output.txt`
  disappear on restart. If the race misses, the signed diagnostic job runs
  normally and may set the head unit's `SDARS_TRANSPORT_MODE` to `0`. The
  NBT's final release (`NBT_O16255A`) still has this diagnostic path.
  The phone app still uses the online-service path only.

When the online service fails on an NBT EVO, the installer offers the offline
flash unlock above; declining it leaves SSH off. On the phone the offline
unlock is not offered yet, and the installer says the online service is known
to work on NBT EVO only and that an NBT must be selected as the head
unit and connected again.

Service messages the installer does not know (tag 0x84 since 2026-11) are
skipped; an error that follows names their tag and size, never their content.
If activation ends with a protocol or transport error, the installer keeps the
error and checks whether SSH became reachable anyway; an explicit negative result
stops the attempt. Failures after the connection opens (handshake,
authentication) never offer activation.

**Gateway discovery** (`core/src/discovery.rs`) sends the request from every local
IPv4 address (including link-local ones), each to its own subnet's broadcast and
to `255.255.255.255`, plus once from an unbound socket to `169.254.255.255`.
Windows sends a limited broadcast out of one interface only, and a car that took a
DHCP address from a Wi-Fi ENET adapter keeps it after the adapter is unplugged and
answers only on that subnet. Answers are merged by VIN, so one car answering on
two subnets is one gateway. **Connection settings → Gateway** skips the search
and uses the typed unicast IPv4 address.

**Head-unit search** (`core/src/sweep.rs`): behind a Wi-Fi ENET adapter the
computer gets a DHCP address from the adapter and loses its `169.254` address, so
the built-in head-unit address is unreachable, while the head unit itself takes a
DHCP address on the adapter's network. When the configured address does not
answer, the installer searches for the SSH port on the networks a vehicle gateway
answered on, leaving out this device's own addresses and the gateways (which
refuse SSH, and must not be offered the password). When more than one address
answers, each candidate is probed so `hu-omap` (the HMI processor) is preferred
over `hu-jacinto` and other QNX modules. Only those networks are searched; the link-local `/16` is too
large, so the built-in address covers the cable. The search runs before the
Enable SSH offer, since SSH is often already on, and again after enabling it.
Without a `169.254` address (a phone, or a computer behind the adapter), the
built-in address is not tried; after enabling SSH the search repeats every 2
seconds for up to 60 seconds. When nothing is found and the configured address is
link-local while this computer has none, the log and the Enable SSH window give
the addresses to set. Diagnostic Wi-Fi adapters (MHD's, ESP32-based, `192.168.4.1`)
are not bridges: they answer HSFZ discovery themselves and relay port 6801 to the
gateway, so enabling SSH works through them but the head unit never appears on
their network. The installer knows MHD's by its own channel (TCP 5377 at the
gateway address, `sweep::diagnostic_relay`) and stops before offering to enable
SSH; a relay it does not know ends after the search instead. Either way the log
says so and the phone names the case (`installer.adapterNoSsh`).

## On a phone

The NBT Manager phone app (`NBTFoundry/mobile-app`, module `car-install`) runs the
same core over a Wi-Fi ENET adapter, or over the ENET cable on a USB Ethernet
adapter with the phone's Ethernet sharing (tethering) on: the car has no DHCP
server and Android takes no link-local address, so the phone serves the
addresses and the car's modules take theirs from it; its
`scripts/build-installer-core.sh` builds
the library from this workspace. By hand, with the Android NDK and `cargo-ndk`
(`rustup target add aarch64-linux-android`):

```sh
cargo ndk -t arm64-v8a -P 29 build -p nbt-installer-mobile --release --locked
cargo build -p nbt-installer-mobile   # host build: the binding is read from it
cargo run -p nbt-installer-mobile --features bindgen --bin uniffi-bindgen -- \
  generate --library target/debug/libnbt_installer.so --language kotlin --out-dir <dir>
```

The release library is stripped of the metadata the binding is generated from; a
host debug build carries the same interface.

The `target` event carries the unit read (`platform`: `qnx6.5-armv7le` or
`qnx6.5-x86`), and `release_file` / `prepareRelease` the release's. The native
core refuses another unit's release before sending anything (error `platform`).

The phone app is not rebuilt for a manager release. Its store build embeds the
manager's public key and no release (`NBT_MANAGER_PUBLIC_KEY` alone); the app
downloads the release, and `release_file` takes it when it verifies with that
key. `install_file` and `update_file` then send the file, which is read where
it lies. Beside an embedded release (a kit build), a file must also be for the
same head units and not older. A build without the key takes none.

A phone cannot rely on routes: the adapter's Wi-Fi has no internet, so Android
either keeps mobile data as the default network and sends car traffic there, or
makes the adapter's Wi-Fi the default and loses the internet. The app therefore
passes `Networks`: the car network's handle (`Network.getNetworkHandle()`: the
adapter's Wi-Fi, or the cable's Ethernet) and addresses, and the mobile-data
handle. `net.rs` ties every car socket to the
first with `android_setsocknetwork`, and the activation service's socket to the
second, resolving its name there with `android_getaddrinfofornetwork`. Gateway
discovery and the head-unit search then use only the car network's addresses.
A computer sets nothing and keeps the system's routes.

## License

Copyright (c) 2026 Fabien Poussin. The desktop installer, its tests, build scripts and documentation are licensed under **GPL-3.0-or-later**; see [LICENSE](LICENSE).

Original NBTFoundry logos, artwork and screenshots are under **MPL-2.0**, including copies in other NBTFoundry repositories. Third-party code, fonts, game data and their notices retain their own terms. Copyright permission for artwork does not grant trademark rights or imply endorsement by BMW AG or id Software.

See [legal/README.md](legal/README.md) for third-party license notices.

The shared Rust core (`core/`) and mobile bindings (`mobile/`) are **MPL-2.0**, including their tests and build scripts; their directories contain the applicable LICENSE. This lets the MPL-licensed phone app use the same core.

## Phone installer actions

The phone app keeps the compiled Rust transport and coding mechanics. Its
commands, coding definitions, workflows and result checks are the signed
JavaScript package built from `js/` and attached to full installer releases.
See [the implementation plan](docs/downloadable-core-plan.md) for the interface
and rollout requirements. `program.platforms` lists the units a core installs
on; the host passes the target event's platform to `connected(platform)` (none:
NBT EVO). On the NBT, `connected` reads the car screen setting and the
tools `screenStatus`, `screenOn`, `screenOff` and `screenRetry` change it; each
emits `{type: 'carScreen', state: 'on'|'off'|'trying'|'failed', version?,
reason?, text}`, a change also `restartNeeded`. `js/actions.test.mjs` checks the core's units against
`core/src/unit.rs`.

```sh
node --test js/*.test.mjs
node js/build.mjs dist/installer-core.js
python3 tools/core_package.py dist/installer-core.js dist/nbt-installer-core-X.Y.Z.nbtc \
  --version X.Y.Z --key /path/to/installer-core-private.pem
```

The package uses `NBTCORE1`, a bounded manifest and a UTF-8 JS payload, signed
with RSA-3072 / SHA-256 PKCS#1 v1.5. The public half is
`release/installer-core-public.pem`. CI uses `INSTALLER_CORE_SIGNING_KEY` (base64
PEM) only in the protected `release` environment for `v*` tags. It checks the key
pair before signing. The manager key separately verifies manager releases.
Native interface version 1 streams verified release components without copying
them through JS. New incompatible native interfaces require a phone store build.
