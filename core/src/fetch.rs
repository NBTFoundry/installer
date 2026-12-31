// SPDX-License-Identifier: MPL-2.0
//! The NBT Manager release Install and Update send, from the online catalog
//! (NBTFoundry/NBTFoundry.github.io): the newest one, betas (pre-releases)
//! included or not, or an older one the user chose among those listed. A
//! published installer carries none and downloads it at start; a build with a
//! release of its own (a test kit) looks only when asked and takes only a
//! newer one.
//!
//! Each head unit has its own releases: the catalog's `apps` are NBT EVO's
//! (older installers and phones read only those), another unit's are under
//! `platforms.<platform>.apps`, in the same shape. A request is for one unit,
//! and its download is kept beside the other units' (the unit's tag in the
//! name).
//!
//! Untrusted, bounded input: the catalog may only name a file in NBT Manager's
//! own GitHub releases, its size and SHA-256 are checked here, and
//! [`bundle::supplied_file`] checks its signature against the built-in key
//! before anything is sent to a car.

use crate::{bundle, net, release, unit};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};
use tokio_rustls::{TlsConnector, rustls};

const CATALOG_URL: &str = "https://nbtfoundry.github.io/catalog.json";
/// The only place a release file may come from.
const RELEASES: &str = "https://github.com/NBTFoundry/manager/releases/download/";
const CATALOG_MAX: usize = 1024 * 1024;
const HEAD_MAX: usize = 16 * 1024;
const REDIRECTS: usize = 5;
const CATALOG_TIME: Duration = Duration::from_secs(20);
const FILE_TIME: Duration = Duration::from_secs(600);

/// A release the catalog offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub version: String,
    pub sequence: u64,
    pub url: String,
    pub size: usize,
    pub sha256: String,
    /// A pre-release.
    pub beta: bool,
}

/// What to look up.
pub struct Request {
    /// The head unit the release is for.
    pub unit: &'static unit::Profile,
    /// Head units the release must be for.
    pub compatibility: String,
    /// Offer betas too: the newest release, whatever it is.
    pub betas: bool,
    /// A version the user chose instead of the newest.
    pub version: Option<String>,
    /// The sequence of the release in use, if any.
    pub have: Option<u64>,
    /// Older releases are never downloaded: the installer's own, else 0.
    pub oldest: u64,
    /// Where the download is kept.
    pub folder: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// No connection to the catalog or to the download.
    Offline,
    /// The catalog could not be read.
    Catalog,
    /// The download broke off or was not what the catalog announced.
    Download,
    /// The file could not be saved.
    Disk,
}

pub enum Event {
    /// The releases offered, newest first; sent before any other event once
    /// the catalog is read.
    Listed(Vec<Offer>),
    /// The chosen version is not offered (any more).
    Unlisted,
    /// The release in use is the one offered.
    InUse {
        beta: bool,
    },
    /// Nothing to download: no release offered, or only an older one than
    /// the installer's own.
    Nothing,
    Downloading {
        version: String,
        size: usize,
        beta: bool,
    },
    Progress {
        got: usize,
        total: usize,
    },
    /// Saved; [`bundle::supplied_file`] decides whether it is used.
    Ready {
        version: String,
        path: PathBuf,
        beta: bool,
    },
    Failed(Error),
}

/// Lists the releases `request` allows, then downloads the chosen one, else
/// the newest, into its folder unless it is the one in use. It may be older
/// than the one in use: a chosen older version, or betas switched off. The
/// last event is `InUse`, `Nothing`, `Unlisted`, `Ready` or `Failed`.
pub fn start(request: Request, events: mpsc::Sender<Event>) {
    std::thread::spawn(move || {
        let result = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(run(&request, &events)),
            Err(_) => Err(Error::Offline),
        };
        if let Err(error) = result {
            let _ = events.send(Event::Failed(error));
        }
    });
}

async fn run(request: &Request, events: &mpsc::Sender<Event>) -> Result<(), Error> {
    let catalog = timeout(CATALOG_TIME, get(CATALOG_URL, CATALOG_MAX, |_, _| {}))
        .await
        .map_err(|_| Error::Offline)??;
    let mut offers = listed(
        &catalog,
        request.unit,
        &request.compatibility,
        request.betas,
    )?;
    offers.retain(|offer| offer.sequence >= request.oldest);
    let _ = events.send(Event::Listed(offers.clone()));
    let Some(offer) = pick(&offers, request.version.as_deref()).cloned() else {
        let _ = events.send(if request.version.is_some() {
            Event::Unlisted
        } else {
            Event::Nothing
        });
        return Ok(());
    };
    if request.have == Some(offer.sequence) {
        let _ = events.send(Event::InUse { beta: offer.beta });
        return Ok(());
    }
    let _ = events.send(Event::Downloading {
        version: offer.version.clone(),
        size: offer.size,
        beta: offer.beta,
    });
    let data = timeout(
        FILE_TIME,
        get(&offer.url, offer.size, |got, _| {
            let _ = events.send(Event::Progress {
                got,
                total: offer.size,
            });
        }),
    )
    .await
    .map_err(|_| Error::Download)??;
    if data.len() != offer.size || release::hash_hex(&data) != offer.sha256 {
        return Err(Error::Download);
    }
    let path = store(
        &request.folder,
        request.unit,
        &offer.version,
        offer.beta,
        &data,
    )
    .map_err(|_| Error::Disk)?;
    let _ = events.send(Event::Ready {
        version: offer.version,
        path,
        beta: offer.beta,
    });
    Ok(())
}

/// The catalog's NBT Manager releases for `unit` and `compatibility`, stable
/// ones or, with `betas`, all, newest first. Until a stable one has the fixes
/// the unit needs (`Profile::stable_from`), the betas that have them too. None
/// for a unit the catalog does not list yet.
fn listed(
    catalog: &[u8],
    unit: &'static unit::Profile,
    compatibility: &str,
    betas: bool,
) -> Result<Vec<Offer>, Error> {
    let catalog: serde_json::Value = serde_json::from_slice(catalog).map_err(|_| Error::Catalog)?;
    let section = if unit == &unit::EVO {
        &catalog
    } else {
        match &catalog["platforms"][unit.platform] {
            serde_json::Value::Null if catalog.is_object() => return Ok(Vec::new()),
            section => section,
        }
    };
    let apps = section["apps"].as_array().ok_or(Error::Catalog)?;
    let Some(manager) = apps.iter().find(|app| app["id"] == "manager") else {
        return Ok(Vec::new());
    };
    let releases = manager["releases"].as_array().ok_or(Error::Catalog)?;
    let mut offers: Vec<Offer> = releases
        .iter()
        .take(200)
        .filter(|release| release["compat"].as_str() == Some(compatibility))
        .filter_map(|release| offer(release, unit))
        .collect();
    let fixed = |offer: &Offer| unit.stable_from > 0 && offer.sequence >= unit.stable_from;
    let stable = offers.iter().any(|offer| !offer.beta && fixed(offer));
    offers.retain(|offer| betas || !offer.beta || (!stable && fixed(offer)));
    offers.sort_by_key(|offer| std::cmp::Reverse(offer.sequence));
    offers.dedup_by_key(|offer| offer.sequence);
    Ok(offers)
}

/// The release `version` names among `offers`, else the newest.
fn pick<'a>(offers: &'a [Offer], version: Option<&str>) -> Option<&'a Offer> {
    match version {
        Some(version) => offers.iter().find(|offer| offer.version == version),
        None => offers.first(),
    }
}

/// One catalog release as an offer of `unit`'s release file; `None` when
/// anything about it is off.
fn offer(release: &serde_json::Value, unit: &'static unit::Profile) -> Option<Offer> {
    let version = release["version"].as_str()?;
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if version.is_empty() || version.len() > 48 || !version.chars().all(plain) {
        return None;
    }
    let sequence = match &release["sequence"] {
        serde_json::Value::String(text) => text.parse().ok()?,
        other => other.as_u64()?,
    };
    let file = release["files"].as_array()?.iter().find(|file| {
        file["name"]
            .as_str()
            .is_some_and(|name| name.ends_with(SUFFIX) && unit::by_file_name(name) == unit)
    })?;
    // A format this installer cannot read is left out (an older catalog has none).
    if file
        .get("format")
        .is_some_and(|format| !format.as_str().is_some_and(release::readable))
    {
        return None;
    }
    let url = file["url"].as_str()?;
    let size = usize::try_from(file["size"].as_u64()?).ok()?;
    let sha256 = file["sha256"].as_str()?;
    let usable = url.starts_with(RELEASES)
        && split(url).is_some()
        && size > 0
        && size as u64 <= bundle::MAX_RELEASE
        && sha256.len() == 64
        && sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    usable.then(|| Offer {
        version: version.to_owned(),
        sequence,
        url: url.to_owned(),
        size,
        sha256: sha256.to_owned(),
        beta: release["prerelease"] == true,
    })
}

/// Host and path of an `https://` URL on a host we fetch from: the catalog's,
/// GitHub, and where GitHub redirects a release download to.
fn split(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, "/"),
    };
    let known = host == "nbtfoundry.github.io"
        || host == "github.com"
        || host
            .strip_suffix(".githubusercontent.com")
            .is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
            });
    let printable = path.len() <= 4096 && path.bytes().all(|b| b.is_ascii_graphic());
    (known && printable).then_some((host, path))
}

fn connector() -> Result<TlsConnector, Error> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| Error::Offline)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// The body at `url`, at most `max` bytes, following redirects between the
/// hosts [`split`] knows.
async fn get(
    url: &str,
    max: usize,
    mut progress: impl FnMut(usize, usize),
) -> Result<Vec<u8>, Error> {
    let connector = connector()?;
    let mut url = url.to_owned();
    for _ in 0..=REDIRECTS {
        let (host, path) = split(&url).ok_or(Error::Download)?;
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())
            .map_err(|_| Error::Download)?;
        let tcp = net::internet_tcp(host, 443)
            .await
            .map_err(|_| Error::Offline)?;
        let mut tls = connector
            .connect(name, tcp)
            .await
            .map_err(|_| Error::Offline)?;
        match exchange(&mut tls, host, path, max, &mut progress).await? {
            Reply::Body(body) => return Ok(body),
            Reply::Redirect(to) => url = to,
        }
    }
    Err(Error::Download)
}

#[derive(Debug, PartialEq, Eq)]
enum Reply {
    Body(Vec<u8>),
    Redirect(String),
}

/// One HTTP/1.1 GET on an open connection, closed by the server afterwards.
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    host: &str,
    path: &str,
    max: usize,
    progress: &mut impl FnMut(usize, usize),
) -> Result<Reply, Error> {
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: nbt-manager-installer\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|_| Error::Offline)?;
    let mut data = Vec::new();
    let end = loop {
        if let Some(at) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        if data.len() > HEAD_MAX || !more(stream, &mut data).await? {
            return Err(Error::Download);
        }
    };
    let head = std::str::from_utf8(&data[..end]).map_err(|_| Error::Download)?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.strip_prefix("HTTP/1."))
        .and_then(|line| line.get(2..5))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or(Error::Download)?;
    let header = |wanted: &str| {
        head.split("\r\n").skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case(wanted).then(|| value.trim())
        })
    };
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        return match header("location") {
            Some(to) if split(to).is_some() => Ok(Reply::Redirect(to.to_owned())),
            _ => Err(Error::Download),
        };
    }
    if status != 200 {
        return Err(Error::Download);
    }
    let chunked = header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"));
    let length = match header("content-length") {
        Some(text) => Some(text.parse::<usize>().map_err(|_| Error::Download)?),
        None => None,
    };
    let mut body = data.split_off(end + 4);
    match (chunked, length) {
        (false, Some(length)) => {
            if length > max {
                return Err(Error::Download);
            }
            while body.len() < length {
                if !more(stream, &mut body).await? {
                    return Err(Error::Download);
                }
                progress(body.len().min(length), length);
            }
            body.truncate(length);
            Ok(Reply::Body(body))
        }
        _ => {
            // Chunk sizes and line ends on top of the body itself.
            let limit = if chunked { max + max / 8 + 4096 } else { max };
            while more(stream, &mut body).await? {
                if body.len() > limit {
                    return Err(Error::Download);
                }
                progress(body.len().min(max), 0);
            }
            if chunked {
                body = unchunk(&body, max).ok_or(Error::Download)?;
            }
            (body.len() <= max)
                .then_some(Reply::Body(body))
                .ok_or(Error::Download)
        }
    }
}

/// Reads once into `data`; false at the end of the stream (a TLS peer that
/// closes without saying so counts as the end).
async fn more<S: AsyncRead + Unpin>(stream: &mut S, data: &mut Vec<u8>) -> Result<bool, Error> {
    let mut chunk = [0u8; 16 * 1024];
    match stream.read(&mut chunk).await {
        Ok(0) => Ok(false),
        Ok(n) => {
            data.extend_from_slice(&chunk[..n]);
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(_) => Err(Error::Download),
    }
}

/// A complete `Transfer-Encoding: chunked` body, at most `max` bytes.
fn unchunk(mut raw: &[u8], max: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line = raw.windows(2).position(|window| window == b"\r\n")?;
        let text = std::str::from_utf8(&raw[..line]).ok()?;
        let digits = text.split(';').next()?.trim();
        if digits.is_empty() || digits.len() > 8 {
            return None;
        }
        let size = usize::from_str_radix(digits, 16).ok()?;
        raw = &raw[line + 2..];
        if size == 0 {
            return Some(body);
        }
        if body.len() + size > max || raw.len() < size + 2 || &raw[size..size + 2] != b"\r\n" {
            return None;
        }
        body.extend_from_slice(&raw[..size]);
        raw = &raw[size + 2..];
    }
}

const PREFIX: &str = "nbt-manager-";
const SUFFIX: &str = ".nbtr";
/// Before [`SUFFIX`] in a beta's file name.
const BETA: &str = "-beta";

/// `unit`'s release files kept in `folder`.
fn files(folder: &Path, unit: &'static unit::Profile) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && entry.file_name().to_str().is_some_and(|name| {
                    name.starts_with(PREFIX)
                        && name.ends_with(SUFFIX)
                        && unit::by_file_name(name) == unit
                })
        })
        .map(|entry| entry.path())
        .collect()
}

/// Saves a download as the one release of `unit` kept in `folder`.
fn store(
    folder: &Path,
    unit: &'static unit::Profile,
    version: &str,
    beta: bool,
    data: &[u8],
) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let name = format!(
        "{PREFIX}{version}{}{}{SUFFIX}",
        unit.tag,
        if beta { BETA } else { "" }
    );
    let path = folder.join(&name);
    let part = folder.join(format!("{name}.part"));
    fs::write(&part, data)?;
    fs::rename(&part, &path)?;
    for other in files(folder, unit) {
        if other != path {
            let _ = fs::remove_file(other);
        }
    }
    Ok(path)
}

/// The release of `unit` an earlier download left in `folder`, and whether it
/// is a beta, when this installer can use it and its embedded release, if any,
/// is older. A file it cannot use stays until the next download replaces it.
pub fn kept(folder: &Path, unit: &'static unit::Profile) -> Option<(bundle::Bundle, bool)> {
    let embedded = bundle::load().0.map(|bundle| bundle.sequence);
    files(folder, unit)
        .iter()
        .filter_map(|path| {
            let beta = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(&format!("{BETA}{SUFFIX}")));
            bundle::supplied_file(path).map(|found| (found, beta))
        })
        .filter(|(found, _)| found.unit == unit)
        .filter(|(found, _)| embedded.is_none_or(|sequence| found.sequence > sequence))
        .max_by_key(|(found, _)| found.sequence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    const SHA: &str = "aa84408f836c9b6cfec33c23923555f13033d263458ea13336bf7148e6b6df2c";

    fn catalog(releases: &str) -> Vec<u8> {
        format!(r#"{{"schema":1,"apps":[{{"id":"doom","releases":[]}},{{"id":"manager","releases":[{releases}]}}]}}"#)
            .into_bytes()
    }

    fn entry(version: &str, sequence: &str, extra: &str, url: &str) -> String {
        format!(
            r#"{{"version":"{version}","sequence":"{sequence}","compat":"nbt-evo-dev"{extra},"files":[{{"name":"SHA256SUMS","url":"{RELEASES}x"}},{{"name":"nbt-manager-{version}.nbtr","url":"{url}","size":3732648,"sha256":"{SHA}"}}]}}"#
        )
    }

    #[test]
    fn releases_for_these_head_units_are_listed_newest_first_and_picked() {
        let good = format!("{RELEASES}v0.10.0/nbt-manager-0.10.0.nbtr");
        let listed = [
            entry(
                "0.9.0",
                "9000",
                "",
                &format!("{RELEASES}v0.9.0/nbt-manager-0.9.0.nbtr"),
            ),
            entry("0.10.0", "10000", "", &good)
                .replace(r#""size":"#, r#""format":"NBTRLS4","size":"#),
            entry("0.11.0", "11000", r#","prerelease":true"#, &good),
            entry(
                "0.12.0",
                "12000",
                "",
                "https://example.org/nbt-manager-0.12.0.nbtr",
            ),
            entry("0.13.0", "13000", "", &good).replace("nbt-evo-dev", "other"),
            entry("0.14.0", "14000", "", &good).replace(SHA, "zz"),
            entry("0.15.0", "x", "", &good),
            entry("0.16.0", "16000", "", &good)
                .replace(r#""size":"#, r#""format":"NBTRLS5","size":"#),
            entry("0.17.0", "17000", "", &good).replace(r#""size":"#, r#""format":4,"size":"#),
        ]
        .join(",");
        let stable = Offer {
            version: "0.10.0".into(),
            sequence: 10000,
            url: good.clone(),
            size: 3732648,
            sha256: SHA.into(),
            beta: false,
        };
        let listed = catalog(&listed);
        let stables = super::listed(&listed, &unit::EVO, "nbt-evo-dev", false).unwrap();
        let older = stables[1].clone();
        assert_eq!(
            (stables.len(), stables[0].clone(), older.version.as_str()),
            (2, stable.clone(), "0.9.0")
        );
        assert_eq!(pick(&stables, None), Some(&stable));
        assert_eq!(pick(&stables, Some("0.9.0")), Some(&older));
        assert_eq!(pick(&stables, Some("0.11.0")), None);
        // With betas: the newest, a pre-release here.
        let beta = Offer {
            version: "0.11.0".into(),
            sequence: 11000,
            url: good,
            size: 3732648,
            sha256: SHA.into(),
            beta: true,
        };
        let all = super::listed(&listed, &unit::EVO, "nbt-evo-dev", true).unwrap();
        assert_eq!(all, vec![beta.clone(), stable, older]);
        assert_eq!(pick(&all, Some("0.11.0")), Some(&beta));
        for betas in [false, true] {
            assert_eq!(
                super::listed(&catalog(""), &unit::EVO, "nbt-evo-dev", betas),
                Ok(vec![])
            );
            assert_eq!(
                super::listed(br#"{"apps":[]}"#, &unit::EVO, "nbt-evo-dev", betas),
                Ok(vec![])
            );
        }
        for bad in [
            &b"not json"[..],
            br#"{"apps":3}"#,
            br#"{"apps":[{"id":"manager"}]}"#,
        ] {
            assert_eq!(
                super::listed(bad, &unit::EVO, "nbt-evo-dev", true),
                Err(Error::Catalog)
            );
        }
    }

    #[test]
    fn only_known_https_hosts_are_fetched_from() {
        assert_eq!(
            split("https://nbtfoundry.github.io/catalog.json"),
            Some(("nbtfoundry.github.io", "/catalog.json"))
        );
        assert_eq!(split("https://github.com"), Some(("github.com", "/")));
        assert!(split("https://release-assets.githubusercontent.com/a?b=c&d").is_some());
        for bad in [
            "http://github.com/a",
            "https://github.com.example.org/a",
            "https://user@github.com/a",
            "https://github.com:8443/a",
            "https://.githubusercontent.com/a",
            "https://evil.org/x.githubusercontent.com/a",
            "https://github.com/a b",
            "https://github.com/a\r\nHost: x",
        ] {
            assert_eq!(split(bad), None, "{bad}");
        }
    }

    /// What `exchange` makes of a server's whole answer, and what it sent.
    async fn ask(answer: &[u8], max: usize) -> (Result<Reply, Error>, String) {
        let (mut ours, mut theirs) = duplex(64 * 1024);
        let answer = answer.to_vec();
        let server = tokio::spawn(async move {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0u8; 1];
                theirs.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            theirs.write_all(&answer).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        let reply = exchange(&mut ours, "github.com", "/a/b", max, &mut |_, _| {}).await;
        (reply, server.await.unwrap())
    }

    #[tokio::test]
    async fn a_reply_is_read_by_length_by_chunks_or_to_the_end() {
        let (reply, request) =
            ask(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhelloextra", 5).await;
        assert_eq!(reply, Ok(Reply::Body(b"hello".to_vec())));
        assert!(request.starts_with("GET /a/b HTTP/1.1\r\nHost: github.com\r\n"));
        let chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nhel\r\n2;x=y\r\nlo\r\n0\r\n\r\n";
        assert_eq!(ask(chunked, 5).await.0, Ok(Reply::Body(b"hello".to_vec())));
        assert_eq!(
            ask(b"HTTP/1.0 200 OK\r\n\r\nhello", 5).await.0,
            Ok(Reply::Body(b"hello".to_vec()))
        );
    }

    #[tokio::test]
    async fn too_much_too_little_and_other_answers_are_refused() {
        for bad in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nhello!"[..],
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhel",
            b"HTTP/1.1 200 OK\r\nContent-Length: five\r\n\r\nhello",
            b"HTTP/1.1 200 OK\r\n\r\nhello!",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nhello!\r\n0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel",
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
            b"HTTP/1.1 302 Found\r\nLocation: http://github.com/a\r\n\r\n",
            b"HTTP/1.1 302 Found\r\n\r\n",
            b"garbage\r\n\r\n",
            b"HTTP/1.1 200 OK\r\n",
        ] {
            assert_eq!(
                ask(bad, 5).await.0,
                Err(Error::Download),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        let moved = b"HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/x?sig=1\r\n\r\n";
        assert_eq!(
            ask(moved, 5).await.0,
            Ok(Reply::Redirect(
                "https://release-assets.githubusercontent.com/x?sig=1".into()
            ))
        );
        let long = [&b"HTTP/1.1 200 OK\r\nX: "[..], &vec![b'a'; HEAD_MAX + 1]].concat();
        assert_eq!(ask(&long, 5).await.0, Err(Error::Download));
    }

    /// The real catalog and download: `cargo test -p nbt-installer-core
    /// --features fetch live_catalog -- --ignored`, with internet.
    #[tokio::test]
    #[ignore]
    async fn live_catalog_and_download() {
        let catalog = get(CATALOG_URL, CATALOG_MAX, |_, _| {}).await.unwrap();
        let stable = listed(&catalog, &unit::EVO, "nbt-evo-dev", false).unwrap()[0].clone();
        let all = listed(&catalog, &unit::EVO, "nbt-evo-dev", true).unwrap();
        let offer = all[0].clone();
        assert!(!stable.beta && offer.sequence >= stable.sequence && all.len() > 1);
        let mut last = 0;
        let data = get(&offer.url, offer.size, |got, _| last = got)
            .await
            .unwrap();
        assert_eq!((data.len(), last), (offer.size, offer.size));
        assert_eq!(release::hash_hex(&data), offer.sha256);
        // The NBT's, once the catalog lists them: their own files.
        // The NBT's has its fixes, a beta or not.
        let nbt = listed(&catalog, &unit::ORIGINAL_NBT, "nbt-evo-dev", false).unwrap();
        assert!(nbt[0].sequence >= unit::ORIGINAL_NBT.stable_from);
        for offer in listed(&catalog, &unit::ORIGINAL_NBT, "nbt-evo-dev", true).unwrap() {
            assert!(offer.url.ends_with("-x86.nbtr"), "{}", offer.url);
        }
    }

    #[test]
    fn each_unit_reads_its_own_releases() {
        let evo = entry(
            "0.50.0",
            "50000",
            "",
            &format!("{RELEASES}v0.50.0/nbt-manager-0.50.0.nbtr"),
        );
        let x86_url = format!("{RELEASES}v0.50.0/nbt-manager-0.50.0-x86.nbtr");
        let x86 = entry("0.50.0", "50000", r#","prerelease":true"#, &x86_url)
            .replace("nbt-manager-0.50.0.nbtr", "nbt-manager-0.50.0-x86.nbtr");
        let both = format!(
            r#"{{"schema":1,"apps":[{{"id":"manager","releases":[{evo}]}}],"platforms":{{"qnx6.5-x86":{{"apps":[{{"id":"manager","releases":[{x86}]}}]}}}}}}"#
        );
        let original = |catalog: &[u8], betas| {
            super::listed(catalog, &unit::ORIGINAL_NBT, "nbt-evo-dev", betas)
        };
        let offers = original(both.as_bytes(), true).unwrap();
        assert_eq!(
            (offers.len(), offers[0].url.as_str(), offers[0].beta),
            (1, x86_url.as_str(), true)
        );
        assert_eq!(original(both.as_bytes(), false), Ok(vec![]));
        let evo_offers = super::listed(both.as_bytes(), &unit::EVO, "nbt-evo-dev", true).unwrap();
        assert!(evo_offers.len() == 1 && evo_offers[0].url.ends_with("/nbt-manager-0.50.0.nbtr"));
        // A catalog without the unit: nothing offered, not an error.
        assert_eq!(original(&catalog(&evo), true), Ok(vec![]));
        assert_eq!(original(br#"{"apps":[],"platforms":{}}"#, true), Ok(vec![]));
        // Another unit's file in a record is never offered.
        let swapped = format!(
            r#"{{"apps":[{{"id":"manager","releases":[{x86}]}}],"platforms":{{"qnx6.5-x86":{{"apps":[{{"id":"manager","releases":[{evo}]}}]}}}}}}"#
        );
        assert_eq!(original(swapped.as_bytes(), true), Ok(vec![]));
        assert_eq!(
            super::listed(swapped.as_bytes(), &unit::EVO, "nbt-evo-dev", true),
            Ok(vec![])
        );
        for bad in [
            &br#"{"apps":[],"platforms":{"qnx6.5-x86":{}}}"#[..],
            br#"{"apps":[],"platforms":{"qnx6.5-x86":{"apps":3}}}"#,
            br#"[]"#,
        ] {
            assert_eq!(original(bad, true), Err(Error::Catalog));
        }
    }

    #[test]
    fn the_nbt_gets_the_beta_with_its_fixes_until_a_stable_release_has_them() {
        let x86 = |version: &str, sequence: &str, extra: &str| {
            let url = format!("{RELEASES}v{version}/nbt-manager-{version}-x86.nbtr");
            entry(version, sequence, extra, &url).replace(
                &format!("nbt-manager-{version}.nbtr\""),
                &format!("nbt-manager-{version}-x86.nbtr\""),
            )
        };
        const BETA: &str = r#","prerelease":true"#;
        let versions = |releases: &[String], betas| -> Vec<String> {
            let catalog = format!(
                r#"{{"apps":[],"platforms":{{"qnx6.5-x86":{{"apps":[{{"id":"manager","releases":[{}]}}]}}}}}}"#,
                releases.join(",")
            );
            super::listed(
                catalog.as_bytes(),
                &unit::ORIGINAL_NBT,
                "nbt-evo-dev",
                betas,
            )
            .unwrap()
            .into_iter()
            .map(|offer| offer.version)
            .collect()
        };
        let old = x86("0.59.1", "59001", "");
        let without = x86("0.60.5", "60005", BETA);
        let fixed = x86("0.60.6", "60006", BETA);
        let next = x86("0.61.0", "61000", BETA);
        // No beta has them: the stable one.
        assert_eq!(versions(&[old.clone(), without.clone()], false), ["0.59.1"]);
        let all = [old.clone(), without.clone(), fixed, next.clone()];
        assert_eq!(versions(&all, false), ["0.61.0", "0.60.6", "0.59.1"]);
        assert_eq!(
            versions(&all, true),
            ["0.61.0", "0.60.6", "0.60.5", "0.59.1"]
        );
        // Marked stable: betas only when asked for again.
        let stable = [old, without, x86("0.60.6", "60006", ""), next];
        assert_eq!(versions(&stable, false), ["0.60.6", "0.59.1"]);
        // The other units take stable ones, however old.
        for unit in [&unit::EVO, &unit::ENTRYNAV2] {
            assert_eq!(unit.stable_from, 0);
        }
        let url = format!("{RELEASES}v0.60.6/nbt-manager-0.60.6.nbtr");
        let evo = catalog(&entry("0.60.6", "60006", BETA, &url));
        assert_eq!(
            super::listed(&evo, &unit::EVO, "nbt-evo-dev", false),
            Ok(vec![])
        );
    }

    #[test]
    fn one_download_is_kept_and_only_a_signed_release_is_used() {
        let folder = std::env::temp_dir().join(format!("nbt-fetch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let first = store(&folder, &unit::EVO, "0.9.0", false, b"old").unwrap();
        fs::write(folder.join("notes.txt"), b"mine").unwrap();
        // The other unit's download stays beside it.
        let x86 = store(&folder, &unit::ORIGINAL_NBT, "0.9.0", true, b"x86").unwrap();
        assert_eq!(x86.file_name().unwrap(), "nbt-manager-0.9.0-x86-beta.nbtr");
        let second = store(&folder, &unit::EVO, "0.10.0", true, b"new").unwrap();
        assert!(!first.exists() && second.exists() && x86.exists());
        assert_eq!(second.file_name().unwrap(), "nbt-manager-0.10.0-beta.nbtr");
        assert_eq!(files(&folder, &unit::EVO), vec![second.clone()]);
        assert_eq!(files(&folder, &unit::ORIGINAL_NBT), vec![x86.clone()]);
        assert!(folder.join("notes.txt").exists());
        // Not a signed release: never used.
        assert!(kept(&folder, &unit::EVO).is_none());
        assert!(kept(&folder, &unit::ORIGINAL_NBT).is_none());
        fs::remove_dir_all(&folder).unwrap();
        assert!(kept(&folder, &unit::EVO).is_none());
    }
}
