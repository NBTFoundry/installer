// SPDX-License-Identifier: MPL-2.0
//! Pairing a phone with NBT Manager from the installer (original NBT, whose
//! car screen may not be used): the installed launcher's `--pair-phone` shows
//! what the car screen's Pair a phone would, line by line, and
//! `--pair-phone-answer`, a second command, answers in the owner's place
//! (manager docs/original-nbt.md "Pairing from the installer").
//!
//! The lines come from the head unit: each is parsed here and bounded. The
//! Wi-Fi code (`QR WIFI:T:WPA;S:<name>;P:<key>;;`) holds the car's Wi-Fi key:
//! it is shown to the owner and never logged, kept in a report or put in an
//! error text. The transport keeps none of the command's output for that
//! reason (ssh.rs `run_pair`).

use crate::bench::LAUNCHER;
use zeroize::Zeroizing;

/// How the phone reaches the manager while pairing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// An Android phone on a USB cable (Android Open Accessory).
    Usb,
    /// The phone joins the head unit's own Wi-Fi access point.
    Wifi,
}

impl Method {
    fn word(self) -> &'static str {
        match self {
            Method::Usb => "usb",
            Method::Wifi => "wifi",
        }
    }
}

/// Whether `unit` pairs a phone from the installer: the original NBT, whose
/// car screen may not be used (the NBT Evo pairs on the car screen).
pub fn available(unit: &crate::unit::Profile) -> bool {
    !unit.capture
}

/// How long the pairing window stays open, in seconds (the launcher takes
/// 1-600).
pub const SECONDS: u32 = 120;

/// The pairing command. It prints its process id first and then becomes the
/// launcher (`exec`), so [`stop_command`] can end it: SIGTERM gives
/// `RESULT STOPPED` with the window closed. No launcher: exit 4.
pub fn start_command(method: Method, seconds: u32) -> String {
    format!(
        "test -x {LAUNCHER} || exit 4; echo PAIR_PID $$; exec {LAUNCHER} --pair-phone {} --timeout {}",
        method.word(),
        seconds.clamp(1, 600)
    )
}

/// The answer to proposal `id` (1-32 lowercase hex digits, as the launcher
/// takes), or None for any other id. Prints `ANSWERED`.
pub fn answer_command(id: &str, yes: bool) -> Option<String> {
    valid_id(id).then(|| {
        format!(
            "{LAUNCHER} --pair-phone-answer {id} {}",
            if yes { "yes" } else { "no" }
        )
    })
}

/// What a successful answer prints.
pub const ANSWERED: &[u8] = b"ANSWERED\n";

/// Ends the pairing command whose process id is `pid` (SIGTERM).
pub fn stop_command(pid: u32) -> String {
    format!("kill {pid}; echo OK")
}

fn valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The Wi-Fi code (`WIFI:T:WPA;S:<name>;P:<key>;;`): it holds the car's
/// Wi-Fi key, so it is wiped when dropped and never printed by `{:?}`.
#[derive(Clone, PartialEq, Eq)]
pub struct WifiCode(Zeroizing<String>);

impl WifiCode {
    /// The code, for a QR code and [`wifi_details`] only.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for WifiCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WifiCode(..)")
    }
}

/// One line of the pairing command.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// Its process id ([`start_command`]).
    Pid(u32),
    /// `PAIR_PHONE 1 method=… timeout=S`: the window is open for S seconds.
    Started(u32),
    /// Wi-Fi: where the phone app connects.
    Listening(String),
    /// Wi-Fi: the code the phone scans to join the car's Wi-Fi; a secret.
    Code(WifiCode),
    /// Wi-Fi: the head unit's Wi-Fi name and key were not readable.
    NoCode,
    /// Seconds left, every 10 s.
    Waiting(u32),
    /// USB: whether a phone is on the cable.
    Usb { ready: bool },
    /// A phone asks to pair: `code` its six digits (None on USB, where the
    /// cable is the proof), `name` the phone's name.
    Proposal {
        id: String,
        code: Option<String>,
        name: String,
    },
    /// That request is gone (60 s unanswered, or unplugged).
    Expired(String),
    /// The last line.
    Result(Outcome),
    /// Anything else: shown as detail.
    Other(String),
}

/// How a pairing ended (`RESULT`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Paired(String),
    Refused(String),
    Timeout,
    Stopped,
    Failed(String),
    Unavailable(String),
    Busy(String),
    Usage,
}

/// Printable text from the head unit, at most `max` characters.
fn text(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Parses one line, without its line end.
pub fn parse(line: &str) -> Line {
    let line = line.trim_end_matches('\r');
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    let number = |value: &str| value.parse::<u32>().ok();
    match word {
        "PAIR_PID" => number(rest).map_or_else(|| Line::Other(text(line, 200)), Line::Pid),
        "PAIR_PHONE" => rest
            .split(' ')
            .find_map(|field| field.strip_prefix("timeout="))
            .and_then(number)
            .map_or_else(|| Line::Other(text(line, 200)), Line::Started),
        "LISTENING" => Line::Listening(text(rest, 64)),
        "QR" if rest == "none" => Line::NoCode,
        // Bounded, never shown as text from here: the window parses it.
        "QR" if rest.starts_with("WIFI:")
            && rest.len() <= 256
            && !rest.contains(char::is_control) =>
        {
            Line::Code(WifiCode(Zeroizing::new(rest.to_owned())))
        }
        // Unexpected: not shown, as it may hold the key.
        "QR" => Line::Other("QR (not understood)".into()),
        "WAITING" => number(rest).map_or_else(|| Line::Other(text(line, 200)), Line::Waiting),
        "USB" if rest == "connect" => Line::Usb { ready: false },
        "USB" if rest == "ready" => Line::Usb { ready: true },
        "PROPOSAL" => {
            let mut fields = rest.splitn(3, ' ');
            let (id, code, name) = (fields.next(), fields.next(), fields.next());
            match (id, code) {
                (Some(id), Some(code))
                    if valid_id(id)
                        && (code == "usb"
                            || (code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()))) =>
                {
                    Line::Proposal {
                        id: id.to_owned(),
                        code: (code != "usb").then(|| code.to_owned()),
                        name: text(name.unwrap_or(""), 40),
                    }
                }
                _ => Line::Other(text(line, 200)),
            }
        }
        "EXPIRED" if valid_id(rest) => Line::Expired(rest.to_owned()),
        "RESULT" => {
            let (result, why) = rest.split_once(' ').unwrap_or((rest, ""));
            let why = text(why, 120);
            Line::Result(match result {
                "PAIRED" => Outcome::Paired(text(&why, 40)),
                "REFUSED" => Outcome::Refused(why),
                "TIMEOUT" => Outcome::Timeout,
                "STOPPED" => Outcome::Stopped,
                "UNAVAILABLE" => Outcome::Unavailable(why),
                "BUSY" => Outcome::Busy(why),
                "USAGE" => Outcome::Usage,
                _ => Outcome::Failed(if why.is_empty() { text(rest, 120) } else { why }),
            })
        }
        _ => Line::Other(text(line, 200)),
    }
}

/// [`parse`] for a line as it came, which may not be UTF-8.
pub fn parse_bytes(line: &[u8]) -> Line {
    match std::str::from_utf8(line) {
        Ok(line) => parse(line),
        Err(_) if line.starts_with(b"QR ") => Line::Other("QR (not understood)".into()),
        Err(_) => parse(&String::from_utf8_lossy(line)),
    }
}

/// What the pairing window shows while it runs (ssh.rs `Event::Pairing`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The window is open for this many seconds.
    Started(u32),
    /// Wi-Fi: the code the phone scans to join the car's Wi-Fi.
    Code(WifiCode),
    /// Wi-Fi: no code; the phone joins the car's Wi-Fi in its settings.
    NoCode,
    /// Seconds left.
    Waiting(u32),
    /// USB: a phone is on the cable; `ready` once it answers.
    Usb { ready: bool },
    /// A phone asks to pair: answer it (`Command::PairAnswer`).
    Proposal {
        id: String,
        code: Option<String>,
        name: String,
    },
    /// That request is gone.
    Expired(String),
}

/// The car's Wi-Fi name and key in a Wi-Fi code, for people (`\` escapes
/// undone); None when it is not one.
pub fn wifi_details(code: &str) -> Option<(String, Zeroizing<String>)> {
    let fields = code.strip_prefix("WIFI:")?;
    let (mut name, mut key) = (None, None);
    let mut field = String::new();
    let mut chars = fields.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => field.extend(chars.next()),
            ';' => {
                if let Some(value) = field.strip_prefix("S:") {
                    name = Some(value.to_owned());
                } else if let Some(value) = field.strip_prefix("P:") {
                    key = Some(Zeroizing::new(value.to_owned()));
                }
                field.clear();
            }
            c => field.push(c),
        }
    }
    Some((name?, key.unwrap_or_default()))
}

/// The result for the owner: whether the phone is paired, and what to do.
/// `exit` and `seen`: the command's exit status and whether it printed
/// anything, for a launcher that ended without a `RESULT`.
pub fn message(outcome: Option<&Outcome>, exit: Option<u32>, seen: bool) -> (bool, String) {
    let text = match outcome {
        Some(Outcome::Paired(name)) => {
            return (
                true,
                format!(
                    "Paired with {}. The NBT Manager phone app connects from now on.",
                    if name.is_empty() { "the phone" } else { name }
                ),
            );
        }
        Some(Outcome::Refused(why)) if why == "cancelled" => "The pairing was cancelled.".into(),
        Some(Outcome::Refused(why)) => format!("The pairing was refused: {why}."),
        Some(Outcome::Timeout) => {
            "No phone asked to pair in time. Start again, then tap Pair a car in the NBT Manager phone app.".into()
        }
        Some(Outcome::Stopped) => "Pairing stopped.".into(),
        Some(Outcome::Failed(why)) => format!("Pairing failed: {why}."),
        Some(Outcome::Unavailable(why)) => match why.as_str() {
            "network-unavailable" => "The head unit's Wi-Fi is off: switch on its Wi-Fi access point in iDrive, then try again, or pair over USB.".into(),
            "connection-usb" => "NBT Manager's phone connection is set to USB only: pair over USB.".into(),
            "connection-wifi" => "NBT Manager's phone connection is set to Wi-Fi only: pair over Wi-Fi.".into(),
            "connection-off" => "NBT Manager's phone connection is switched off.".into(),
            other => format!("Pairing is not available: {other}."),
        },
        Some(Outcome::Busy(why)) => match why.as_str() {
            "usb-busy" => "A phone is already connected on USB: unplug it, then try again.".into(),
            "phones" => "An installation is under way on the head unit: try again once it ends.".into(),
            _ => "NBT Manager is in use on the head unit: close it there, then try again.".into(),
        },
        Some(Outcome::Usage) => "The head unit refused the pairing request.".into(),
        None => match exit {
            Some(4) => "NBT Manager is not installed on this head unit.".into(),
            // The ARM launcher, or one before the verb: status 2, nothing printed.
            Some(2) if !seen => {
                "The NBT Manager on this head unit cannot pair from the installer yet: Update it, then try again.".into()
            }
            _ => "The pairing ended without a result; the details have its exit status.".into(),
        },
    };
    (false, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_fixed_and_take_only_valid_ids() {
        assert_eq!(
            start_command(Method::Wifi, 120),
            "test -x /var/opt/nbt-manager/manager/nbt-manager-launcher || exit 4; echo PAIR_PID $$; exec /var/opt/nbt-manager/manager/nbt-manager-launcher --pair-phone wifi --timeout 120"
        );
        assert!(start_command(Method::Usb, 9999).ends_with("--pair-phone usb --timeout 600"));
        assert_eq!(
            answer_command("0123456789abcdef", true).unwrap(),
            "/var/opt/nbt-manager/manager/nbt-manager-launcher --pair-phone-answer 0123456789abcdef yes"
        );
        assert!(answer_command("ab", false).unwrap().ends_with(" ab no"));
        for bad in ["", "ABC", "a b", "a;rm", &"a".repeat(33), "x1"] {
            assert!(answer_command(bad, true).is_none(), "{bad}");
        }
        assert_eq!(stop_command(4711), "kill 4711; echo OK");
        for command in [
            start_command(Method::Wifi, 120),
            answer_command("ab", true).unwrap(),
            stop_command(1),
        ] {
            assert!(!command.contains('\''), "{command}");
        }
    }

    #[test]
    fn lines_are_read_bounded_and_the_code_is_kept_apart() {
        assert_eq!(parse("PAIR_PID 4711"), Line::Pid(4711));
        assert_eq!(
            parse("PAIR_PHONE 1 method=wifi timeout=120\r"),
            Line::Started(120)
        );
        assert_eq!(
            parse("LISTENING 192.168.2.1:7333"),
            Line::Listening("192.168.2.1:7333".into())
        );
        let code = "WIFI:T:WPA;S:NBT\\;car;P:se\\\\cret;;";
        match parse(&format!("QR {code}")) {
            Line::Code(found) => {
                assert_eq!(found.as_str(), code);
                assert_eq!(format!("{found:?}"), "WifiCode(..)");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse_bytes(format!("QR {code}").as_bytes()),
            Line::Code(_)
        ));
        assert_eq!(
            parse_bytes(b"QR P:\xffkey"),
            Line::Other("QR (not understood)".into())
        );
        let (name, key) = wifi_details(code).unwrap();
        assert_eq!((name.as_str(), key.as_str()), ("NBT;car", "se\\cret"));
        assert!(wifi_details("http://x").is_none());
        assert_eq!(parse("QR none"), Line::NoCode);
        // A code line not understood is never echoed.
        assert_eq!(
            parse("QR P:key\u{7}"),
            Line::Other("QR (not understood)".into())
        );
        assert_eq!(parse("WAITING 110"), Line::Waiting(110));
        assert_eq!(parse("USB connect"), Line::Usb { ready: false });
        assert_eq!(parse("USB ready"), Line::Usb { ready: true });
        assert_eq!(
            parse("PROPOSAL 9f00 123456 Pixel 8 Pro"),
            Line::Proposal {
                id: "9f00".into(),
                code: Some("123456".into()),
                name: "Pixel 8 Pro".into()
            }
        );
        assert_eq!(
            parse("PROPOSAL 9f01 usb Galaxy"),
            Line::Proposal {
                id: "9f01".into(),
                code: None,
                name: "Galaxy".into()
            }
        );
        for bad in [
            "PROPOSAL XYZ 123456 a",
            "PROPOSAL 9f 12345 a",
            "PROPOSAL 9f",
        ] {
            assert!(matches!(parse(bad), Line::Other(_)), "{bad}");
        }
        assert_eq!(parse("EXPIRED 9f00"), Line::Expired("9f00".into()));
        assert_eq!(
            parse("RESULT PAIRED Pixel\u{1b}[2J 8"),
            Line::Result(Outcome::Paired("Pixel[2J 8".into()))
        );
        assert_eq!(parse("RESULT TIMEOUT"), Line::Result(Outcome::Timeout));
        assert_eq!(
            parse("RESULT UNAVAILABLE network-unavailable"),
            Line::Result(Outcome::Unavailable("network-unavailable".into()))
        );
        assert_eq!(
            parse("RESULT BUSY the manager is in use"),
            Line::Result(Outcome::Busy("the manager is in use".into()))
        );
        assert_eq!(parse("RESULT USAGE"), Line::Result(Outcome::Usage));
        assert_eq!(parse(&"x".repeat(1000)), Line::Other("x".repeat(200)));
    }

    #[test]
    fn results_say_what_to_do() {
        let paired = message(Some(&Outcome::Paired("Pixel".into())), Some(0), true);
        assert_eq!(
            paired,
            (
                true,
                "Paired with Pixel. The NBT Manager phone app connects from now on.".into()
            )
        );
        for (outcome, words) in [
            (Outcome::Refused("cancelled".into()), "cancelled"),
            (Outcome::Timeout, "in time"),
            (Outcome::Stopped, "stopped"),
            (
                Outcome::Unavailable("network-unavailable".into()),
                "Wi-Fi is off",
            ),
            (Outcome::Unavailable("connection-usb".into()), "USB only"),
            (Outcome::Busy("usb-busy".into()), "unplug"),
            (Outcome::Busy("the manager is in use".into()), "in use"),
        ] {
            let (ok, text) = message(Some(&outcome), Some(1), true);
            assert!(!ok && text.contains(words), "{text}");
        }
        assert!(message(None, Some(2), false).1.contains("Update it"));
        assert!(message(None, Some(4), false).1.contains("not installed"));
        assert!(message(None, Some(1), true).1.contains("without a result"));
    }
}
