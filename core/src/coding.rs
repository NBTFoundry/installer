// SPDX-License-Identifier: MPL-2.0
//! Coding the head unit for apps. iDrive loads NBT Manager's plugin only when
//! three coding values of the head unit (HU_NBT) are `aktiv`: `REMOTE_HMI`,
//! `A4A` and `A4A_REMOTE_APPS`. A Toyota Supra, and a BMW or MINI without the
//! Apps option, has them off.
//!
//! The head unit carries iDrive's own coding shell, `sysetshellevo`, which
//! reads and writes coding values in its settings service: `dumpc NAME`
//! prints the value as the `setc NAME=VALUE` line that sets it again,
//! `setc` changes it and `store` saves the changes. iDrive reads coding when
//! it starts, so a head unit restart applies it, as after BimmerCode or E-Sys.
//! Facts from firmware NBTevo_Y21432J (manager docs/head-unit-interfaces.md).
//!
//! The commands send only fixed text and values read back from the head unit
//! itself, validated here, on the shell's standard input. Before the first
//! change the values found are saved on the head unit ([`BACKUP`]), so
//! "Restore coding" puts them back.
//!
//! **Writing is off** ([`WRITES`]). On the first car that ran Code for apps
//! (2025 GR Supra, NBTevo_T23235J, December 2026) the values read back `aktiv`
//! after every attempt, but the head unit had them off again after its
//! restart, and BimmerCode then found the head unit's coding faulty (its
//! recovery repaired it). Likely cause: `setc` and `store` change the values
//! without the checksum or signature a diagnostic coding job (E-Sys,
//! BimmerCode) writes with them, so the head unit rejects the stored coding
//! when it starts (manager docs/head-unit-interfaces.md, "Coding for apps").
//! Until a car proves a write that survives a restart, the installer only
//! reads the coding and tells owners to code with BimmerCode or E-Sys; the
//! write path and its tests stay, behind [`writes`].

/// Code for apps and Restore coding write the head unit's coding. Off: see
/// the module's notes. Turn on only after a car run shows the values still
/// `aktiv` after a restart and BimmerCode or E-Sys reading the coding as
/// sound (manager docs/bench-checklist.md 12b), together with
/// `CODING_WRITES` in `js/coding.js` (the phone's actions).
pub const WRITES: bool = false;

/// Whether coding may be written now: [`WRITES`], or a test running the
/// write path against a stand-in coding shell ([`test_writes`]).
pub fn writes() -> bool {
    WRITES || test_writes::on()
}

/// Lets a test run the write path while [`WRITES`] is off. Every test that
/// writes coding, or checks that nothing is written, holds [`test_writes::hold`]
/// for its whole run, so they never see each other's setting.
#[cfg(test)]
pub(crate) mod test_writes {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, MutexGuard};

    static ON: AtomicBool = AtomicBool::new(false);
    static LOCK: Mutex<()> = Mutex::new(());

    pub fn on() -> bool {
        ON.load(Ordering::SeqCst)
    }

    /// Writes allowed (`true`) or refused for as long as the guard lives.
    pub struct Guard(#[allow(dead_code)] MutexGuard<'static, ()>);

    pub fn hold(on: bool) -> Guard {
        let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        ON.store(on, Ordering::SeqCst);
        Guard(guard)
    }

    impl Guard {
        pub fn set(&self, on: bool) {
            ON.store(on, Ordering::SeqCst);
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            ON.store(false, Ordering::SeqCst);
        }
    }
}

#[cfg(not(test))]
mod test_writes {
    pub fn on() -> bool {
        false
    }
}

/// What an owner does while [`writes`] is off and the head unit is not coded.
pub const GUIDANCE: &str = "Code module HU_NBT with BimmerCode (expert mode) or E-Sys: \
     REMOTE_HMI, A4A and A4A_REMOTE_APPS to aktiv, then restart the head unit.";

/// The NBT's iDrive shows plugin apps when HU_NBT has A4A_REMOTE_APPS
/// or REMOTE_HMI on, or TERMINAL_UI coded (manager `docs/original-nbt.md`,
/// "Loader"). The installer cannot read its coding yet: this says what to check.
pub const GUIDANCE_ORIGINAL: &str = "On the NBT, iDrive shows App Manager only when \
     module HU_NBT is coded for apps: A4A_REMOTE_APPS or REMOTE_HMI set to aktiv, or \
     TERMINAL_UI coded. Check it with BimmerCode (expert mode) or E-Sys, then restart the head \
     unit.";

/// The EntryNav2's coding is not read either.
pub const GUIDANCE_ENTRYNAV2: &str = "On the EntryNav2, iDrive shows App Manager only when the \
     head unit is coded for apps: REMOTE_HMI, A4A and A4A_REMOTE_APPS set to aktiv. Check it with \
     BimmerCode (expert mode) or E-Sys, then restart the head unit.";

/// What an owner of `unit` does when the head unit is not coded for apps.
pub fn guidance(unit: &crate::unit::Profile) -> &'static str {
    if unit == &crate::unit::EVO {
        GUIDANCE
    } else if unit == &crate::unit::ENTRYNAV2 {
        GUIDANCE_ENTRYNAV2
    } else {
        GUIDANCE_ORIGINAL
    }
}

/// What an owner does when the installer's Code for apps ran on the head unit
/// before ([`Status::changed`]). Shown on every Connect until the owner presses
/// Coding checked, which deletes the backup ([`drop_backup_command`]).
pub const CHECK: &str = "Code for apps changed this head unit's coding earlier: on a car that \
     left the coding faulty after a restart. Check module HU_NBT with BimmerCode or E-Sys; \
     BimmerCode's recovery repairs faulty coding.";

/// Why Code for apps and Restore coding refuse while [`writes`] is off.
pub fn writes_off(restore: bool) -> String {
    if restore {
        "Restore coding is off: it writes the coding the way Code for apps does, which left a \
         car's coding faulty after a restart. Nothing changed. Check module HU_NBT with \
         BimmerCode or E-Sys; BimmerCode's recovery repairs faulty coding."
            .into()
    } else {
        format!(
            "Code for apps is off: on a car its values were off again after the restart and the \
             head unit's coding was faulty. Nothing changed. {GUIDANCE}"
        )
    }
}

/// iDrive's coding shell on the HMI processor (`hu-omap`).
pub const SHELL: &str = "/opt/sys/bin/sysetshellevo";
/// The values iDrive needs before it loads plugins: the remote HMI that hosts
/// them, and the A4A service it depends on.
pub const FUNCTIONS: [&str; 3] = ["REMOTE_HMI", "A4A", "A4A_REMOTE_APPS"];
/// The installer's own folder for the coding found before its first change,
/// apart from NBT Manager's: removing the manager keeps it.
pub const BACKUP_DIR: &str = "/var/opt/nbt-manager-coding";
pub const BACKUP: &str = "/var/opt/nbt-manager-coding/backup";
/// Printed first by the read command when a backup exists.
const BACKUP_MARK: &str = "NBT_CODING_BACKUP";
/// Runs the coding shell with the commands on standard input, on the HMI
/// processor wherever SSH landed: a unit whose SSH lands on `hu-jacinto` has
/// no `/opt/sys` there and runs it on `hu-omap` (QNX `on -f`). Exit status 5:
/// no coding shell.
fn shell() -> String {
    format!(
        "if test -x {SHELL}; then {SHELL}; elif test -x /net/hu-omap{SHELL}; then on -f hu-omap {SHELL}; else exit 5; fi"
    )
}

/// Reads the three values (and whether a backup exists); its input is [`read_script`].
pub fn read_command() -> String {
    format!("test -e {BACKUP} && echo {BACKUP_MARK}; {}", shell())
}

pub fn read_script() -> Vec<u8> {
    let mut script = String::new();
    for function in FUNCTIONS {
        script += &format!("dumpc {function}\n");
    }
    script += "exit\n";
    script.into_bytes()
}

/// Changes values; its input is [`write_script`].
pub fn write_command() -> String {
    shell()
}

/// Saves the backup from standard input, unless one exists (prints `KEPT`):
/// the values before the installer's first change are the ones to restore.
pub fn save_backup_command() -> String {
    format!(
        "umask 077; test -d {BACKUP_DIR} || mkdir {BACKUP_DIR} || exit 6; test -e {BACKUP} && echo KEPT && exit 0; cat > {BACKUP} && chmod 600 {BACKUP} && echo SAVED"
    )
}

/// Prints the backup; exit status 6 when there is none.
pub fn load_backup_command() -> String {
    format!("test -f {BACKUP} || exit 6; cat {BACKUP}")
}

/// Deletes the backup once restored, or once the owner checked the coding
/// after [`CHECK`] (Coding checked): the installer's own folder only, never
/// the coding, so that runs while [`writes`] is off.
pub fn drop_backup_command() -> String {
    format!("rm -rf {BACKUP_DIR}; test ! -e {BACKUP_DIR} && echo OK")
}

/// One value as `setc` addresses it: `target` is the name before `=`
/// (`REMOTE_HMI`, or `KEY.REMOTE_HMI` when the shell names its key too).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    pub function: &'static str,
    pub target: String,
    pub value: String,
}

impl Value {
    pub fn on(&self) -> bool {
        self.value.eq_ignore_ascii_case("aktiv")
    }

    /// `aktiv` in the spelling the head unit uses, for a value that is
    /// `nicht_aktiv`; `None` for anything else.
    fn switched_on(&self) -> Option<String> {
        let prefix = self.value.get(..6)?;
        (prefix.eq_ignore_ascii_case("nicht_") && self.value[6..].eq_ignore_ascii_case("aktiv"))
            .then(|| self.value[6..].to_owned())
    }

    fn line(&self) -> String {
        format!("setc {}={}", self.target, self.value)
    }
}

/// What the window and the phone show: whether the values could be read,
/// whether they are on, whether "Code for apps" can switch them on and
/// whether "Restore coding" has a backup to put back (both only while
/// [`writes`] is on), and whether the installer changed this head unit's
/// coding before (its backup is there): its owner should check the coding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub known: bool,
    pub coded: bool,
    pub codable: bool,
    pub restorable: bool,
    pub changed: bool,
}

/// The three values as read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coding {
    pub values: Vec<Value>,
    /// The head unit holds a backup from an earlier change by the installer.
    pub backup: bool,
}

impl Coding {
    pub fn coded(&self) -> bool {
        self.values.iter().all(Value::on)
    }

    pub fn status(&self) -> Status {
        let writes = writes();
        Status {
            known: true,
            coded: self.coded(),
            codable: writes && self.codable() && !self.coded(),
            restorable: writes && self.backup,
            changed: self.backup,
        }
    }

    /// Every value is `aktiv` or `nicht_aktiv`: the installer can switch on
    /// what is off. Other values are left to E-Sys or BimmerCode.
    pub fn codable(&self) -> bool {
        self.values
            .iter()
            .all(|value| value.on() || value.switched_on().is_some())
    }

    /// `REMOTE_HMI=NICHT_AKTIV, A4A=AKTIV, …`, for messages.
    pub fn describe(&self) -> String {
        self.values
            .iter()
            .map(|value| format!("{}={}", value.function, value.value))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The values that are off, for messages.
    pub fn off(&self) -> Vec<&'static str> {
        self.values
            .iter()
            .filter(|value| !value.on())
            .map(|value| value.function)
            .collect()
    }

    /// The backup file: the three `setc` lines that set the values found.
    pub fn backup_text(&self) -> Vec<u8> {
        let mut text = String::new();
        for value in &self.values {
            text += &value.line();
            text.push('\n');
        }
        text.into_bytes()
    }

    /// Switches on what is off, then saves; `None` when nothing is off or a
    /// value is neither `aktiv` nor `nicht_aktiv`.
    pub fn write_script(&self) -> Option<Vec<u8>> {
        if !self.codable() || self.coded() {
            return None;
        }
        let mut script = String::new();
        for value in &self.values {
            if let Some(on) = value.switched_on() {
                script += &format!("setc {}={on}\n", value.target);
            }
        }
        Some(finish(script))
    }

    /// Sets every value back to what `self` (the backup) holds, then saves.
    pub fn restore_script(&self) -> Vec<u8> {
        let mut script = String::new();
        for value in &self.values {
            script += &value.line();
            script.push('\n');
        }
        finish(script)
    }

    /// Whether `other` holds the same values.
    pub fn same_values(&self, other: &Coding) -> bool {
        self.values == other.values
    }
}

/// `store` saves the session's changes; `getlast` prints the change saved,
/// for the log; `exit` ends the shell.
fn finish(mut script: String) -> Vec<u8> {
    script += "store\ngetlast\nexit\n";
    script.into_bytes()
}

/// Parse with the same generic mechanics used by downloaded phone actions.
pub fn parse(output: &[u8]) -> Result<Coding, String> {
    let fields = FUNCTIONS
        .iter()
        .map(|f| (*f).to_owned())
        .collect::<Vec<_>>();
    let values = crate::coding_data::parse(output, &fields)?
        .into_iter()
        .map(|v| Value {
            function: FUNCTIONS.into_iter().find(|f| *f == v.function).unwrap(),
            target: v.target,
            value: v.value,
        })
        .collect();
    let backup = String::from_utf8_lossy(output)
        .lines()
        .any(|line| line.trim() == BACKUP_MARK);
    Ok(Coding { values, backup })
}

/// The shell's errors (`#ERROR:ERRCLN_FAILED_SETCB …`), one per line.
pub fn errors(output: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| line.find("#ERROR").map(|at| line[at..].trim().to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUPRA: &[u8] = b"\nsyset:>setc REMOTE_HMI=NICHT_AKTIV\n\nsyset:>setc A4A=NICHT_AKTIV\n\nsyset:>setc A4A_REMOTE_APPS=NICHT_AKTIV\n\nsyset:>";

    #[test]
    fn commands_are_fixed_and_quoted_once() {
        for command in [
            read_command(),
            write_command(),
            save_backup_command(),
            load_backup_command(),
            drop_backup_command(),
        ] {
            // ssh.rs quotes each command once for the login shell, and the
            // head unit has no printf.
            assert!(!command.contains('\''), "{command}");
            assert!(!command.contains("printf"), "{command}");
        }
        assert_eq!(
            write_command(),
            "if test -x /opt/sys/bin/sysetshellevo; then /opt/sys/bin/sysetshellevo; elif test -x /net/hu-omap/opt/sys/bin/sysetshellevo; then on -f hu-omap /opt/sys/bin/sysetshellevo; else exit 5; fi"
        );
        assert!(read_command().starts_with(
            "test -e /var/opt/nbt-manager-coding/backup && echo NBT_CODING_BACKUP; if test -x"
        ));
        assert_eq!(
            read_script(),
            b"dumpc REMOTE_HMI\ndumpc A4A\ndumpc A4A_REMOTE_APPS\nexit\n"
        );
        // Removing NBT Manager never takes the backup with it.
        assert!(!BACKUP_DIR.starts_with(&format!("{}/", crate::bench::ROOT)));
        // Restore coding and Coding checked delete the installer's own folder
        // and nothing else; the coding shell is not involved.
        assert_eq!(
            drop_backup_command(),
            "rm -rf /var/opt/nbt-manager-coding; test ! -e /var/opt/nbt-manager-coding && echo OK"
        );
        assert!(BACKUP.starts_with(&format!("{BACKUP_DIR}/")));
    }

    #[test]
    fn dumped_values_are_read_past_prompts() {
        let coding = parse(SUPRA).unwrap();
        assert!(!coding.coded() && coding.codable() && !coding.backup);
        assert_eq!(coding.off(), FUNCTIONS);
        assert_eq!(
            coding.describe(),
            "REMOTE_HMI=NICHT_AKTIV, A4A=NICHT_AKTIV, A4A_REMOTE_APPS=NICHT_AKTIV"
        );
        // Any order, a key before the name, the backup mark, CRLF.
        let coding = parse(
            b"NBT_CODING_BACKUP\r\nsetc A4A_REMOTE_APPS=aktiv\r\nsetc HMI.REMOTE_HMI=nicht_aktiv\r\n NAME: A4A\r\nsetc A4A=aktiv\r\n",
        )
        .unwrap();
        assert!(coding.backup && !coding.coded() && coding.codable());
        assert_eq!(coding.values[0].target, "HMI.REMOTE_HMI");
        assert_eq!(coding.off(), ["REMOTE_HMI"]);
    }

    #[test]
    fn only_off_values_are_switched_on_in_their_spelling() {
        let coding = parse(
            b"setc REMOTE_HMI=NICHT_AKTIV\nsetc A4A=AKTIV\nsetc HMI.A4A_REMOTE_APPS=nicht_aktiv\n",
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(coding.write_script().unwrap()).unwrap(),
            "setc REMOTE_HMI=AKTIV\nsetc HMI.A4A_REMOTE_APPS=aktiv\nstore\ngetlast\nexit\n"
        );
        assert_eq!(
            String::from_utf8(coding.backup_text()).unwrap(),
            "setc REMOTE_HMI=NICHT_AKTIV\nsetc A4A=AKTIV\nsetc HMI.A4A_REMOTE_APPS=nicht_aktiv\n"
        );
        assert_eq!(
            String::from_utf8(coding.restore_script()).unwrap(),
            "setc REMOTE_HMI=NICHT_AKTIV\nsetc A4A=AKTIV\nsetc HMI.A4A_REMOTE_APPS=nicht_aktiv\nstore\ngetlast\nexit\n"
        );
        // The backup reads back as the same values.
        assert!(parse(&coding.backup_text()).unwrap().same_values(&coding));
        // Nothing to do when coded.
        let coded =
            parse(b"setc REMOTE_HMI=AKTIV\nsetc A4A=AKTIV\nsetc A4A_REMOTE_APPS=AKTIV\n").unwrap();
        assert!(coded.coded() && coded.write_script().is_none());
    }

    #[test]
    fn writes_stay_off_until_a_car_proves_them() {
        // The switch itself: a build never writes coding until it is turned on
        // on purpose, after a car run (module notes).
        const { assert!(!WRITES) };
        let _writes = test_writes::hold(false);
        assert!(!writes());
        // Off: nothing is offered, but a head unit the installer changed
        // before still says so, for its owner to check the coding.
        let off = parse(SUPRA).unwrap();
        assert!(off.codable() && off.write_script().is_some());
        assert_eq!(
            off.status(),
            Status {
                known: true,
                coded: false,
                codable: false,
                restorable: false,
                changed: false
            }
        );
        let changed = parse(&[b"NBT_CODING_BACKUP\n".as_slice(), SUPRA].concat()).unwrap();
        assert_eq!(
            changed.status(),
            Status {
                known: true,
                coded: false,
                codable: false,
                restorable: false,
                changed: true
            }
        );
        assert!(
            writes_off(false).contains("Nothing changed") && writes_off(false).contains(GUIDANCE)
        );
        assert!(writes_off(true).contains("Nothing changed"));
        // On (a test only): the same values offer both tools again.
        _writes.set(true);
        assert_eq!(
            changed.status(),
            Status {
                known: true,
                coded: false,
                codable: true,
                restorable: true,
                changed: true
            }
        );
    }

    #[test]
    fn unknown_values_are_never_written() {
        let coding =
            parse(b"setc REMOTE_HMI=0x01\nsetc A4A=NICHT_AKTIV\nsetc A4A_REMOTE_APPS=AKTIV\n")
                .unwrap();
        assert!(!coding.codable() && coding.write_script().is_none());
        // `nicht_aktiv` and nothing else counts as off.
        let coding =
            parse(b"setc REMOTE_HMI=NICHT_AKTIVX\nsetc A4A=NICHT\nsetc A4A_REMOTE_APPS=AKTIV\n")
                .unwrap();
        assert!(!coding.codable());
    }

    #[test]
    fn malformed_output_is_refused() {
        assert_eq!(
            parse(b"").unwrap_err(),
            "no value for REMOTE_HMI, A4A, A4A_REMOTE_APPS"
        );
        assert_eq!(
            parse(b"setc REMOTE_HMI=AKTIV\n#ERROR:ERRCLN_FAILED_DUMPCB A4A\n").unwrap_err(),
            "no value for A4A, A4A_REMOTE_APPS"
        );
        assert!(
            parse(b"setc REMOTE_HMI=AKTIV\nsetc REMOTE_HMI=AKTIV\nsetc A4A=AKTIV\nsetc A4A_REMOTE_APPS=AKTIV\n")
                .unwrap_err()
                .contains("twice")
        );
        // Nothing but letters, digits and underscores reaches a script.
        for value in ["AKTIV;store", "AKTIV store", "", "AKTIV'"] {
            let text =
                format!("setc REMOTE_HMI={value}\nsetc A4A=AKTIV\nsetc A4A_REMOTE_APPS=AKTIV\n");
            assert!(parse(text.as_bytes()).is_err(), "{value:?}");
        }
        // Other names, and odd ones, are ignored.
        let coding = parse(
            b"setc A4A_XL=AKTIV\nsetc X.Y.A4A=AKTIV\nsetc REMOTE_HMI=AKTIV\nsetc A4A=AKTIV\nsetc A4A_REMOTE_APPS=AKTIV\n",
        )
        .unwrap();
        assert_eq!(coding.values.len(), 3);
        assert_eq!(
            errors(b"syset:>#ERROR:ERRCLN_FAILED_SETCB REMOTE_HMI\n#SET RESULT: SUCCESS\n"),
            ["#ERROR:ERRCLN_FAILED_SETCB REMOTE_HMI"]
        );
    }
}
