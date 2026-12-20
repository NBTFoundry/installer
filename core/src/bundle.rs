// SPDX-License-Identifier: MPL-2.0
//! The signed manager release and the test application embedded at build time
//! (`build.rs`, test kits only), verified again when they are loaded, and a
//! release supplied at run time (the download of a published installer or of
//! the phone app), verified with the same key.

use crate::{release, ssh, unit};
use std::{fs, io::Read, path::Path, sync::Mutex};

/// The largest release read from a file: what `build.rs` accepts to embed.
pub(crate) const MAX_RELEASE: u64 = 128 * 1024 * 1024 + 4112 + 384;

/// A verified manager release: the embedded one, or one supplied at run time.
pub struct Bundle {
    pub release: &'static [u8],
    pub launcher: &'static [u8],
    pub key: &'static [u8],
    pub sha256: String,
    pub compatibility: String,
    pub version: String,
    pub sequence: u64,
    /// The head unit it is for: Install and Update refuse any other.
    pub unit: &'static unit::Profile,
}

impl Bundle {
    pub fn install(&self) -> ssh::Command {
        ssh::Command::Install {
            unit: self.unit,
            launcher: self.launcher,
            release: self.release,
            key: self.key,
            sha256: self.sha256.clone(),
            compatibility: self.compatibility.clone(),
        }
    }

    pub fn update(&self) -> ssh::Command {
        ssh::Command::Update {
            unit: self.unit,
            launcher: self.launcher,
            release: self.release,
            sha256: self.sha256.clone(),
        }
    }
}

static RELEASE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/manager.nbtr"));
static KEY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/manager.pub"));
static TEST_PACKAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/testapp.nbt"));
static TEST_KEY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/testapp.pub"));
static TEST_COMPAT: &str = include_str!(concat!(env!("OUT_DIR"), "/testapp.compat"));

/// Native-owned snapshot: verified bytes remain stable while JS orchestrates commands.
pub struct Snapshot {
    pub bytes: std::sync::Arc<[u8]>,
    pub launcher: std::sync::Arc<[u8]>,
    pub key: std::sync::Arc<[u8]>,
    pub sha256: String,
    pub metadata: release::Release,
}

pub fn snapshot(path: Option<&Path>) -> Option<Snapshot> {
    let mut bytes = Vec::new();
    match path {
        Some(path) => {
            fs::File::open(path)
                .ok()?
                .take(MAX_RELEASE + 1)
                .read_to_end(&mut bytes)
                .ok()?;
        }
        None => bytes.extend_from_slice(RELEASE),
    }
    if bytes.len() as u64 > MAX_RELEASE {
        return None;
    }
    let metadata = release::verify(&bytes, KEY, None).ok()?;
    if let Some(embedded) = load().0 {
        if metadata.sequence < embedded.sequence
            || metadata.compatibility != embedded.compatibility
            || metadata.unit != embedded.unit
        {
            return None;
        }
    }
    let launcher = release::launcher(&bytes, &metadata)
        .ok()?
        .into_owned()
        .into();
    Some(Snapshot {
        sha256: release::hash_hex(&bytes),
        bytes: bytes.into(),
        launcher,
        key: KEY.into(),
        metadata,
    })
}

/// The embedded release when there is one and it verifies, and a line for the
/// log saying which.
pub fn load() -> (Option<Bundle>, String) {
    if RELEASE.is_empty() {
        let message = if KEY.is_empty() {
            "No manager release is bundled in this development build."
        } else {
            "NBT Manager is not built into this installer: it is downloaded, or taken from a release file."
        };
        return (None, message.into());
    }
    match release::verify(RELEASE, KEY, None) {
        Ok(verified) => {
            let message = format!(
                "Verified bundled release: {} for the {} (sequence {}, compatibility {}).",
                verified.version, verified.unit.name, verified.sequence, verified.compatibility
            );
            let sha256 = release::hash_hex(RELEASE);
            match bundle(RELEASE, KEY, verified, sha256) {
                Some(bundle) => (Some(bundle), message),
                None => (None, "Bundled manager release verification failed.".into()),
            }
        }
        Err(_) => (None, "Bundled manager release verification failed.".into()),
    }
}

fn bundle(
    bytes: &'static [u8],
    key: &'static [u8],
    verified: release::Release,
    sha256: String,
) -> Option<Bundle> {
    let launcher = if verified.compressed {
        unpacked_launcher(bytes, &verified, &sha256)?
    } else {
        &bytes[verified.launcher.clone()]
    };
    Some(Bundle {
        release: bytes,
        launcher,
        key,
        sha256,
        compatibility: verified.compatibility,
        version: verified.version,
        sequence: verified.sequence,
        unit: verified.unit,
    })
}

/// The launchers of compressed (NBTRLS4) releases, unpacked once each, by the
/// release's SHA-256: a session's commands hold them as `'static`.
static LAUNCHERS: Mutex<Vec<(String, &'static [u8])>> = Mutex::new(Vec::new());

fn unpacked_launcher(
    bytes: &[u8],
    verified: &release::Release,
    sha256: &str,
) -> Option<&'static [u8]> {
    let mut kept = LAUNCHERS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((_, launcher)) = kept.iter().find(|(hash, _)| hash == sha256) {
        return Some(*launcher);
    }
    let launcher: &'static [u8] = Box::leak(
        release::launcher(bytes, verified)
            .ok()?
            .into_owned()
            .into_boxed_slice(),
    );
    kept.push((sha256.to_owned(), launcher));
    Some(launcher)
}

/// Releases supplied at run time, by SHA-256. A session's commands hold their
/// release as `'static`, so each distinct one stays for the process; the same
/// file supplied again costs no more memory.
static SUPPLIED: Mutex<Vec<(String, &'static [u8])>> = Mutex::new(Vec::new());

/// Whether this build has the manager's public key, to verify a release from
/// a file with.
pub fn takes_files() -> bool {
    !KEY.is_empty()
}

/// A manager release in a file, obtained after this installer was built: the
/// phone app's download. `None` unless it verifies with the built-in key and,
/// beside an embedded release, is for the same head units and not older. A
/// release of either unit is taken: Install and Update check the unit.
pub fn supplied_file(path: &Path) -> Option<Bundle> {
    if !takes_files() {
        return None;
    }
    let embedded = load().0;
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_RELEASE + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() as u64 > MAX_RELEASE {
        return None;
    }
    match embedded {
        Some(e) => supplied(data, KEY, e.sequence, Some((&e.compatibility, e.unit))),
        None => supplied(data, KEY, 0, None),
    }
}

/// `embedded`: the compatibility and unit of a release built in, which a
/// supplied one must share.
fn supplied(
    data: Vec<u8>,
    key: &'static [u8],
    oldest: u64,
    embedded: Option<(&str, &'static unit::Profile)>,
) -> Option<Bundle> {
    let verified = release::verify(&data, key, embedded.map(|(compat, _)| compat)).ok()?;
    if verified.sequence < oldest || embedded.is_some_and(|(_, unit)| unit != verified.unit) {
        return None;
    }
    let sha256 = release::hash_hex(&data);
    let mut kept = SUPPLIED.lock().unwrap_or_else(|p| p.into_inner());
    let bytes = match kept.iter().find(|(hash, _)| *hash == sha256) {
        Some((_, bytes)) => *bytes,
        None => {
            let bytes: &'static [u8] = Box::leak(data.into_boxed_slice());
            kept.push((sha256.clone(), bytes));
            bytes
        }
    };
    bundle(bytes, key, verified, sha256)
}

/// The test application's first package, when the build embedded one.
pub fn test_app() -> Option<ssh::TestApp> {
    (!TEST_PACKAGE.is_empty()).then(|| ssh::TestApp {
        package: TEST_PACKAGE,
        key: TEST_KEY,
        compatibility: TEST_COMPAT.to_owned(),
        sha256: release::hash_hex(TEST_PACKAGE),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBLIC: &[u8] = include_bytes!("../tests/fixtures/release/release.pub");
    const RELEASE_V1: &[u8] = include_bytes!("../tests/fixtures/release/release-v1.nbtr");
    const RELEASE_X86: &[u8] = include_bytes!("../tests/fixtures/release/release-x86.nbtr");
    const EVO: Option<(&str, &unit::Profile)> = Some(("demo-1", &unit::EVO));

    #[test]
    fn a_supplied_release_must_verify_and_not_go_back() {
        let first = supplied(RELEASE_V1.to_vec(), PUBLIC, 1, EVO).unwrap();
        assert_eq!((first.version.as_str(), first.sequence), ("v1", 1));
        assert_eq!(first.release, RELEASE_V1);
        assert_eq!(first.sha256, release::hash_hex(RELEASE_V1));
        assert_eq!(first.launcher.len(), 128);
        // The same release again is the same memory.
        // Without an embedded release: any release the key signed.
        let again = supplied(RELEASE_V1.to_vec(), PUBLIC, 0, None).unwrap();
        assert!(std::ptr::eq(first.release, again.release));

        // Older than the embedded one, for other head units, or altered.
        assert!(supplied(RELEASE_V1.to_vec(), PUBLIC, 2, EVO).is_none());
        assert!(supplied(RELEASE_V1.to_vec(), PUBLIC, 1, Some(("other", &unit::EVO))).is_none());
        let mut altered = RELEASE_V1.to_vec();
        *altered.last_mut().unwrap() ^= 1;
        assert!(supplied(altered.clone(), PUBLIC, 1, EVO).is_none());
        assert!(supplied(altered, PUBLIC, 0, None).is_none());
        assert!(supplied(Vec::new(), PUBLIC, 0, None).is_none());

        // The other unit's release: taken alone, never beside an embedded one.
        let x86 = supplied(RELEASE_X86.to_vec(), PUBLIC, 0, None).unwrap();
        assert_eq!(x86.unit, &unit::ORIGINAL_NBT);
        assert_eq!(first.unit, &unit::EVO);
        assert!(
            matches!(x86.install(), ssh::Command::Install { unit, .. } if unit == &unit::ORIGINAL_NBT)
        );
        assert!(supplied(RELEASE_X86.to_vec(), PUBLIC, 1, EVO).is_none());
        assert!(
            supplied(
                RELEASE_X86.to_vec(),
                PUBLIC,
                1,
                Some(("demo-1", &unit::ORIGINAL_NBT))
            )
            .is_some()
        );
    }

    #[test]
    fn a_file_is_taken_only_with_the_key_built_in() {
        let file = std::env::temp_dir().join(format!("nbt-supplied-{}", std::process::id()));
        if KEY.is_empty() {
            fs::write(&file, RELEASE_V1).unwrap();
            assert!(!takes_files() && supplied_file(&file).is_none());
        } else if RELEASE.is_empty() {
            // The key alone (the phone's store app): a release it signed is taken.
            fs::write(&file, RELEASE_V1).unwrap();
            assert_eq!(supplied_file(&file).is_some(), KEY == PUBLIC);
        } else {
            // The embedded release itself is not older than itself.
            fs::write(&file, RELEASE).unwrap();
            let taken = supplied_file(&file).unwrap();
            assert_eq!(taken.sha256, load().0.unwrap().sha256);
            fs::write(&file, &RELEASE[..RELEASE.len() - 1]).unwrap();
            assert!(supplied_file(&file).is_none());
        }
        fs::remove_file(&file).unwrap();
        assert!(supplied_file(Path::new("/nonexistent/release.nbtr")).is_none());
    }

    #[test]
    fn embedded_release_verifies_when_present() {
        let (bundle, message) = load();
        if RELEASE.is_empty() {
            assert!(bundle.is_none());
            assert_eq!(message.contains("development build"), KEY.is_empty());
        } else {
            assert!(bundle.is_some(), "{message}");
        }
    }
}
