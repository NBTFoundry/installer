// SPDX-License-Identifier: MPL-2.0
use rsa::{
    RsaPublicKey,
    pkcs1v15::{Signature, VerifyingKey},
    pkcs8::DecodePublicKey,
    signature::Verifier,
    traits::PublicKeyParts,
};
use sha2::{Digest, Sha256};

use crate::unit;

/* The fixed roles of every format; NBTRLS2 adds capture_lib, NBTRLS3 up to
 * eight named components, NBTRLS4 compresses each component as one zstd
 * frame (NBT Manager's docs/manager-release.md). */
const ROLES: [&str; 8] = [
    "launcher",
    "gui",
    "worker",
    "plugin_lib",
    "plugin_manifest",
    "plugin_xml",
    "plugin_text",
    "plugin_images",
];
const CAPTURE: &str = "capture_lib";
const RUNNER: &str = "runner";
const MAX_NAMED: usize = 8;
const SIGNATURE_SIZE: usize = 384;
const MAX_MANIFEST: usize = 4096;
const MAX_COMPONENT: u64 = 64 * 1024 * 1024;
const MAX_PAYLOAD: u64 = 128 * 1024 * 1024;
/* The car decodes with a window of at most 8 MiB (NBT_ZSTD_WINDOW_LOG_MAX). */
const MAX_WINDOW: u64 = 8 * 1024 * 1024;

pub struct Release {
    pub version: String,
    /// The head unit it is for (`platform=`): its programs are that unit's ELF.
    pub unit: &'static unit::Profile,
    pub sequence: u64,
    pub compatibility: String,
    #[allow(dead_code)]
    pub format_version: u8,
    #[allow(dead_code)]
    pub component_count: usize,
    /* Where the launcher is stored in the release: zstd compressed when
     * `compressed` (launcher() gives it unpacked), and its unpacked size. */
    pub launcher: std::ops::Range<usize>,
    pub launcher_size: u64,
    pub compressed: bool,
    #[allow(dead_code)]
    pub capture_lib: Option<std::ops::Range<usize>>,
}

/* The verified release's launcher, unpacked. */
#[allow(dead_code)]
pub fn launcher<'a>(
    bytes: &'a [u8],
    release: &Release,
) -> Result<std::borrow::Cow<'a, [u8]>, &'static str> {
    let stored = &bytes[release.launcher.clone()];
    if release.compressed {
        unpack(stored, release.launcher_size).map(std::borrow::Cow::Owned)
    } else {
        Ok(std::borrow::Cow::Borrowed(stored))
    }
}

/* One zstd frame that decodes to exactly `size` bytes, with nothing after it. */
fn unpack(stored: &[u8], size: u64) -> Result<Vec<u8>, &'static str> {
    use std::io::Read;
    let mut source = stored;
    let mut decoder =
        ruzstd::decoding::StreamingDecoder::new_with_max_window_size(&mut source, MAX_WINDOW)
            .map_err(|_| "invalid component")?;
    let mut out = Vec::with_capacity(size as usize);
    let mut block = [0u8; 65536];
    loop {
        let n = decoder.read(&mut block).map_err(|_| "invalid component")?;
        if n == 0 {
            break;
        }
        if out.len() + n > size as usize {
            return Err("invalid component");
        }
        out.extend_from_slice(&block[..n]);
    }
    drop(decoder);
    if out.len() as u64 != size || !source.is_empty() {
        return Err("invalid component");
    }
    Ok(out)
}

/* The release formats this installer reads, as the catalog's `format` names them. */
#[allow(dead_code)]
pub const FORMATS: [&str; 4] = ["NBTRLS1", "NBTRLS2", "NBTRLS3", "NBTRLS4"];

#[allow(dead_code)]
pub fn readable(format: &str) -> bool {
    FORMATS.contains(&format)
}

#[allow(dead_code)]
pub fn supports_capability_format(stdout: &[u8], format: &str) -> bool {
    let Ok(text) = std::str::from_utf8(stdout) else {
        return false;
    };
    text.lines().any(|line| {
        line.strip_prefix("formats=")
            .is_some_and(|list| list.split(',').any(|token| token == format))
    })
}

fn field<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    name: &str,
) -> Result<&'a str, &'static str> {
    let line = lines.next().ok_or("missing field")?;
    line.strip_prefix(name)
        .and_then(|s| s.strip_prefix('='))
        .ok_or("invalid field")
}

fn token(text: &str, upper: bool) -> bool {
    !text.is_empty()
        && text.len() <= 48
        && text.bytes().all(|c| {
            c.is_ascii_lowercase()
                || c.is_ascii_digit()
                || matches!(c, b'-' | b'_' | b'.')
                || (upper && c.is_ascii_uppercase())
        })
}

fn number(text: &str) -> Result<u64, &'static str> {
    if text.is_empty() || text.starts_with('0') || !text.bytes().all(|c| c.is_ascii_digit()) {
        return Err("invalid integer");
    }
    text.parse::<u64>().map_err(|_| "invalid integer")
}

fn bridge_line(text: &str, previous: &mut u16) -> Result<(), &'static str> {
    let (version, caps) = text.split_once('|').ok_or("invalid bridge")?;
    let (major, minor) = version.split_once('.').ok_or("invalid bridge")?;
    fn part(text: &str) -> Result<u16, &'static str> {
        if text.is_empty()
            || (text.len() > 1 && text.starts_with('0'))
            || !text.bytes().all(|b| b.is_ascii_digit())
        {
            return Err("invalid bridge version");
        }
        text.parse().map_err(|_| "invalid bridge version")
    }
    let major = part(major)?;
    part(minor)?;
    if major <= *previous || caps.len() > 255 {
        return Err("invalid bridge");
    }
    let mut names = Vec::new();
    if !caps.is_empty() {
        for name in caps.split(',') {
            if name.is_empty()
                || name.len() > 24
                || !name.as_bytes()[0].is_ascii_lowercase()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                || names.contains(&name)
            {
                return Err("invalid bridge capabilities");
            }
            names.push(name);
        }
    }
    *previous = major;
    Ok(())
}

fn valid_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub fn hash_hex(data: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(data) {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

/* A named component: [a-z][a-z0-9_]{0,23}. */
fn component_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 24
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/* The name the next manifest line gives as `<name>_size=`. */
fn next_name(line: &str) -> Option<&str> {
    line.split_once('=')
        .and_then(|(key, _)| key.strip_suffix("_size"))
        .filter(|name| component_name(name))
}

/* A 32-bit little-endian ELF for `machine` (EM_ARM, EM_386): a shared
 * library when `plugin`, else a program or a library. */
fn unit_elf(data: &[u8], machine: u8, plugin: bool) -> bool {
    data.len() >= 52
        && &data[..7] == b"\x7fELF\x01\x01\x01"
        && data[18..20] == [machine, 0]
        && if plugin {
            data[16..18] == [3, 0]
        } else {
            matches!(&data[16..18], [2, 0] | [3, 0])
        }
}

pub fn verify(
    bytes: &[u8],
    public_key: &[u8],
    compatibility: Option<&str>,
) -> Result<Release, &'static str> {
    if bytes.len() < 16 {
        return Err("invalid release header");
    }
    let format_version: u8 = match &bytes[..8] {
        b"NBTRLS1\n" => 1,
        b"NBTRLS2\n" => 2,
        b"NBTRLS3\n" => 3,
        b"NBTRLS4\n" => 4,
        b"NBTRLS5\n" | b"NBTRLS6\n" | b"NBTRLS7\n" | b"NBTRLS8\n" | b"NBTRLS9\n" => {
            return Err("this release needs a newer installer");
        }
        _ => return Err("invalid release header"),
    };
    let len = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let sig_len = u32::from_be_bytes(bytes[12..16].try_into().unwrap()) as usize;
    if len == 0 || len > MAX_MANIFEST || sig_len != SIGNATURE_SIZE {
        return Err("invalid release lengths");
    }
    let manifest_end = 16usize.checked_add(len).ok_or("invalid release lengths")?;
    let payload_start = manifest_end
        .checked_add(sig_len)
        .ok_or("invalid release lengths")?;
    if payload_start > bytes.len() || public_key.len() > 16384 {
        return Err("invalid release lengths");
    }
    let key_text = std::str::from_utf8(public_key).map_err(|_| "invalid manager key")?;
    let key = RsaPublicKey::from_public_key_pem(key_text).map_err(|_| "invalid manager key")?;
    if key.n().bits() != 3072 {
        return Err("invalid manager key");
    }
    let signature = Signature::try_from(&bytes[manifest_end..payload_start])
        .map_err(|_| "invalid signature")?;
    VerifyingKey::<Sha256>::new(key)
        .verify(&bytes[..manifest_end], &signature)
        .map_err(|_| "invalid signature")?;
    let manifest = std::str::from_utf8(&bytes[16..manifest_end]).map_err(|_| "invalid manifest")?;
    if !manifest.ends_with('\n') || !manifest.is_ascii() || manifest.contains('\0') {
        return Err("invalid manifest");
    }
    let mut lines = manifest.split_terminator('\n').peekable();
    let version = field(&mut lines, "version")?;
    if !token(version, true) {
        return Err("invalid version");
    }
    let sequence = number(field(&mut lines, "sequence")?)?;
    let unit = unit::by_platform(field(&mut lines, "platform")?).ok_or("incompatible platform")?;
    let compat = field(&mut lines, "compat")?;
    if !token(compat, false) || compatibility.is_some_and(|expected| expected != compat) {
        return Err("incompatible release");
    }
    let mut previous = 0u16;
    let mut bridge_count = 0;
    while lines.peek().is_some_and(|line| line.starts_with("bridge=")) {
        if bridge_count == 2 {
            return Err("too many bridge majors");
        }
        bridge_line(field(&mut lines, "bridge")?, &mut previous)?;
        bridge_count += 1;
    }
    // NBTRLS4: the SHA-256 of every stored (compressed) byte, signed.
    let compressed = format_version == 4;
    let stored_digest = if compressed {
        Some(field(&mut lines, "stored_sha256")?).filter(|d| valid_hash(d))
    } else {
        None
    };
    if compressed && stored_digest.is_none() {
        return Err("invalid manifest");
    }
    let mut names: Vec<&str> = ROLES.to_vec();
    if format_version == 2 {
        names.push(CAPTURE);
    }
    let mut pos = payload_start;
    let mut total = 0u64;
    let mut unpacked = 0u64;
    let mut launcher = 0..0;
    let mut launcher_size = 0;
    let mut capture_lib = None;
    let mut packed = Vec::new();
    let mut index = 0;
    loop {
        if index == names.len() {
            // NBTRLS3 and 4: named components after the fixed roles, until the end.
            let Some(&line) = lines.peek().filter(|_| format_version >= 3) else {
                break;
            };
            let name = next_name(line).ok_or("invalid component")?;
            if names.contains(&name) || names.len() == ROLES.len() + MAX_NAMED {
                return Err("invalid component");
            }
            names.push(name);
        }
        let role = names[index];
        // The fixed programs and the named ones this installer knows are the
        // unit's ELF; any other named component is only hashed.
        let is_elf = index < 4 || role == CAPTURE || role == RUNNER;
        let must_be_so = index == 3 || role == CAPTURE;
        let size = number(field(&mut lines, &format!("{role}_size"))?)?;
        let hash = field(&mut lines, &format!("{role}_sha256"))?;
        let stored = if compressed {
            number(field(&mut lines, &format!("{role}_stored_size"))?)?
        } else {
            size
        };
        if !valid_hash(hash)
            || size > MAX_COMPONENT
            || stored > MAX_COMPONENT
            || (is_elf && size < 52)
        {
            return Err("invalid component");
        }
        total = total
            .checked_add(stored)
            .filter(|v| *v <= MAX_PAYLOAD)
            .ok_or("release too large")?;
        unpacked = unpacked
            .checked_add(size)
            .filter(|v| *v <= MAX_PAYLOAD)
            .ok_or("release too large")?;
        let end = pos
            .checked_add(stored as usize)
            .filter(|v| *v <= bytes.len())
            .ok_or("truncated release")?;
        if index == 0 {
            launcher = pos..end;
            launcher_size = size;
        } else if role == CAPTURE {
            capture_lib = Some(pos..end);
        }
        if compressed {
            // Unpacked once every stored byte is known to be the signed ones.
            packed.push((pos..end, size, hash, is_elf, must_be_so));
        } else {
            let payload = &bytes[pos..end];
            if hash_hex(payload) != hash
                || (is_elf && !unit_elf(payload, unit.elf_machine, must_be_so))
            {
                return Err("invalid component");
            }
        }
        pos = end;
        index += 1;
    }
    if lines.next().is_some() || pos != bytes.len() {
        return Err("unexpected release data");
    }
    if let Some(digest) = stored_digest {
        if hash_hex(&bytes[payload_start..]) != digest {
            return Err("invalid component");
        }
        for (range, size, hash, is_elf, must_be_so) in packed {
            let payload = unpack(&bytes[range], size)?;
            if hash_hex(&payload) != hash
                || (is_elf && !unit_elf(&payload, unit.elf_machine, must_be_so))
            {
                return Err("invalid component");
            }
        }
    }
    Ok(Release {
        version: version.to_owned(),
        unit,
        sequence,
        compatibility: compat.to_owned(),
        format_version,
        component_count: names.len(),
        launcher,
        launcher_size,
        compressed,
        capture_lib,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /* Packages made by NBT Manager's own packer (tools/package_release.py), so
     * the verifier is checked against real packer output; see
     * tests/fixtures/release/regenerate.py. */
    const PUBLIC: &[u8] = include_bytes!("../tests/fixtures/release/release.pub");
    const RELEASE_V1: &[u8] = include_bytes!("../tests/fixtures/release/release-v1.nbtr");
    const RELEASE_V2: &[u8] = include_bytes!("../tests/fixtures/release/release-v2.nbtr");
    /* NBTRLS3: capture_lib, runner and a component this installer does not know. */
    const RELEASE_V3: &[u8] = include_bytes!("../tests/fixtures/release/release-v3.nbtr");
    /* NBTRLS4: v3's components, each one zstd frame. */
    const RELEASE_V4: &[u8] = include_bytes!("../tests/fixtures/release/release-v4.nbtr");
    /* v4 for the original NBT: platform qnx6.5-x86, EM_386 programs. */
    const RELEASE_X86: &[u8] = include_bytes!("../tests/fixtures/release/release-x86.nbtr");
    /* v1 with one manifest field broken and a valid signature: a sequence
     * with a leading zero, malformed or out-of-order bridge lines, a path in
     * the compatibility, a repeated field. */
    const MALFORMED: [&[u8]; 8] = [
        include_bytes!("../tests/fixtures/release/malformed-1.nbtr"),
        include_bytes!("../tests/fixtures/release/malformed-2.nbtr"),
        include_bytes!("../tests/fixtures/release/malformed-3.nbtr"),
        include_bytes!("../tests/fixtures/release/malformed-4.nbtr"),
        include_bytes!("../tests/fixtures/release/malformed-5.nbtr"),
        include_bytes!("../tests/fixtures/release/malformed-6.nbtr"),
        include_bytes!("../tests/fixtures/release/malformed-7.nbtr"),
        include_bytes!("../tests/fixtures/release/malformed-8.nbtr"),
    ];

    /* The 128-byte ARM ELF stand-ins the fixtures were packed from. */
    fn elf(object_type: u8) -> [u8; 128] {
        let mut elf = [0u8; 128];
        elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        elf[16] = object_type;
        elf[18] = 40;
        elf
    }

    #[test]
    fn verifies_real_packer_output_and_rejects_tampering() {
        let bytes = RELEASE_V1.to_vec();
        let release = verify(&bytes, PUBLIC, Some("demo-1")).unwrap();
        assert_eq!(
            (
                release.version.as_str(),
                release.sequence,
                release.compatibility.as_str()
            ),
            ("v1", 1, "demo-1")
        );
        assert_eq!(&bytes[release.launcher.clone()], elf(2).as_slice());
        assert!(verify(&bytes, PUBLIC, Some("other")).is_err());
        for pos in [0, 16, bytes.len() - 1] {
            let mut tampered = bytes.clone();
            tampered[pos] ^= 1;
            assert!(verify(&tampered, PUBLIC, None).is_err());
        }
        assert!(verify(&bytes[..bytes.len() - 1], PUBLIC, None).is_err());
        let mut extra = bytes.clone();
        extra.push(1);
        assert!(verify(&extra, PUBLIC, None).is_err());
        for (index, malformed) in MALFORMED.iter().enumerate() {
            assert!(
                verify(malformed, PUBLIC, None).is_err(),
                "malformed-{}.nbtr was accepted",
                index + 1
            );
        }

        // NBTRLS2 with capture_lib (component 9, ARM ET_DYN)
        let rel_v2 = verify(RELEASE_V2, PUBLIC, Some("demo-1")).unwrap();
        assert_eq!((rel_v2.format_version, rel_v2.component_count), (2, 9));
        assert_eq!(&RELEASE_V2[rel_v2.capture_lib.unwrap()], elf(3).as_slice());
        assert!(supports_capability_format(
            b"formats=NBTRLS1,NBTRLS2\n",
            "NBTRLS2"
        ));
        assert!(!supports_capability_format(b"formats=NBTRLS1\n", "NBTRLS2"));

        // NBTRLS3: named components, an unknown one only hashed
        let rel_v3 = verify(RELEASE_V3, PUBLIC, Some("demo-1")).unwrap();
        assert_eq!((rel_v3.format_version, rel_v3.component_count), (3, 11));
        assert_eq!(&RELEASE_V3[rel_v3.capture_lib.unwrap()], elf(3).as_slice());
        let mut tampered = RELEASE_V3.to_vec();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(verify(&tampered, PUBLIC, None).is_err());
        // The NBTRLS3 manifest under another header: refused.
        let mut relabelled = RELEASE_V3.to_vec();
        relabelled[6] = b'2';
        assert!(verify(&relabelled, PUBLIC, None).is_err());
        assert!(next_name("runner_size=52").is_some());
        assert!(next_name("Runner_size=52").is_none());
        assert!(next_name("runner_sha256=00").is_none());
        assert!(next_name(&format!("{}_size=1", "a".repeat(25))).is_none());
    }

    #[test]
    fn verifies_compressed_release() {
        let rel = verify(RELEASE_V4, PUBLIC, Some("demo-1")).unwrap();
        assert_eq!((rel.format_version, rel.component_count), (4, 11));
        assert!(rel.compressed);
        assert_eq!(rel.launcher_size, 128);
        assert_eq!(
            launcher(RELEASE_V4, &rel).unwrap().as_ref(),
            elf(2).as_slice()
        );
        assert_eq!(
            unpack(&RELEASE_V4[rel.capture_lib.unwrap()], 128).unwrap(),
            elf(3).as_slice()
        );
        // Any stored byte changed: the signed stored digest no longer matches.
        let payload = RELEASE_V4.len() - (rel.launcher.end - rel.launcher.start) - 1;
        for pos in [rel.launcher.start, payload, RELEASE_V4.len() - 1] {
            let mut tampered = RELEASE_V4.to_vec();
            tampered[pos] ^= 1;
            assert!(verify(&tampered, PUBLIC, None).is_err());
        }
        // The NBTRLS4 manifest under another header: refused.
        for digit in *b"35" {
            let mut relabelled = RELEASE_V4.to_vec();
            relabelled[6] = digit;
            assert!(verify(&relabelled, PUBLIC, None).is_err());
        }
        let mut newer = RELEASE_V4.to_vec();
        newer[6] = b'9';
        assert_eq!(
            verify(&newer, PUBLIC, None).err(),
            Some("this release needs a newer installer")
        );
        // Frames that decode to more, less or with bytes after them.
        let frame = &RELEASE_V4[rel.launcher.clone()];
        assert!(unpack(frame, 127).is_err());
        assert!(unpack(frame, 129).is_err());
        let mut trailing = frame.to_vec();
        trailing.push(0);
        assert!(unpack(&trailing, 128).is_err());
        assert!(unpack(&frame[..frame.len() - 1], 128).is_err());
    }

    #[test]
    fn each_unit_takes_its_own_programs() {
        let evo = verify(RELEASE_V4, PUBLIC, Some("demo-1")).unwrap();
        assert_eq!(evo.unit, &unit::EVO);
        let x86 = verify(RELEASE_X86, PUBLIC, Some("demo-1")).unwrap();
        assert_eq!(
            (x86.unit, x86.version.as_str(), x86.sequence),
            (&unit::ORIGINAL_NBT, "v4", 4)
        );
        let launcher = launcher(RELEASE_X86, &x86).unwrap();
        assert_eq!((launcher[16], launcher[18]), (2, 3));
        // A program for the other CPU is refused.
        let mut x86_elf = elf(2);
        x86_elf[18] = 3;
        assert!(unit_elf(&elf(2), 40, false) && !unit_elf(&elf(2), 3, false));
        assert!(unit_elf(&x86_elf, 3, false) && !unit_elf(&x86_elf, 40, false));
        assert!(!unit_elf(&elf(2), 40, true) && unit_elf(&elf(3), 40, true));
        // The platform line is signed: another one breaks the signature.
        let at = RELEASE_X86
            .windows(10)
            .position(|w| w == b"qnx6.5-x86")
            .unwrap();
        let mut relabelled = RELEASE_X86.to_vec();
        relabelled[at + 7] = b'y';
        assert_eq!(
            verify(&relabelled, PUBLIC, None).err(),
            Some("invalid signature")
        );
    }
}
