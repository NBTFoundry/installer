// SPDX-License-Identifier: GPL-3.0-or-later
//! Opens an interactive OpenSSH session to the head unit in a terminal window,
//! for debugging by hand. `ssh` is taken from the PATH (Windows ships it).
//!
//! OpenSSH takes no password argument. The installer itself is given to ssh as
//! its askpass program (`SSH_ASKPASS` with `SSH_ASKPASS_REQUIRE=force`, OpenSSH
//! 8.4 and later): started that way, it prints the password and exits. An older
//! ssh ignores both and asks; the password is shown in Connection settings.

use std::io;
use std::process::Command;

/// Set only in the environment of the ssh this module starts: the password the
/// askpass invocation prints.
pub const ASKPASS_PASSWORD: &str = "NBT_INSTALLER_ASKPASS_PASSWORD";

#[cfg(windows)]
const NO_KNOWN_HOSTS: &str = "NUL";
#[cfg(not(windows))]
const NO_KNOWN_HOSTS: &str = "/dev/null";

/// Host names and addresses: letters, digits, dots and hyphens only. On Windows
/// the command line passes through cmd.exe (`start`), so nothing else may
/// reach it.
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with('-')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

fn valid_user(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 32
        && !user.starts_with('-')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
}

/// ssh's arguments, or None for an invalid field. The head unit's old sshd
/// needs the ssh-rsa host key (the key the installer logs) and HMAC-SHA1, as
/// AAD's guide uses. Host keys are not recorded, as in the installer: the
/// cable is direct and a reflash changes the key.
pub fn ssh_args(host: &str, port: &str, user: &str) -> Option<Vec<String>> {
    let port: u16 = port.parse().ok().filter(|port| *port != 0)?;
    if !valid_host(host) || !valid_user(user) {
        return None;
    }
    Some(
        [
            "-o",
            "HostKeyAlgorithms=+ssh-rsa",
            "-m",
            "hmac-sha1",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            &format!("UserKnownHostsFile={NO_KNOWN_HOSTS}"),
            "-p",
            &port.to_string(),
            &format!("{user}@{host}"),
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect(),
    )
}

/// Starts ssh in a new terminal window; returns once the window is started.
pub fn open(args: &[String], password: &str) -> io::Result<()> {
    let askpass = std::env::current_exe()?;
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "start", "NBT head unit", "ssh"])
            .args(args)
            .envs(askpass_env(&askpass, password))
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        open_macos(&askpass, args, password)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        open_unix(&askpass, args, password)
    }
}

/// What makes ssh ask the installer for the password.
fn askpass_env<'a>(
    askpass: &'a std::path::Path,
    password: &'a str,
) -> [(&'static str, &'a std::ffi::OsStr); 3] {
    [
        ("SSH_ASKPASS", askpass.as_os_str()),
        ("SSH_ASKPASS_REQUIRE", "force".as_ref()),
        (ASKPASS_PASSWORD, password.as_ref()),
    ]
}

/// Linux and the BSDs: the first terminal emulator found. Debian's
/// `x-terminal-emulator` first, then the common ones by name; each takes the
/// command after its own flag.
#[cfg(not(any(windows, target_os = "macos")))]
fn open_unix(askpass: &std::path::Path, args: &[String], password: &str) -> io::Result<()> {
    const TERMINALS: [(&str, &[&str]); 9] = [
        ("x-terminal-emulator", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["-x"]),
        ("kitty", &[]),
        ("alacritty", &["-e"]),
        ("foot", &[]),
        ("wezterm", &["start", "--"]),
        ("xterm", &["-e"]),
    ];
    for (terminal, flags) in TERMINALS {
        let started = Command::new(terminal)
            .args(flags)
            .arg("ssh")
            .args(args)
            .envs(askpass_env(askpass, password))
            .spawn();
        match started {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    let names: Vec<&str> = TERMINALS.iter().map(|(name, _)| *name).collect();
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("no terminal emulator found (tried {})", names.join(", ")),
    ))
}

/// macOS: Terminal starts its windows from launchd, without the installer's
/// environment, so the askpass settings travel in a `.command` script that
/// Terminal runs. The script is private to the user (0700, in the user's own
/// temporary folder) and deletes itself before it starts ssh.
#[cfg(target_os = "macos")]
fn open_macos(askpass: &std::path::Path, args: &[String], password: &str) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let path = std::env::temp_dir().join(format!(
        "nbt-head-unit-{}-{nanos}.command",
        std::process::id()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&path)?;
    let written = file
        .write_all(command_script(askpass, args, password).as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let started = written.and_then(|()| {
        let status = Command::new("open")
            .args(["-a", "Terminal"])
            .arg(&path)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "open -a Terminal failed ({status})"
            )))
        }
    });
    if started.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    started
}

/// The script `open_macos` hands to Terminal: every value single-quoted.
#[cfg(any(target_os = "macos", test))]
fn command_script(askpass: &std::path::Path, args: &[String], password: &str) -> String {
    let mut script = String::from("#!/bin/sh\nrm -f \"$0\"\n");
    for (name, value) in askpass_env(askpass, password) {
        script += &format!("export {name}={}\n", shell_quote(&value.to_string_lossy()));
    }
    script += "exec ssh";
    for arg in args {
        script += " ";
        script += &shell_quote(arg);
    }
    script += "\n";
    script
}

#[cfg(any(target_os = "macos", test))]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_carry_the_old_sshd_options_and_only_validated_fields() {
        let args = ssh_args("169.254.199.119", "22", "root").unwrap();
        assert_eq!(
            args[..4],
            ["-o", "HostKeyAlgorithms=+ssh-rsa", "-m", "hmac-sha1"]
        );
        assert_eq!(args.last().unwrap(), "root@169.254.199.119");
        assert!(args.windows(2).any(|pair| pair == ["-p", "22"]));
        // Nothing cmd.exe or ssh would interpret gets through.
        for host in [
            "",
            "a&calc",
            "a b",
            "-oProxyCommand=x",
            "a|b",
            "a\"b",
            "a^b",
        ] {
            assert!(ssh_args(host, "22", "root").is_none(), "{host}");
        }
        for user in ["", "-l", "r&t", "r t"] {
            assert!(ssh_args("10.0.0.1", "22", user).is_none(), "{user}");
        }
        for port in ["", "0", "70000", "22 ", "2&2"] {
            assert!(ssh_args("10.0.0.1", port, "root").is_none(), "{port}");
        }
    }

    /// The macOS script, run by sh with a stand-in ssh: the values arrive
    /// unchanged, quotes and spaces included, and the script deletes itself.
    #[cfg(unix)]
    #[test]
    fn command_script_passes_askpass_and_arguments_and_deletes_itself() {
        use std::os::unix::fs::PermissionsExt;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("nbt-terminal-test-{nanos}"));
        std::fs::create_dir(&dir).unwrap();
        let ssh = dir.join("ssh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\necho \"$SSH_ASKPASS|$SSH_ASKPASS_REQUIRE|$NBT_INSTALLER_ASKPASS_PASSWORD\"\nfor a in \"$@\"; do echo \"[$a]\"; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = dir.join("open.command");
        let askpass =
            std::path::Path::new("/Applications/NBT Manager Installer.app/Contents/MacOS/it's");
        let args = ssh_args("169.254.199.119", "22", "root").unwrap();
        std::fs::write(&script, command_script(askpass, &args, "pa'ss $HOME `x`")).unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.display());
        let output = Command::new("sh")
            .arg(&script)
            .env("PATH", path)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let mut lines = text.lines();
        assert_eq!(
            lines.next().unwrap(),
            format!("{}|force|pa'ss $HOME `x`", askpass.display())
        );
        let received: Vec<String> = lines
            .map(|line| line[1..line.len() - 1].to_owned())
            .collect();
        assert_eq!(received, args);
        assert!(!script.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
