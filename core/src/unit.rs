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
//! (`uname -p`, on the EntryNav2 `linux-` and `uname -m`), its software build
//! (`/opt/sys/etc/nbt_version.txt`, `/etc/version` on the EntryNav2, the
//! manager's `docs/head-unit-builds.md`) as a cross-check, and whether it has
//! Wi-Fi Direct (`wifidir_app`), the link the phone app joins: units of the
//! early Evo software family have none.

/// A system's own tools: commands every unit runs, as each system has them.
#[derive(Debug, PartialEq, Eq)]
pub struct System {
    /// Remounts the partition named after it writable, and read-only again.
    pub writable: &'static str,
    pub read_only: &'static str,
    /// Restarts the whole head unit.
    pub restart: &'static str,
    /// Prints the system log.
    pub log: &'static str,
    pub processes: &'static str,
    /// What the system says of the programs it starts.
    pub services: &'static str,
}

static QNX: System = System {
    writable: "mount -uw",
    read_only: "mount -ur",
    restart: "OnOffDSICommander appreset",
    log: "sloginfo",
    processes: "pidin arg",
    services: "cat /dev/starter/status/overview",
};

static LINUX: System = System {
    writable: "mount -o remount,rw",
    read_only: "sync; mount -o remount,ro",
    restart: "systemctl reboot",
    log: "journalctl --boot --no-pager; dmesg",
    processes: "ps",
    services: "systemctl --no-pager list-units",
};

/// What differs between the head units, one entry each.
#[derive(Debug, PartialEq, Eq)]
pub struct Profile {
    /// For people, in a sentence: "NBT EVO", "NBT".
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
    /// write (`System::writable`); `None`: always writable.
    pub partition: Option<&'static str>,
    pub system: &'static System,
    /// The folder mounted at `/var/opt/nbt-manager` while iDrive runs, on a
    /// unit whose data partition is elsewhere.
    pub data: Option<&'static str>,
    /// Applications' files, which NBT Manager keeps apart from its own.
    pub files: &'static str,
    /// The capture shim (iDrive's `starter.cfg`) exists on this unit.
    pub capture: bool,
    /// The car screen may not be used: its display test and switch, and
    /// pairing a phone from the installer.
    pub screen_switch: bool,
    /// Where the head unit answers on the ENET cable.
    pub address: &'static str,
    /// SSH has to be unlocked before, not by the installer: what the owner
    /// needs, said before a release is downloaded or sent.
    pub ssh_unlock: Option<&'static str>,
    /// The first release (its sequence) with the fixes this unit needs: while
    /// no stable one has them, the installer sends the beta that does. 0: any.
    pub stable_from: u64,
    /// Before `.nbtr` in its release files' names (`nbt-manager-0.49.0-x86.nbtr`),
    /// and after the installer's own files for it; empty for NBT EVO.
    pub tag: &'static str,
}

impl Profile {
    /// iDrive's plugin folder NBT Manager installs into.
    pub fn plugins(&self) -> String {
        format!("{}/Plugins", self.hmi_root)
    }

    /// The name at the start of a sentence: "NBT".
    pub fn title(&self) -> String {
        let mut name = self.name.to_owned();
        if let Some(first) = name.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        name
    }
}

/// Where the ENET cable's addressing puts the NBT EVO.
pub const ADDRESS: &str = "169.254.199.119";

/// BMW NBT EVO (iDrive 6), ARMv7: the plugin partition is read-only at boot.
pub static EVO: Profile = Profile {
    name: "NBT EVO",
    platform: "qnx6.5-armv7le",
    elf_machine: 40,
    processor: "arm",
    build_prefix: "NBTevo_",
    hmi_root: "/opt/hmi/ID5/data/ro",
    other_plugins: "/var/opt/hmi/data/ID5/Plugins",
    partition: Some("/net/hu-omap/fs/sda0"),
    system: &QNX,
    data: None,
    files: "/mnt/share/nbt-manager",
    capture: true,
    screen_switch: false,
    address: ADDRESS,
    ssh_unlock: None,
    stable_from: 0,
    tag: "",
};

/// The NBT (HU_NBT), Intel Atom: iDrive scans BMW's read-only
/// `/opt/hmi/data/ro/Plugins`, then this writable folder's `Plugins`.
pub static ORIGINAL_NBT: Profile = Profile {
    name: "NBT",
    platform: "qnx6.5-x86",
    elf_machine: 3,
    processor: "x86",
    build_prefix: "NBT_",
    hmi_root: "/var/opt/hmi/data/rw",
    other_plugins: "/opt/hmi/data/ro/Plugins",
    partition: None,
    system: &QNX,
    data: None,
    files: "/mnt/share/nbt-manager",
    capture: false,
    screen_switch: true,
    address: ADDRESS,
    ssh_unlock: None,
    stable_from: 60_006, // 0.60.6: its menu and applications show on every software
    tag: "-x86",
};

/// The EntryNav2 (HU_ENTRYNAV2), ARMv7 with Linux: its system partition, `/`,
/// is read-only and holds the plugin alone (manager `docs/entrynav2.md`).
pub static ENTRYNAV2: Profile = Profile {
    name: "EntryNav2",
    platform: "linux3.12-armv7hf",
    elf_machine: 40,
    processor: "linux-armv7l",
    build_prefix: "",
    hmi_root: "/opt/hmi/data/ro",
    other_plugins: "/var/opt/hmi/data/rw/Plugins",
    partition: Some("/"),
    system: &LINUX,
    data: Some("/var/local/data/nbt-manager"),
    files: "/var/local/data/nbt-files",
    capture: false,
    screen_switch: false,
    address: "169.254.1.0",
    ssh_unlock: Some(
        "The EntryNav2 needs its SSH unlocked first, which this installer cannot do: a paid code \
         made for the car (about 21 euros, from a third party) opens it, once. Without it NBT \
         Manager cannot be installed. Enter the password that comes with it under Connection \
         settings. What to know: https://nbtfoundry.github.io/compatibility.html#entrynav2",
    ),
    stable_from: 0,
    tag: "-entrynav2",
};

/// Every unit, NBT EVO first.
pub static PROFILES: [&Profile; 3] = [&EVO, &ORIGINAL_NBT, &ENTRYNAV2];

/// Where the other head units answer, when `host` is the address of one: the
/// unit chosen in the window may not be the one in the car. None for an
/// address that was typed or found.
pub fn other_addresses(host: &str) -> Vec<&'static str> {
    // Stands for an NBT EVO's address with another unit answering, in the connection's tests.
    #[cfg(test)]
    if host == "127.0.0.119" {
        return vec!["127.0.0.1"];
    }
    let mut all: Vec<&'static str> = PROFILES.iter().map(|unit| unit.address).collect();
    if !all.contains(&host) {
        return Vec::new();
    }
    all.retain(|address| *address != host);
    all.dedup();
    all
}

/// The unit whose releases carry `platform=`.
pub fn by_platform(platform: &str) -> Option<&'static Profile> {
    PROFILES.into_iter().find(|unit| unit.platform == platform)
}

/// The unit a release file's name is for: the one whose tag ends it (before
/// `.nbtr` and a `-beta` marker), else NBT EVO, whose names carry none.
pub fn by_file_name(name: &str) -> &'static Profile {
    let stem = name.strip_suffix(".nbtr").unwrap_or(name);
    let stem = stem.strip_suffix("-beta").unwrap_or(stem);
    PROFILES
        .into_iter()
        .find(|unit| !unit.tag.is_empty() && stem.ends_with(unit.tag))
        .unwrap_or(&EVO)
}

/// Read-only; the last line acknowledges the whole command.
pub const COMMAND: &str = "if test $(uname -s) = Linux; then echo linux-$(uname -m); if test -r /etc/version; then cat /etc/version; echo; fi; else uname -p; fi; if test -r /opt/sys/etc/nbt_version.txt; then cat /opt/sys/etc/nbt_version.txt; echo; fi; if test -e /opt/conn/bin/wifidir_app; then echo wifi-direct; fi; echo nbt-unit-end";
/// The most output [`COMMAND`] gives on a real unit, with room to spare.
pub const MAX_OUTPUT: usize = 256;
const BUILD_MAX: usize = 47;
const END: &str = "nbt-unit-end";
const WIFI_DIRECT: &str = "wifi-direct";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    /// `armle` on an NBT EVO, `x86` on an NBT, `linux-armv7l` on an EntryNav2.
    pub processor: String,
    /// The build (`NBTevo_Y21432J`, `202306092158`), when the file was there and well formed.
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
                    && !other.build_prefix.is_empty()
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
        // The EntryNav2: Linux on its processor.
        let entry = parse(b"linux-armv7l\n202306092158\n\nnbt-unit-end\n").unwrap();
        assert_eq!(entry.profile(), Some(&ENTRYNAV2));
        assert_eq!(entry.describe(), "software 202306092158");
        assert_eq!(unit("linux-x86_64", None).profile(), None);
        assert_eq!(unit("armle", Some("202306092158")).profile(), Some(&EVO));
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
        assert_eq!(by_platform("linux3.12-armv7hf"), Some(&ENTRYNAV2));
        assert_eq!(by_platform("qnx6.6-armv7le"), None);
        assert_eq!(ENTRYNAV2.plugins(), "/opt/hmi/data/ro/Plugins");
        assert_eq!(EVO.plugins(), "/opt/hmi/ID5/data/ro/Plugins");
        assert_eq!(ORIGINAL_NBT.plugins(), "/var/opt/hmi/data/rw/Plugins");
        assert_eq!(ORIGINAL_NBT.title(), "NBT");
        for (name, unit) in [
            ("nbt-manager-0.49.0.nbtr", &EVO),
            ("nbt-manager-0.49.0-beta.nbtr", &EVO),
            ("nbt-manager-0.49.0-x86.nbtr", &ORIGINAL_NBT),
            ("nbt-manager-0.49.0-x86-beta.nbtr", &ORIGINAL_NBT),
            ("nbt-manager-0.54.0-entrynav2-beta.nbtr", &ENTRYNAV2),
        ] {
            assert_eq!(by_file_name(name), unit, "{name}");
        }
    }

    #[test]
    fn a_units_address_leads_to_the_others() {
        assert_eq!(other_addresses(ADDRESS), [ENTRYNAV2.address]);
        assert_eq!(other_addresses(ENTRYNAV2.address), [ADDRESS]);
        // Typed or found: that one only.
        assert!(other_addresses("192.168.16.50").is_empty());
        assert!(other_addresses("127.0.0.1").is_empty());
    }
}
