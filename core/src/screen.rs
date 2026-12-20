// SPDX-License-Identifier: MPL-2.0
//! Whether NBT Manager uses the car screen (original NBT): on by default,
//! switched off by the owner, or left off by the manager after a failure.
//! The installed launcher's `--display-status`, `--display-enable`,
//! `--display-disable` and `--display-retry` each print the state that holds
//! afterwards, one line (manager docs/original-nbt.md "Car screen"); a change
//! applies from the manager's next start.

use crate::bench::LAUNCHER;

/// The car screen as the launcher reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    On,
    /// Switched off here (`--display-disable`).
    Off,
    /// The manager is trying the screen with this version.
    Trying(String),
    /// It failed with this version, which then runs without it.
    Failed {
        version: String,
        reason: String,
    },
}

/// What to ask the launcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Status,
    /// Use the car screen again (also clears a failure).
    On,
    /// Never use it (wins over everything else).
    Off,
    /// Try it again after a failure; off stays off.
    Retry,
}

/// The command for `request`; no launcher: exit 4.
pub fn command(request: Request) -> String {
    let verb = match request {
        Request::Status => "--display-status",
        Request::On => "--display-enable",
        Request::Off => "--display-disable",
        Request::Retry => "--display-retry",
    };
    format!("test -x {LAUNCHER} || exit 4; {LAUNCHER} {verb}")
}

fn text(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The state in the launcher's output (`DISPLAY on|off|trying <v>|failed
/// <v>: <reason>`), or None.
pub fn parse(stdout: &[u8]) -> Option<State> {
    let text_out = String::from_utf8_lossy(stdout);
    let line = text_out
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .find_map(|line| line.strip_prefix("DISPLAY "))?;
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    match word {
        "on" if rest.is_empty() => Some(State::On),
        "off" if rest.is_empty() => Some(State::Off),
        "trying" if !rest.is_empty() => Some(State::Trying(text(rest, 48))),
        "failed" => {
            let (version, reason) = rest.split_once(": ").unwrap_or((rest, ""));
            Some(State::Failed {
                version: text(version, 48),
                reason: text(reason, 160),
            })
        }
        _ => None,
    }
}

impl State {
    /// For the window and the log.
    pub fn describe(&self) -> String {
        match self {
            State::On => "Car screen: on. NBT Manager uses it.".into(),
            State::Off => "Car screen: off (turned off here). NBT Manager runs without it.".into(),
            State::Trying(version) => {
                format!("Car screen: being opened by NBT Manager {version}.")
            }
            State::Failed { version, reason } => format!(
                "Car screen: failed with NBT Manager {version}{}{reason}. NBT Manager runs without it.",
                if reason.is_empty() { "" } else { ": " }
            ),
        }
    }
}

/// The message after a switch or a status read that did not answer a state.
pub fn failure(exit: Option<u32>, stdout: &[u8]) -> String {
    match exit {
        Some(4) => "NBT Manager is not installed on this head unit.".into(),
        Some(2) if stdout.is_empty() => {
            "The NBT Manager on this head unit has no car screen switch yet: Update it, then try again.".into()
        }
        _ if String::from_utf8_lossy(stdout).starts_with("DISPLAY error") => {
            "The head unit could not save the car screen setting; the details have its error.".into()
        }
        _ => "The car screen setting was not read; the details have the head unit's answer.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_are_read_and_described() {
        assert_eq!(parse(b"DISPLAY on\n"), Some(State::On));
        assert_eq!(parse(b"DISPLAY off\r\n"), Some(State::Off));
        assert_eq!(
            parse(b"DISPLAY trying 0.50.0\n"),
            Some(State::Trying("0.50.0".into()))
        );
        let failed = parse(b"DISPLAY failed 0.50.0: open: eglInitialize timed out\n").unwrap();
        assert_eq!(
            failed,
            State::Failed {
                version: "0.50.0".into(),
                reason: "open: eglInitialize timed out".into()
            }
        );
        assert!(failed.describe().contains("runs without it"));
        for bad in [
            &b""[..],
            b"DISPLAY maybe\n",
            b"DISPLAY on extra\n",
            b"DISPLAY error 30\n",
        ] {
            assert_eq!(parse(bad), None, "{}", String::from_utf8_lossy(bad));
        }
        assert_eq!(
            command(Request::Off),
            "test -x /var/opt/nbt-manager/manager/nbt-manager-launcher || exit 4; /var/opt/nbt-manager/manager/nbt-manager-launcher --display-disable"
        );
        assert!(command(Request::Status).ends_with("--display-status"));
        assert!(command(Request::On).ends_with("--display-enable"));
        assert!(command(Request::Retry).ends_with("--display-retry"));
        assert!(failure(Some(2), b"").contains("Update it"));
        assert!(failure(Some(1), b"DISPLAY error 30\n").contains("could not save"));
        assert!(failure(Some(4), b"").contains("not installed"));
    }
}
