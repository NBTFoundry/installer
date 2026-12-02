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
/// The longest name or value accepted from the head unit.
const TOKEN_MAX: usize = 64;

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

/// Deletes the backup once restored.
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
/// whether "Restore coding" has a backup to put back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub known: bool,
    pub coded: bool,
    pub codable: bool,
    pub restorable: bool,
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
        Status {
            known: true,
            coded: self.coded(),
            codable: self.codable() && !self.coded(),
            restorable: self.backup,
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

fn token(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= TOKEN_MAX
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The function a `setc` name addresses: `NAME`, or `KEY.NAME`/`NAME.FUNC`
/// with one of the dotted parts being a wanted function.
fn function_of(target: &str) -> Option<&'static str> {
    let mut parts = target.split('.');
    let (first, second, rest) = (parts.next()?, parts.next(), parts.next());
    if rest.is_some() || !token(first) || second.is_some_and(|part| !token(part)) {
        return None;
    }
    FUNCTIONS
        .into_iter()
        .find(|function| first == *function || second == Some(*function))
}

/// The `setc NAME=VALUE` lines in the shell's output (after any `syset:>`
/// prompt), as `dumpc` prints them or the backup holds them. Each of the
/// three functions must appear exactly once; anything else is an error that
/// names what was missing.
pub fn parse(output: &[u8]) -> Result<Coding, String> {
    let text = String::from_utf8_lossy(output);
    let mut values: Vec<Value> = Vec::new();
    let mut backup = false;
    for line in text.lines() {
        let line = line.trim();
        if line == BACKUP_MARK {
            backup = true;
            continue;
        }
        let Some(at) = line.find("setc ") else {
            continue;
        };
        let Some((target, value)) = line[at + 5..].trim().split_once('=') else {
            continue;
        };
        let (target, value) = (target.trim(), value.trim());
        let Some(function) = function_of(target) else {
            continue;
        };
        if !token(value) {
            return Err(format!("unexpected value for {function}: {value:?}"));
        }
        if values.iter().any(|known| known.function == function) {
            return Err(format!("{function} appears twice"));
        }
        values.push(Value {
            function,
            target: target.to_owned(),
            value: value.to_owned(),
        });
    }
    let missing: Vec<_> = FUNCTIONS
        .into_iter()
        .filter(|function| !values.iter().any(|value| value.function == *function))
        .collect();
    if !missing.is_empty() {
        return Err(format!("no value for {}", missing.join(", ")));
    }
    values.sort_by_key(|value| FUNCTIONS.iter().position(|f| *f == value.function));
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
