// SPDX-License-Identifier: MPL-2.0
//! A newer NBT Manager release than the embedded one, from the online catalog
//! (NBTFoundry/NBTFoundry.github.io), for an installer built before it. Looked
//! up and downloaded only when the user asks.
//!
//! Untrusted, bounded input: the catalog may only name a file in NBT Manager's
//! own GitHub releases, its size and SHA-256 are checked here, and
//! [`bundle::supplied_file`] checks its signature against the built-in key
//! before anything is sent to a car.

use crate::{bundle, net, release};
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
    /// The catalog has nothing newer than the release in use.
    Newest,
    Downloading {
        version: String,
        size: usize,
    },
    Progress {
        got: usize,
        total: usize,
    },
    /// Saved; [`bundle::supplied_file`] decides whether it is used.
    Ready {
        version: String,
        path: PathBuf,
    },
    Failed(Error),
}

/// Looks for a stable release newer than sequence `have` for head units of
/// `compatibility`, and downloads it into `folder`. The last event is
/// `Newest`, `Ready` or `Failed`.
pub fn start(have: u64, compatibility: String, folder: PathBuf, events: mpsc::Sender<Event>) {
    std::thread::spawn(move || {
        let result = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(run(have, &compatibility, &folder, &events)),
            Err(_) => Err(Error::Offline),
        };
        if let Err(error) = result {
            let _ = events.send(Event::Failed(error));
        }
    });
}

async fn run(
    have: u64,
    compatibility: &str,
    folder: &Path,
    events: &mpsc::Sender<Event>,
) -> Result<(), Error> {
    let catalog = timeout(CATALOG_TIME, get(CATALOG_URL, CATALOG_MAX, |_, _| {}))
        .await
        .map_err(|_| Error::Offline)??;
    let Some(offer) = newest(&catalog, compatibility)?.filter(|offer| offer.sequence > have) else {
        let _ = events.send(Event::Newest);
        return Ok(());
    };
    let _ = events.send(Event::Downloading {
        version: offer.version.clone(),
        size: offer.size,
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
    let path = store(folder, &offer.version, &data).map_err(|_| Error::Disk)?;
    let _ = events.send(Event::Ready {
        version: offer.version,
        path,
    });
    Ok(())
}

/// The catalog's newest stable NBT Manager release for `compatibility`.
fn newest(catalog: &[u8], compatibility: &str) -> Result<Option<Offer>, Error> {
    let catalog: serde_json::Value = serde_json::from_slice(catalog).map_err(|_| Error::Catalog)?;
    let apps = catalog["apps"].as_array().ok_or(Error::Catalog)?;
    let Some(manager) = apps.iter().find(|app| app["id"] == "manager") else {
        return Ok(None);
    };
    let releases = manager["releases"].as_array().ok_or(Error::Catalog)?;
    Ok(releases
        .iter()
        .take(200)
        .filter(|release| {
            release["prerelease"] != true && release["compat"].as_str() == Some(compatibility)
        })
        .filter_map(offer)
        .max_by_key(|offer| offer.sequence))
}

/// One catalog release as an offer; `None` when anything about it is off.
fn offer(release: &serde_json::Value) -> Option<Offer> {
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
            .is_some_and(|name| name.ends_with(".nbtr"))
    })?;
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

/// The release files kept in `folder`.
fn files(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(PREFIX) && name.ends_with(SUFFIX))
        })
        .map(|entry| entry.path())
        .collect()
}

/// Saves a download as the one release kept in `folder`.
fn store(folder: &Path, version: &str, data: &[u8]) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let path = folder.join(format!("{PREFIX}{version}{SUFFIX}"));
    let part = folder.join(format!("{PREFIX}{version}{SUFFIX}.part"));
    fs::write(&part, data)?;
    fs::rename(&part, &path)?;
    for other in files(folder) {
        if other != path {
            let _ = fs::remove_file(other);
        }
    }
    Ok(path)
}

/// The release an earlier download left in `folder`, when this installer can
/// use it and its embedded release is older. A file it cannot use stays until
/// the next download replaces it.
pub fn kept(folder: &Path) -> Option<bundle::Bundle> {
    let embedded = bundle::load().0.map(|bundle| bundle.sequence);
    files(folder)
        .iter()
        .filter_map(|path| bundle::supplied_file(path))
        .filter(|found| embedded.is_none_or(|sequence| found.sequence > sequence))
        .max_by_key(|found| found.sequence)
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
    fn the_newest_stable_release_for_these_head_units_is_offered() {
        let good = format!("{RELEASES}v0.10.0/nbt-manager-0.10.0.nbtr");
        let listed = [
            entry(
                "0.9.0",
                "9000",
                "",
                &format!("{RELEASES}v0.9.0/nbt-manager-0.9.0.nbtr"),
            ),
            entry("0.10.0", "10000", "", &good),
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
        ]
        .join(",");
        let offer = newest(&catalog(&listed), "nbt-evo-dev").unwrap().unwrap();
        assert_eq!(
            offer,
            Offer {
                version: "0.10.0".into(),
                sequence: 10000,
                url: good,
                size: 3732648,
                sha256: SHA.into(),
            }
        );
        assert_eq!(newest(&catalog(""), "nbt-evo-dev"), Ok(None));
        assert_eq!(newest(br#"{"apps":[]}"#, "nbt-evo-dev"), Ok(None));
        for bad in [
            &b"not json"[..],
            br#"{"apps":3}"#,
            br#"{"apps":[{"id":"manager"}]}"#,
        ] {
            assert_eq!(newest(bad, "nbt-evo-dev"), Err(Error::Catalog));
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
        let offer = newest(&catalog, "nbt-evo-dev").unwrap().unwrap();
        let mut last = 0;
        let data = get(&offer.url, offer.size, |got, _| last = got)
            .await
            .unwrap();
        assert_eq!((data.len(), last), (offer.size, offer.size));
        assert_eq!(release::hash_hex(&data), offer.sha256);
    }

    #[test]
    fn one_download_is_kept_and_only_a_signed_release_is_used() {
        let folder = std::env::temp_dir().join(format!("nbt-fetch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let first = store(&folder, "0.9.0", b"old").unwrap();
        fs::write(folder.join("notes.txt"), b"mine").unwrap();
        let second = store(&folder, "0.10.0", b"new").unwrap();
        assert!(!first.exists() && second.exists());
        assert_eq!(files(&folder), vec![second.clone()]);
        assert!(folder.join("notes.txt").exists());
        // Not a signed release: never used.
        assert!(kept(&folder).is_none());
        fs::remove_dir_all(&folder).unwrap();
        assert!(kept(&folder).is_none());
    }
}
