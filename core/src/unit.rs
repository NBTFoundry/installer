// SPDX-License-Identifier: MPL-2.0
//! Which head unit answered, read once after Connect (read-only): its
//! processor and its software build (`/opt/sys/etc/nbt_version.txt`, the
//! manager's `docs/head-unit-builds.md`). NBT Manager runs on NBT Evo units
//! only; an original NBT (x86, builds `NBT_…`) gets a clear stop instead of
//! an install that cannot work. It also reads whether the unit has Wi-Fi
//! Direct (`wifidir_app`), the link the phone app joins: units of the early
//! software family have none.

/// Read-only; the last line acknowledges the whole command.
pub const COMMAND: &str = "uname -p; if test -r /opt/sys/etc/nbt_version.txt; then cat /opt/sys/etc/nbt_version.txt; echo; fi; if test -e /opt/conn/bin/wifidir_app; then echo wifi-direct; fi; echo nbt-unit-end";
/// The most output [`COMMAND`] gives on a real unit, with room to spare.
pub const MAX_OUTPUT: usize = 256;
const BUILD_MAX: usize = 47;
const END: &str = "nbt-unit-end";
const WIFI_DIRECT: &str = "wifi-direct";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    /// `uname -p`: `armle` on an NBT Evo, `x86` on an original NBT.
    pub processor: String,
    /// The build (`NBTevo_Y21432J`), when the file was there and well formed.
    pub build: Option<String>,
    /// Wi-Fi Direct's program is there.
    pub wifi_direct: bool,
}

impl Unit {
    /// An original NBT: an x86 processor or an `NBT_` build.
    pub fn original_nbt(&self) -> bool {
        self.processor == "x86" || self.build.as_deref().is_some_and(|b| b.starts_with("NBT_"))
    }

    /// For the user: the build, or the processor when there is none.
    pub fn describe(&self) -> String {
        match &self.build {
            Some(build) => format!("software {build}"),
            None => format!("{} processor", self.processor),
        }
    }
}

fn build_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= BUILD_MAX
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
}

/// [`COMMAND`]'s output; `None` when it is not understood.
pub fn parse(stdout: &[u8]) -> Option<Unit> {
    let text = std::str::from_utf8(stdout).ok()?;
    let mut lines = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.is_empty());
    let processor = lines.next()?;
    if processor == END
        || processor.len() > 32
        || !processor
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let mut build = None;
    let mut next = lines.next()?;
    if next != END && next != WIFI_DIRECT {
        build = build_ok(next).then(|| next.to_string());
        next = lines.next()?;
    }
    let wifi_direct = next == WIFI_DIRECT;
    if wifi_direct {
        next = lines.next()?;
    }
    if next != END || lines.next().is_some() {
        return None;
    }
    Some(Unit {
        processor: processor.to_string(),
        build,
        wifi_direct,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(processor: &str, build: Option<&str>) -> Unit {
        Unit {
            processor: processor.into(),
            build: build.map(str::to_string),
            wifi_direct: false,
        }
    }

    #[test]
    fn reads_evo_and_original_units() {
        let evo = parse(b"armle\nNBTevo_Y21432J\r\n\nnbt-unit-end\n").unwrap();
        assert_eq!(evo, unit("armle", Some("NBTevo_Y21432J")));
        assert!(!evo.original_nbt());
        let wifi = parse(b"armle\nNBTevo_Y21432J\r\n\nwifi-direct\nnbt-unit-end\n").unwrap();
        assert!(wifi.wifi_direct && wifi.build.as_deref() == Some("NBTevo_Y21432J"));
        assert!(
            parse(b"armle\nwifi-direct\nnbt-unit-end\n")
                .unwrap()
                .wifi_direct
        );
        assert!(!evo.wifi_direct);
        let bare = parse(b"armle\nnbt-unit-end\n").unwrap();
        assert_eq!(bare, unit("armle", None));
        assert!(!bare.original_nbt());
        assert!(parse(b"x86\nnbt-unit-end\n").unwrap().original_nbt());
        let named = parse(b"x86\nNBT_I13072A\n\nnbt-unit-end\n").unwrap();
        assert!(named.original_nbt());
        assert_eq!(named.describe(), "software NBT_I13072A");
        assert_eq!(unit("x86", None).describe(), "x86 processor");
        // A Linux desktop (tests) is not an original NBT.
        assert!(!parse(b"x86_64\nnbt-unit-end\n").unwrap().original_nbt());
        assert!(!parse(b"unknown\nnbt-unit-end\n").unwrap().original_nbt());
    }

    #[test]
    fn refuses_what_it_does_not_understand() {
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"armle\n"), None);
        assert_eq!(parse(b"nbt-unit-end\n"), None);
        assert_eq!(parse(b"armle\nNBTevo_Y\nmore\nnbt-unit-end\n"), None);
        assert_eq!(parse(b"armle\nnbt-unit-end\nextra\n"), None);
        assert_eq!(parse(b"arm le\nnbt-unit-end\n"), None);
        assert_eq!(parse(&[0xff, b'\n']), None);
        // A malformed build line is dropped, the processor kept.
        assert_eq!(
            parse(b"armle\nNBTevo Y21432J\nnbt-unit-end\n"),
            Some(unit("armle", None))
        );
    }
}
