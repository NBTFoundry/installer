// SPDX-License-Identifier: MPL-2.0
//! Bench and in-car test tools: fixed remote commands for the debug log, the
//! test application, the controller configuration and complete removal.
//! Commands use only what the head unit's minimal image is known to have:
//! the QNX shell's built-ins (echo, test, umask, :), cat, chmod, rm, mount,
//! sloginfo and OnOffDSICommander, as typed in an SSH session (ssh.rs runs
//! each in a login shell); the coding tools add iDrive's coding shell and
//! `on` (coding.rs).
//! It has no printf (the first in-car install failed on it). Each is used as
//! the QNX 6.5 utility reference documents it. That reference does not say
//! whether `rm -f` exits 0 when a file is missing, so no command depends on
//! rm's exit status: `test ! -e` checks the result instead.
//! Every command is a constant or built only from validated values; nothing
//! typed by the user reaches a shell except the controller configuration,
//! which travels on standard input after validation.
//! Paths that differ between head units come from their profile (unit.rs).

use crate::unit::Profile;

pub const VAR_OPT: &str = "/var/opt";
pub const ROOT: &str = "/var/opt/nbt-manager";
/// Makes the iDrive plugin folder writable where it is mounted read-only at
/// boot (NBT EVO, EntryNav2), run on the processor SSH lands on: QNX 6.5
/// `mount -u` (remount) with `-w` (read/write), Linux's `mount -o remount,rw`. Install and removal run it first, every
/// time; remounting an already writable partition changes nothing. `None`: the
/// unit's plugin folder is always writable.
pub fn remount(unit: &Profile) -> Option<String> {
    unit.partition
        .map(|partition| format!("{} {partition} && echo OK", unit.system.writable))
}

/// Puts the partition back to read-only, as it is after boot: install and
/// removal run it last, whether they succeeded or not.
pub fn remount_read_only(unit: &Profile) -> Option<String> {
    unit.partition
        .map(|partition| format!("{} {partition} && echo OK", unit.system.read_only))
}

/// Tightens an overly permissive root-owned Plugins directory (left `0777` by
/// third-party installers) to `0755` without following symlinks.
pub fn tighten_plugins(unit: &Profile) -> String {
    let plugins = unit.plugins();
    format!("if test ! -L {plugins} && test -d {plugins}; then chmod 755 {plugins}; fi; echo OK")
}

/// The capture shim's folder before dev105, on a unit with the shim.
pub fn capture(unit: &Profile) -> Option<String> {
    unit.capture
        .then(|| format!("{}/NbtCapture", unit.hmi_root))
}

/// The capture shim since dev105, next to iDrive's environment file.
pub const CAPTURE_SHIM: &str = "/var/opt/nbt-manager/state/manager/libnbt-capture.so";
/// Tightens an overly permissive `/var/opt` parent directory (e.g. `0777` or
/// non-root group-writable) to `0755` without following symlinks so
/// `nbt_fs_setup_root` accepts `/var/opt/nbt-manager`'s parent.
pub const TIGHTEN_VAR_OPT: &str =
    "if test ! -L /var/opt && test -d /var/opt; then chmod 755 /var/opt; fi; echo OK";
pub const LAUNCHER: &str = "/var/opt/nbt-manager/manager/nbt-manager-launcher";
/// The test application's id; the kit embeds its first package.
pub const TEST_APP: &str = "test";
pub const CONFIG_MAX: usize = 1024;
/// The documented controller settings, prefilled in the editors.
pub const CONFIG_EXAMPLE: &str = include_str!("../assets/controller.conf.example");
/// debug.log and debug.log.1, each at most 128 KiB plus a few lines.
pub const LOG_MAX: usize = 300 * 1024;
/// `sloginfo` text: the car's slogger keeps a 1 MiB binary buffer
/// (`slogger -s 1024k`), which printed as 5.2 MB of text in the inventory.
pub const SYSTEM_LOG_MAX: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    LogOn,
    LogOff,
    FetchLog,
    /// The QNX system log (slog) of the iDrive processor, where iDrive and
    /// other plugins such as NBT-AAD write.
    FetchSystemLog,
    ProvisionTestApp,
    WriteConfig(String),
    RemoveConfig,
    /// Removes the manager and its plugin; [`remount`] runs first and
    /// [`remount_read_only`] last where the unit has them (see `ssh.rs`).
    RemoveAll,
    /// Restarts the whole head unit (`System::restart`), as switching
    /// the car off and on does; SSH switches off, except on the EntryNav2.
    /// Not an iDrive-only restart.
    RestartIdrive,
    /// Experimental: restarts only iDrive's program (HmiMain3D) through the
    /// process manager, keeping SSH up (docs/hmi-restart.md).
    RestartHmiOnly,
    /// Restarts iDrive with the capture shim now and checks that it loaded the
    /// shim and keeps running (docs/hmi-restart.md). The manager otherwise
    /// arms and keeps the shim by itself.
    TryShim,
    /// Turns the automatic shim on again (after it failed or was turned off),
    /// or off.
    Shim(bool),
    /// NBT: the installed launcher's display probe
    /// (`--display-probe`), its lines shown as they come and kept for
    /// Collect everything.
    DisplayTest,
    /// NBT, after a display test that found a usable window
    /// configuration and the user's go: a red window shown on the car screen,
    /// then a moving gradient, about 10 s (`--window --show`).
    DisplayPicture,
    /// What the user saw of the test picture, kept with the display test for
    /// Collect everything. Nothing runs on the head unit.
    DisplaySeen(Seen),
    /// NBT: reads or switches whether NBT Manager uses the car
    /// screen (screen.rs); the launcher prints the state that holds after.
    CarScreen(crate::screen::Request),
    /// One read-only report of what a car run needs (collect.rs): the logs
    /// (the applications' too), the audio connections, the processes and the
    /// manager's files.
    CollectAll,
    /// Switches on the coding values iDrive needs for apps (coding.rs), after
    /// saving those found; a head unit restart applies them.
    CodeForApps,
    /// Puts back the coding values saved before the first CodeForApps.
    RestoreCoding,
    /// The owner checked the head unit's coding after an earlier Code for
    /// apps (coding.rs `CHECK`): deletes the installer's own coding backup
    /// (`coding::BACKUP_DIR`) so the note stops. Never touches the coding, so
    /// it runs while coding writes are off.
    CodingChecked,
    /// Removes a third-party plugin or companion install inspected by `third_party`.
    RemoveThirdParty(String),
    /// Removes multiple third-party plugins and companions in one operation.
    CleanThirdParty(Vec<String>),
}

/// What the user saw of the display test's picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The red screen, then the moving gradient.
    Both,
    OnlyRed,
    Nothing,
}

impl Seen {
    /// For the log and Collect everything.
    pub fn describe(self) -> &'static str {
        match self {
            Seen::Both => "a red screen, then a moving gradient",
            Seen::OnlyRed => "only the red screen",
            Seen::Nothing => "neither the red screen nor the gradient",
        }
    }
}

/// What the display test asks next (ssh.rs `Event::Display`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayNext {
    /// The read-only run found a usable window configuration: offer the test
    /// picture, after a confirmation.
    Picture,
    /// The test picture ran: ask what was seen.
    Seen,
}

/// The display probe's options for the test picture: red for 3 s, then 5 s of
/// a moving gradient (manager docs/original-nbt.md "Display probe").
const DISPLAY_PICTURE: &str = "--window --show --hold 3 --gradient 5";

/// Whether a read-only display probe ended well and found an EGL configuration
/// that can make a window (`CONFIGS <n> window=<n> lock=<n>`, `RESULT OK`).
pub fn display_window_usable(stdout: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stdout);
    let lines = || text.lines().map(|line| line.trim_end_matches('\r'));
    let windows = lines().find_map(|line| {
        line.strip_prefix("CONFIGS ")?
            .split(' ')
            .find_map(|field| field.strip_prefix("window="))?
            .parse::<u32>()
            .ok()
    });
    windows.is_some_and(|count| count > 0) && lines().any(|line| line == "RESULT OK")
}

/// The remote command for an action on `unit`, as typed in an SSH session
/// (`ssh.rs` runs it in a login shell), or None for ProvisionTestApp (see
/// `provision`), the actions with their own commands, and those `unit` lacks.
pub fn command(action: &Action, unit: &Profile) -> Option<String> {
    let manager = format!("{ROOT}/manager");
    let plugins = unit.plugins();
    Some(match action {
        Action::LogOn => format!(
            "umask 077; test -d {manager} || exit 3; : >> {manager}/debug.log && chmod 600 {manager}/debug.log && echo OK"
        ),
        Action::LogOff => format!(
            "test -d {manager} || exit 3; rm -f {manager}/debug.log {manager}/debug.log.1; test ! -e {manager}/debug.log && test ! -e {manager}/debug.log.1 && echo OK"
        ),
        Action::FetchLog => format!(
            "test -f {manager}/debug.log || test -f {manager}/debug.log.1 || exit 4; cat {manager}/debug.log.1 {manager}/debug.log 2>/dev/null; exit 0"
        ),
        Action::FetchSystemLog => unit.system.log.into(),
        Action::WriteConfig(_) => format!(
            "umask 077; test -d {manager} || exit 3; rm -f {manager}/controller.conf; test ! -e {manager}/controller.conf && cat > {manager}/controller.conf && chmod 600 {manager}/controller.conf && echo OK"
        ),
        Action::RemoveConfig => format!(
            "test -d {manager} || exit 3; rm -f {manager}/controller.conf; test ! -e {manager}/controller.conf && echo OK"
        ),
        // What runs is asked to end first (launchers from 0.54.3; an older one refuses the
        // verb): an application's host wrote into the folder while it was removed, and rm
        // failed (NBT, simulator), or ran on without its files (EntryNav2). The plugin keeps
        // its open files until the reboot that unloads it.
        // Only a launcher that installed the capture shim is asked to remove it: an
        // older one rejects --remove-capture (exit 2), which would block the removal.
        // With the shim present but no launcher, nothing is removed (starter.cfg
        // still names the shim). The EntryNav2's ROOT is a mount of its data
        // folder: released first, though the running manager still uses it.
        Action::RemoveAll => {
            let files = unit.files;
            let (release, data, gone, left) = match unit.data {
                Some(data) => (
                    format!("umount -l {ROOT} 2>/dev/null; "),
                    format!(" {data}"),
                    format!(" && test ! -e {data}"),
                    format!(" || test -e {data}"),
                ),
                None => Default::default(),
            };
            let gone_files =
                format!("{plugins}/NbtManager {plugins}/.NbtManager.setup {ROOT} {files}{data}");
            // Grouped: nothing of it may run when the shim could not be removed.
            let clear = format!(
                "{release}rm -rf {gone_files}; if test -e {ROOT} || test -e {files}{left}; then sleep 1; rm -rf {gone_files}; fi"
            );
            let gone = format!(
                "test ! -e {ROOT} && test ! -e {files}{gone} && test ! -e {plugins}/NbtManager && test ! -e {plugins}/.NbtManager.setup"
            );
            let stop = format!("{LAUNCHER} --stop-all >/dev/null 2>&1; ");
            match capture(unit) {
                Some(capture) => format!(
                    "{stop}(test ! -e {capture} -a ! -e {CAPTURE_SHIM} || {LAUNCHER} --remove-capture >/dev/null) && {{ {clear}; }} && {gone} && test ! -e {capture} && echo REMOVED"
                ),
                None => format!("{stop}{clear}; {gone} && echo REMOVED"),
            }
        }
        Action::RestartIdrive => unit.system.restart.into(),
        Action::RestartHmiOnly => format!("{LAUNCHER} --restart-hmi"),
        Action::TryShim | Action::Shim(_) if !unit.capture => return None,
        Action::TryShim => format!("{LAUNCHER} --try-shim"),
        Action::Shim(on) => {
            format!("{LAUNCHER} --shim {}", if *on { "on" } else { "off" })
        }
        // Read-only, no window (manager docs/original-nbt.md "Display
        // probe"): exit 0 done, 1 a step failed, 2 libraries absent, 3 a call
        // never returned. No launcher: exit 4. A launcher without the verb
        // exits 2 and prints nothing.
        Action::DisplayTest | Action::DisplayPicture if !unit.screen_switch => return None,
        Action::DisplayTest => format!("test -x {LAUNCHER} || exit 4; {LAUNCHER} --display-probe"),
        Action::DisplayPicture => {
            format!("test -x {LAUNCHER} || exit 4; {LAUNCHER} --display-probe {DISPLAY_PICTURE}")
        }
        Action::CarScreen(_) if !unit.screen_switch => return None,
        Action::CarScreen(request) => crate::screen::command(*request),
        Action::ProvisionTestApp
        | Action::DisplaySeen(_)
        | Action::CollectAll
        | Action::CodeForApps
        | Action::RestoreCoding
        | Action::CodingChecked
        | Action::RemoveThirdParty(_)
        | Action::CleanThirdParty(_) => return None,
    })
}

/// What a successful command prints on standard output.
pub fn expected(action: &Action) -> &'static [u8] {
    match action {
        Action::RemoveAll => b"REMOVED\n",
        Action::ProvisionTestApp => b"PROVISIONED\n",
        Action::FetchLog
        | Action::FetchSystemLog
        | Action::RestartIdrive
        | Action::RestartHmiOnly
        | Action::TryShim
        | Action::Shim(_)
        | Action::DisplayTest
        | Action::DisplayPicture
        | Action::CarScreen(_) => b"",
        _ => b"OK\n",
    }
}

/// For the launcher's step-by-step tools: the line start that means success.
/// Their lines are shown as details, whatever the outcome.
pub fn marker(action: &Action) -> Option<&'static [u8]> {
    match action {
        Action::RestartHmiOnly => Some(b"HMI_RESTART OK "),
        Action::TryShim => Some(b"SHIM_TRIAL OK "),
        Action::Shim(true) => Some(b"SHIM ON "),
        Action::Shim(false) => Some(b"SHIM OFF "),
        _ => None,
    }
}

fn token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}

fn sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The launcher command that provisions the test application.
pub fn provision(compat: &str, key: usize, package: usize, sha256: &str) -> Option<String> {
    if !token(compat, 48)
        || key == 0
        || key > 16384
        || package == 0
        || package > 64 * 1024 * 1024 + 4096
        || !sha256_hex(sha256)
    {
        return None;
    }
    Some(format!(
        "{LAUNCHER} --provision-app {TEST_APP} {compat} {key} {package} {sha256}"
    ))
}

/// A controller configuration the GUI can parse: the NBTCTL1 tag, Unix line
/// endings, printable ASCII, at most CONFIG_MAX bytes. The GUI checks the keys
/// and values and falls back to defaults (with a notice) if they are wrong.
pub fn valid_config(text: &str) -> bool {
    text.len() <= CONFIG_MAX
        && text.starts_with("NBTCTL1\n")
        && text.ends_with('\n')
        && text
            .bytes()
            .all(|b| b == b'\n' || (0x20..0x7f).contains(&b))
}

/// A message for a failed action, from its exit status and standard error.
/// The launcher's message is the last line: the login profile prints first.
pub fn failure(action: &Action, exit: Option<u32>, errors: &[u8]) -> &'static str {
    let errors = errors
        .split(|&b| b == b'\n')
        .rev()
        .find(|line| !line.is_empty())
        .unwrap_or(&[]);
    match (action, exit) {
        (Action::DisplayTest | Action::DisplayPicture, Some(4)) => {
            "NBT Manager is not installed on this head unit."
        }
        (Action::DisplayTest | Action::DisplayPicture, Some(3)) => {
            "The display test stopped: a call to the head unit's display libraries never returned. Restart the head unit before running it again. Its lines are above and in Collect everything."
        }
        (_, Some(3)) => "NBT Manager is not installed on this head unit.",
        (Action::FetchLog, Some(4)) => {
            "There is no debug log on the head unit. Switch it on first."
        }
        (Action::ProvisionTestApp, _) if errors == b"application already provisioned" => {
            "The test application is already installed: uninstall it in the manager first (hold its name, then Uninstall)."
        }
        (Action::ProvisionTestApp, _) if errors == b"manager operation is in progress" => {
            "NBT Manager is open on the car. Close it (back to the iDrive menu), then try again."
        }
        (Action::ProvisionTestApp, _) if errors == b"manager update awaiting confirmation" => {
            "The manager update is not confirmed yet. Open NBT Manager on the car, keep it open for 10 seconds, close it, then try again."
        }
        (Action::ProvisionTestApp, _) if errors.starts_with(b"manager layout missing") => {
            "Install NBT Manager first."
        }
        (Action::ProvisionTestApp, _) if errors.starts_with(b"package signature") => {
            "The head unit rejected the test package (signature, id, compatibility or digest)."
        }
        (Action::RemoveAll, _) => "Removal failed; the head unit's error is in the debug log.",
        (Action::RestartHmiOnly, _) => {
            "The iDrive-only restart did not complete; its steps are in the details."
        }
        (Action::TryShim, _) => "The shim trial did not pass; its steps are in the details.",
        (Action::Shim(_), _) => "The head unit refused; the reason is in the details.",
        (Action::DisplayTest | Action::DisplayPicture, Some(2)) => {
            "The display test stopped: graphics libraries it needs are missing on the head unit. Its lines are above and in Collect everything."
        }
        (Action::DisplayTest | Action::DisplayPicture, _) => {
            "The display test did not pass. Its lines are above and in Collect everything."
        }
        (Action::RemoveThirdParty(_), _) => "Removal failed; see the details.",
        (Action::CleanThirdParty(_), _) => "Cleanup failed; see the details.",
        _ => "The head unit reported an error.",
    }
}

pub fn done(action: &Action, bytes: usize) -> String {
    match action {
        Action::LogOn => "Debug log on. The manager logs from its next start; the iDrive entry from its next selection.".into(),
        Action::LogOff => "Debug log off; both log files removed.".into(),
        Action::FetchLog => format!("Fetched {bytes} bytes of debug log."),
        Action::FetchSystemLog => format!("Fetched {bytes} bytes of system log."),
        Action::ProvisionTestApp => "Test application v1 installed. It appears in NBT Manager's list.".into(),
        Action::WriteConfig(_) => "controller.conf written. It applies the next time the manager opens.".into(),
        Action::RemoveConfig => "controller.conf removed; defaults apply from the next start.".into(),
        Action::RemoveAll => "NBT Manager and its iDrive plugin were removed. Switch the car off and on to unload the plugin.".into(),
        Action::RestartIdrive => "The head unit is restarting (the whole system): the screen goes dark and the installer disconnects.".into(),
        Action::RestartHmiOnly => "iDrive restarted on its own; the installer stayed connected.".into(),
        Action::TryShim => "iDrive ran 20 s with the shim; it keeps it for the next starts.".into(),
        Action::Shim(true) => "Shim on: iDrive loads it at its next start and keeps it after 60 s of running.".into(),
        Action::Shim(false) => "Shim off: iDrive starts without it from its next start.".into(),
        Action::DisplayTest => "Display test passed. Its lines are above and in Collect everything.".into(),
        Action::DisplayPicture => "The test picture ran and the screen went back to iDrive. Its lines are above and in Collect everything.".into(),
        Action::DisplaySeen(seen) => format!("Noted for Collect everything: you saw {}.", seen.describe()),
        Action::CarScreen(crate::screen::Request::Status) => "Car screen setting read.".into(),
        Action::CarScreen(crate::screen::Request::On) => "Car screen turned on: NBT Manager uses it from its next start. Restarting the head unit applies it now.".into(),
        Action::CarScreen(crate::screen::Request::Off) => "Car screen turned off: NBT Manager runs without it from its next start. Restarting the head unit applies it now.".into(),
        Action::CarScreen(crate::screen::Request::Retry) => "NBT Manager tries the car screen again at its next start. Restarting the head unit applies it now.".into(),
        Action::CollectAll => format!("Collected {bytes} bytes: logs (the applications' too), audio connections, processes and the manager's files."),
        Action::CodeForApps => "Coded for apps: REMOTE_HMI, A4A and A4A_REMOTE_APPS are aktiv. Restart the head unit: iDrive applies coding when it starts, then App Manager appears.".into(),
        Action::RestoreCoding => "Coding restored to the values found before the installer changed it. Restart the head unit to apply it.".into(),
        Action::CodingChecked => "Note removed: the installer deleted its record of Code for apps. The coding did not change.".into(),
        Action::RemoveThirdParty(id) => format!("Removed {id}."),
        Action::CleanThirdParty(_) => "Removed third-party files.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit::{ENTRYNAV2, EVO, ORIGINAL_NBT};

    #[test]
    fn commands_are_fixed_and_quoted_once() {
        for action in [
            Action::LogOn,
            Action::LogOff,
            Action::FetchLog,
            Action::WriteConfig("x".into()),
            Action::RemoveConfig,
            Action::RemoveAll,
        ] {
            let command = command(&action, &EVO).unwrap();
            // ssh.rs quotes each command once for the login shell.
            assert!(!command.contains('\''), "{command}");
        }
        // The configuration text never appears in the command.
        assert!(
            !command(&Action::WriteConfig("NBTCTL1\nrelease=1\n".into()), &EVO)
                .unwrap()
                .contains("release")
        );
        assert!(command(&Action::ProvisionTestApp, &EVO).is_none());
        // Coding checked runs coding.rs's own command (ssh.rs), never one of these.
        assert!(command(&Action::CodingChecked, &EVO).is_none());
        assert!(done(&Action::CodingChecked, 0).contains("The coding did not change"));
        assert_eq!(
            command(&Action::RestartIdrive, &EVO).unwrap(),
            "OnOffDSICommander appreset"
        );
        assert_eq!(
            command(&Action::RestartHmiOnly, &EVO).unwrap(),
            "/var/opt/nbt-manager/manager/nbt-manager-launcher --restart-hmi"
        );
        assert_eq!(
            command(&Action::TryShim, &EVO).unwrap(),
            "/var/opt/nbt-manager/manager/nbt-manager-launcher --try-shim"
        );
        assert_eq!(
            command(&Action::Shim(false), &EVO).unwrap(),
            "/var/opt/nbt-manager/manager/nbt-manager-launcher --shim off"
        );
        // The iDrive processor's slog, printed to standard output; it reads nothing.
        assert_eq!(command(&Action::FetchSystemLog, &EVO).unwrap(), "sloginfo");
        assert_eq!(expected(&Action::FetchSystemLog), b"");
        // js/actions.test.mjs looks for these three commands here, and runs them.
        assert_eq!(
            command(&Action::RemoveAll, &EVO).unwrap(),
            "/var/opt/nbt-manager/manager/nbt-manager-launcher --stop-all >/dev/null 2>&1; (test ! -e /opt/hmi/ID5/data/ro/NbtCapture -a ! -e /var/opt/nbt-manager/state/manager/libnbt-capture.so || /var/opt/nbt-manager/manager/nbt-manager-launcher --remove-capture >/dev/null) && { rm -rf /opt/hmi/ID5/data/ro/Plugins/NbtManager /opt/hmi/ID5/data/ro/Plugins/.NbtManager.setup /var/opt/nbt-manager /mnt/share/nbt-manager; if test -e /var/opt/nbt-manager || test -e /mnt/share/nbt-manager; then sleep 1; rm -rf /opt/hmi/ID5/data/ro/Plugins/NbtManager /opt/hmi/ID5/data/ro/Plugins/.NbtManager.setup /var/opt/nbt-manager /mnt/share/nbt-manager; fi; } && test ! -e /var/opt/nbt-manager && test ! -e /mnt/share/nbt-manager && test ! -e /opt/hmi/ID5/data/ro/Plugins/NbtManager && test ! -e /opt/hmi/ID5/data/ro/Plugins/.NbtManager.setup && test ! -e /opt/hmi/ID5/data/ro/NbtCapture && echo REMOVED"
        );
    }

    #[test]
    fn each_unit_has_its_own_folders() {
        assert_eq!(
            remount(&EVO).unwrap(),
            "mount -uw /net/hu-omap/fs/sda0 && echo OK"
        );
        assert_eq!(
            remount_read_only(&EVO).unwrap(),
            "mount -ur /net/hu-omap/fs/sda0 && echo OK"
        );
        assert_eq!(
            tighten_plugins(&EVO),
            "if test ! -L /opt/hmi/ID5/data/ro/Plugins && test -d /opt/hmi/ID5/data/ro/Plugins; then chmod 755 /opt/hmi/ID5/data/ro/Plugins; fi; echo OK"
        );
        // The NBT: a writable plugin folder, no capture shim.
        assert!(remount(&ORIGINAL_NBT).is_none() && remount_read_only(&ORIGINAL_NBT).is_none());
        assert!(capture(&ORIGINAL_NBT).is_none());
        assert_eq!(
            command(&Action::RemoveAll, &ORIGINAL_NBT).unwrap(),
            "/var/opt/nbt-manager/manager/nbt-manager-launcher --stop-all >/dev/null 2>&1; rm -rf /var/opt/hmi/data/rw/Plugins/NbtManager /var/opt/hmi/data/rw/Plugins/.NbtManager.setup /var/opt/nbt-manager /mnt/share/nbt-manager; if test -e /var/opt/nbt-manager || test -e /mnt/share/nbt-manager; then sleep 1; rm -rf /var/opt/hmi/data/rw/Plugins/NbtManager /var/opt/hmi/data/rw/Plugins/.NbtManager.setup /var/opt/nbt-manager /mnt/share/nbt-manager; fi; test ! -e /var/opt/nbt-manager && test ! -e /mnt/share/nbt-manager && test ! -e /var/opt/hmi/data/rw/Plugins/NbtManager && test ! -e /var/opt/hmi/data/rw/Plugins/.NbtManager.setup && echo REMOVED"
        );
        for action in [Action::TryShim, Action::Shim(true), Action::Shim(false)] {
            assert!(command(&action, &ORIGINAL_NBT).is_none());
            assert!(command(&action, &EVO).is_some());
        }
        // The display test is the NBT's.
        assert!(command(&Action::DisplayTest, &EVO).is_none());
        let display = command(&Action::DisplayTest, &ORIGINAL_NBT).unwrap();
        assert_eq!(
            display,
            "test -x /var/opt/nbt-manager/manager/nbt-manager-launcher || exit 4; /var/opt/nbt-manager/manager/nbt-manager-launcher --display-probe"
        );
        assert!(!display.contains('\''));
        assert!(failure(&Action::DisplayTest, Some(2), b"").contains("libraries"));
        assert_eq!(
            failure(&Action::DisplayTest, Some(4), b""),
            "NBT Manager is not installed on this head unit."
        );
        assert!(failure(&Action::DisplayTest, Some(3), b"").contains("never returned"));
        // The test picture: red, then the gradient, shown on the screen.
        assert_eq!(
            command(&Action::DisplayPicture, &ORIGINAL_NBT).unwrap(),
            format!("{display} --window --show --hold 3 --gradient 5")
        );
        assert!(command(&Action::DisplayPicture, &EVO).is_none());
        assert!(command(&Action::DisplaySeen(Seen::Both), &ORIGINAL_NBT).is_none());
        let status = Action::CarScreen(crate::screen::Request::Status);
        assert!(command(&status, &EVO).is_none());
        assert!(
            command(&status, &ORIGINAL_NBT)
                .unwrap()
                .ends_with(" --display-status")
        );
        let usable = b"KD init 0\nCONFIGS 4 window=2 lock=2\r\nRESULT OK\n";
        assert!(display_window_usable(usable));
        for bad in [
            &b"CONFIGS 4 window=0 lock=0\nRESULT OK\n"[..],
            b"CONFIGS 4 window=2 lock=2\nRESULT FAILED config: none\n",
            b"RESULT OK\n",
            b"CONFIGS 4 window=x lock=2\nRESULT OK\n",
        ] {
            assert!(
                !display_window_usable(bad),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        // The EntryNav2: Linux's tools, a mounted manager folder, neither shim nor switch.
        assert_eq!(
            (
                remount(&ENTRYNAV2).unwrap(),
                remount_read_only(&ENTRYNAV2).unwrap()
            ),
            (
                "mount -o remount,rw / && echo OK".into(),
                "sync; mount -o remount,ro / && echo OK".into()
            )
        );
        assert_eq!(
            command(&Action::RemoveAll, &ENTRYNAV2).unwrap(),
            "/var/opt/nbt-manager/manager/nbt-manager-launcher --stop-all >/dev/null 2>&1; umount -l /var/opt/nbt-manager 2>/dev/null; rm -rf /opt/hmi/data/ro/Plugins/NbtManager /opt/hmi/data/ro/Plugins/.NbtManager.setup /var/opt/nbt-manager /var/local/data/nbt-files /var/local/data/nbt-manager; if test -e /var/opt/nbt-manager || test -e /var/local/data/nbt-files || test -e /var/local/data/nbt-manager; then sleep 1; rm -rf /opt/hmi/data/ro/Plugins/NbtManager /opt/hmi/data/ro/Plugins/.NbtManager.setup /var/opt/nbt-manager /var/local/data/nbt-files /var/local/data/nbt-manager; fi; test ! -e /var/opt/nbt-manager && test ! -e /var/local/data/nbt-files && test ! -e /var/local/data/nbt-manager && test ! -e /opt/hmi/data/ro/Plugins/NbtManager && test ! -e /opt/hmi/data/ro/Plugins/.NbtManager.setup && echo REMOVED"
        );
        assert_eq!(
            command(&Action::RestartIdrive, &ENTRYNAV2).unwrap(),
            "systemctl reboot"
        );
        for action in [Action::TryShim, Action::DisplayTest, status] {
            assert!(command(&action, &ENTRYNAV2).is_none());
        }
        // Commands that do not depend on the unit are the same on both.
        for action in [Action::LogOn, Action::FetchLog, Action::RestartIdrive] {
            assert_eq!(command(&action, &EVO), command(&action, &ORIGINAL_NBT));
        }
        // third_party.rs inspects NBT EVO's folders.
        assert_eq!(crate::third_party::RO_PLUGINS, EVO.plugins());
        assert_eq!(crate::third_party::VAR_PLUGINS, EVO.other_plugins);
    }

    #[test]
    fn provision_command_takes_only_validated_values() {
        let digest = "ab".repeat(32);
        assert_eq!(
            provision("nbt-test-1", 451, 2000, &digest).unwrap(),
            format!(
                "/var/opt/nbt-manager/manager/nbt-manager-launcher --provision-app test nbt-test-1 451 2000 {digest}"
            )
        );
        for compat in ["", "A", "a b", "a;b", "a'b", &"a".repeat(49)] {
            assert!(provision(compat, 1, 1, &digest).is_none(), "{compat}");
        }
        assert!(provision("x", 0, 1, &digest).is_none());
        assert!(provision("x", 1, 0, &digest).is_none());
        assert!(provision("x", 16385, 1, &digest).is_none());
        assert!(provision("x", 1, 1, &"AB".repeat(32)).is_none());
        assert!(provision("x", 1, 1, "ab").is_none());
    }

    #[test]
    fn controller_config_validation() {
        assert!(valid_config("NBTCTL1\n"));
        assert!(valid_config(CONFIG_EXAMPLE));
        for bad in [
            "",
            "NBTCTL1",
            "NBTCTL2\n",
            "NBTCTL1\r\n",
            "NBTCTL1\nx=1\r\n",
            "NBTCTL1\n\u{e9}\n",
            "NBTCTL1\n\t\n",
        ] {
            assert!(!valid_config(bad), "{bad:?}");
        }
        assert!(!valid_config(&format!(
            "NBTCTL1\n{}\n",
            "#".repeat(CONFIG_MAX)
        )));
    }

    #[test]
    fn failures_are_explained() {
        assert_eq!(
            failure(&Action::LogOn, Some(3), b""),
            "NBT Manager is not installed on this head unit."
        );
        assert!(failure(&Action::FetchLog, Some(4), b"").contains("no debug log"));
        assert!(
            failure(
                &Action::ProvisionTestApp,
                Some(1),
                b"application already provisioned\n"
            )
            .contains("Uninstall")
        );
        let car = b"/bin/sh: /etc/profile[28]: bind: cannot bind, not a tty\nmanager layout missing; install the manager first\n";
        assert_eq!(
            failure(&Action::ProvisionTestApp, Some(1), car),
            "Install NBT Manager first."
        );
        // dev67/dev69 in the car: the raw "manager operation is in progress".
        let car = b"/bin/sh: /etc/profile[28]: bind: cannot bind, not a tty\nmanager operation is in progress\n";
        assert!(failure(&Action::ProvisionTestApp, Some(1), car).contains("Close it"));
        let car = b"/bin/sh: /etc/profile[28]: bind: cannot bind, not a tty\nmanager update awaiting confirmation\n";
        assert!(failure(&Action::ProvisionTestApp, Some(1), car).contains("10 seconds"));
        assert!(failure(&Action::RemoveAll, Some(1), b"").contains("Removal failed"));
    }
}
