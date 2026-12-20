// SPDX-License-Identifier: MPL-2.0
//! The head units NBT Manager runs on, and which one answered.
//!
//! [`PROFILES`] holds what differs between them, one entry each, as the
//! manager's `include/nbt/platform/unit.hpp` does: the release platform, the
//! programs' CPU, the software builds, the plugin folder and whether it is
//! remounted, the capture shim. Everything unit-specific in the installer reads
//! it; nothing else names a unit.
//!
//! After Connect the installer reads the unit once (read-only): its processor
//! (`uname -p`), its software build (`/opt/sys/etc/nbt_version.txt`, the
//! manager's `docs/head-unit-builds.md`) as a cross-check, and whether it has
//! Wi-Fi Direct (`wifidir_app`), the link the phone app joins: units of the
//! early Evo software family have none.

/// What differs between the head units, one entry each.
#[derive(Debug, PartialEq, Eq)]
pub struct Profile {
    /// For people, in a sentence: "NBT Evo", "original NBT".
    pub name: &'static str,
    /// `platform=` of its releases.
    pub platform: &'static str,
    /// `e_machine` of its programs: EM_ARM (40), EM_386 (3).
    pub elf_machine: u8,
    /// `uname -p` starts with it.
    pub processor: &'static str,
    /// Its builds in `nbt_version.txt` start with it.
    pub build_prefix: &'static str,
    /// iDrive's folder whose `Plugins/NbtManager` is NBT Manager's plugin.
    pub hmi_root: &'static str,
    /// iDrive's other plugin folder, where other tools install theirs.
    pub other_plugins: &'static str,
    /// Mounted read-only at boot and remounted writable around a plugin
    /// write (`mount -uw`); `None`: always writable.
    pub partition: Option<&'static str>,
    /// The capture shim (iDrive's `starter.cfg`) exists on this unit.
    pub capture: bool,
    /// Before `.nbtr` in its release files' names (`nbt-manager-0.49.0-x86.nbtr`),
    /// and after the installer's own files for it; empty for NBT Evo.
    pub tag: &'static str,
}

impl Profile {
    /// iDrive's plugin folder NBT Manager installs into.
    pub fn plugins(&self) -> String {
        format!("{}/Plugins", self.hmi_root)
    }

    /// The name at the start of a sentence: "Original NBT".
    pub fn title(&self) -> String {
        let mut name = self.name.to_owned();
        if let Some(first) = name.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        name
    }
}

/// BMW NBT Evo (iDrive 6), ARMv7: the plugin partition is read-only at boot.
pub static EVO: Profile = Profile {
    name: "NBT Evo",
    platform: "qnx6.5-armv7le",
    elf_machine: 40,
    processor: "arm",
    build_prefix: "NBTevo_",
    hmi_root: "/opt/hmi/ID5/data/ro",
    other_plugins: "/var/opt/hmi/data/ID5/Plugins",
    partition: Some("/net/hu-omap/fs/sda0"),
    capture: true,
    tag: "",
};

/// The original NBT (HU_NBT), Intel Atom: iDrive scans BMW's read-only
/// `/opt/hmi/data/ro/Plugins`, then this writable folder's `Plugins`.
pub static ORIGINAL_NBT: Profile = Profile {
    name: "original NBT",
    platform: "qnx6.5-x86",
    elf_machine: 3,
    processor: "x86",
    build_prefix: "NBT_",
    hmi_root: "/var/opt/hmi/data/rw",
    other_plugins: "/opt/hmi/data/ro/Plugins",
    partition: None,
    capture: false,
    tag: "-x86",
};

/// Every unit, NBT Evo first.
pub static PROFILES: [&Profile; 2] = [&EVO, &ORIGINAL_NBT];

/// The unit whose releases carry `platform=`.
pub fn by_platform(platform: &str) -> Option<&'static Profile> {
    PROFILES.into_iter().find(|unit| unit.platform == platform)
}

/// The unit a release file's name is for: the one whose tag ends it (before
/// `.nbtr` and a `-beta` marker), else NBT Evo, whose names carry none.
pub fn by_file_name(name: &str) -> &'static Profile {
    let stem = name.strip_suffix(".nbtr").unwrap_or(name);
    let stem = stem.strip_suffix("-beta").unwrap_or(stem);
    PROFILES
        .into_iter()
        .find(|unit| !unit.tag.is_empty() && stem.ends_with(unit.tag))
        .unwrap_or(&EVO)
}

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
    /// The unit by its processor, the build agreeing: `None` for a processor
    /// no profile has, or a build of the other unit.
    pub fn profile(&self) -> Option<&'static Profile> {
        let unit = PROFILES.into_iter().find(|unit| {
            self.processor == unit.processor
                || (unit.processor == "arm" && self.processor.starts_with("arm"))
        })?;
        let other = self.build.as_deref().is_some_and(|build| {
            PROFILES.into_iter().any(|other| {
                other != unit
                    && build.starts_with(other.build_prefix)
                    && !build.starts_with(unit.build_prefix)
            })
        });
        (!other).then_some(unit)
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

/// [`COMMAND`]'s output; `None` when it is not understood. The build is the
/// version file's first line; lines after it are ignored.
pub fn parse(stdout: &[u8]) -> Option<Unit> {
    let text = std::str::from_utf8(stdout).ok()?;
    let mut lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.is_empty())
        .collect();
    if lines.pop()? != END || lines.contains(&END) {
        return None;
    }
    let wifi_direct = lines.last() == Some(&WIFI_DIRECT);
    if wifi_direct {
        lines.pop();
    }
    let (&processor, file) = lines.split_first()?;
    if processor.len() > 32
        || !processor
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let build = file
        .first()
        .filter(|line| build_ok(line))
        .map(|line| line.to_string());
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
        assert_eq!(evo.profile(), Some(&EVO));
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
        assert_eq!(bare.profile(), Some(&EVO));
        assert_eq!(
            parse(b"x86\nnbt-unit-end\n").unwrap().profile(),
            Some(&ORIGINAL_NBT)
        );
        let named = parse(b"x86\nNBT_I13072A\n\nnbt-unit-end\n").unwrap();
        assert_eq!(named.profile(), Some(&ORIGINAL_NBT));
        assert_eq!(named.describe(), "software NBT_I13072A");
        assert_eq!(unit("x86", None).describe(), "x86 processor");
        // An unknown build does not decide; the other unit's build refuses.
        assert_eq!(unit("armle", Some("ID6_X")).profile(), Some(&EVO));
        assert_eq!(unit("armle", Some("NBT_I13072A")).profile(), None);
        assert_eq!(unit("x86", Some("NBTevo_Y21432J")).profile(), None);
        // A Linux desktop (tests) or anything else is no head unit we know.
        assert_eq!(parse(b"x86_64\nnbt-unit-end\n").unwrap().profile(), None);
        assert_eq!(parse(b"unknown\nnbt-unit-end\n").unwrap().profile(), None);
        // Lines after the build in the version file are ignored.
        let more = parse(b"armle\nNBTevo_Y21432J\r\nmore\n\nwifi-direct\nnbt-unit-end\n").unwrap();
        assert!(more.wifi_direct && more.build.as_deref() == Some("NBTevo_Y21432J"));
    }

    #[test]
    fn refuses_what_it_does_not_understand() {
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"armle\n"), None);
        assert_eq!(parse(b"nbt-unit-end\n"), None);
        assert_eq!(parse(b"armle\nnbt-unit-end\nextra\n"), None);
        assert_eq!(parse(b"armle\nnbt-unit-end\nnbt-unit-end\n"), None);
        assert_eq!(parse(b"arm le\nnbt-unit-end\n"), None);
        assert_eq!(parse(&[0xff, b'\n']), None);
        // A malformed build line is dropped, the processor kept.
        assert_eq!(
            parse(b"armle\nNBTevo Y21432J\nnbt-unit-end\n"),
            Some(unit("armle", None))
        );
    }

    #[test]
    fn profiles_follow_the_manager() {
        assert_eq!(by_platform("qnx6.5-armv7le"), Some(&EVO));
        assert_eq!(by_platform("qnx6.5-x86"), Some(&ORIGINAL_NBT));
        assert_eq!(by_platform("qnx6.6-armv7le"), None);
        assert_eq!(EVO.plugins(), "/opt/hmi/ID5/data/ro/Plugins");
        assert_eq!(ORIGINAL_NBT.plugins(), "/var/opt/hmi/data/rw/Plugins");
        assert_eq!(ORIGINAL_NBT.title(), "Original NBT");
        for (name, unit) in [
            ("nbt-manager-0.49.0.nbtr", &EVO),
            ("nbt-manager-0.49.0-beta.nbtr", &EVO),
            ("nbt-manager-0.49.0-x86.nbtr", &ORIGINAL_NBT),
            ("nbt-manager-0.49.0-x86-beta.nbtr", &ORIGINAL_NBT),
        ] {
            assert_eq!(by_file_name(name), unit, "{name}");
        }
    }
}
