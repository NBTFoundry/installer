// SPDX-License-Identifier: MPL-2.0
#[path = "ssh_pair.rs"]
mod pairing;
#[path = "ssh_reconnect.rs"]
mod reconnect;
#[path = "ssh_transport.rs"]
mod transport;
pub use transport::Output;
use transport::{Counted, Link, execute, execute_streaming, printable};

use crate::{
    activation, bench, coding, discovery, original_ssh, pair, screen, sweep, third_party, unit,
};
// Only the `evo_offline_unlock`-gated offer uses these (the flash itself lives
// in evo_ssh and runs from there); in the default build they would be unused.
#[cfg(feature = "evo_offline_unlock")]
use crate::{evo_ssh, net};
use rand::TryRng;
use russh::{
    ChannelMsg, Preferred, client,
    keys::{HashAlg, PublicKeyOrCertificate},
    mac,
};
use std::{
    borrow::Cow,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{mpsc as async_mpsc, oneshot},
};
use zeroize::Zeroizing;

/// How SSH can be enabled on the head unit before SSH answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivationMethod {
    /// NBT EVO: relay through the vehicle gateway to the online service.
    Service,
    /// NBT EVO offline fallback: flash the inetd-only starter.cfg through the
    /// L3 bootloader when the activation service cannot be reached.
    EvoOffline,
    /// NBT: the diagnostic-service race on port 6801.
    OriginalNbt,
}

pub enum Event {
    Message(&'static str),
    /// SSH did not answer at `host`; ask whether to enable it. `hint` says
    /// why the address is unreachable from this computer, when it is. `method`
    /// chooses what the confirmation describes and what runs on approval.
    ConfirmActivation {
        host: String,
        hint: Option<String>,
        method: ActivationMethod,
        respond: oneshot::Sender<bool>,
    },
    /// The SSH address changed, so the window and Open SSH terminal follow
    /// where the installer actually connected.
    Host(String),
    /// A message with run-time detail (activation service status, errors).
    Note(String),
    /// Diagnostic detail (commands, exit status, error text, host key),
    /// shown only with the debug log on.
    Detail(String),
    /// Step `index` (from 0) of `count` in the current operation begins;
    /// `bytes` is what it sends (0 for none). Progress events that follow
    /// belong to this step.
    Phase {
        index: usize,
        count: usize,
        label: String,
        bytes: usize,
    },
    Connected,
    /// The head unit that answered (unit.rs), read after Connect; sent
    /// before `Target` when it was read.
    Unit(&'static unit::Profile),
    /// The display test's next question for the user (offer the test
    /// picture, or ask what was seen); sent before its `BenchFinished`.
    Display(bench::DisplayNext),
    /// Pairing a phone (NBT, `Command::Pair`): what the pairing
    /// window shows while it runs. The Wi-Fi code holds the car's Wi-Fi key:
    /// shown there, never logged.
    Pairing(pair::Step),
    /// The pairing ended: whether the phone is paired, and what to do.
    PairingFinished {
        ok: bool,
        message: String,
    },
    /// Whether NBT Manager uses the car screen (NBT), read after
    /// Connect and after each Car screen tool.
    CarScreen(screen::State),
    Target(bool),
    Progress {
        sent: usize,
        total: usize,
    },
    UpdateFinished(bool),
    InstallFinished(bool),
    /// The head unit has to restart to load the plugin just installed or
    /// replaced, or coding just changed. Sent before the `InstallFinished`,
    /// `UpdateFinished` or `BenchFinished` it belongs to.
    RestartNeeded,
    /// The head unit's coding for apps, read after Connect and after each
    /// coding change (coding.rs).
    Coding(coding::Status),
    /// Third-party iDrive plugins and companion installs found on the head unit
    /// after Connect and after removing an item (third_party.rs).
    ThirdParty(third_party::Status),
    /// A bench action ended; the message says how.
    BenchFinished {
        ok: bool,
        message: String,
    },
    /// The head unit's debug log (debug.log.1 then debug.log), or with
    /// `system` its QNX system log (sloginfo).
    LogFetched {
        system: bool,
        data: Vec<u8>,
    },
    /// The "Collect everything" report (collect.rs), to save as one file.
    Collected(Vec<u8>),
    Finished(&'static str),
}

/// The test application's first package, embedded by the kit build.
#[derive(Clone)]
pub struct TestApp {
    pub package: &'static [u8],
    pub key: &'static [u8],
    pub compatibility: String,
    pub sha256: String,
}

pub enum Command {
    Execute {
        request: Execution,
        reply: oneshot::Sender<Result<Output, String>>,
    },
    Disconnect,
    /// Refused before anything is sent unless `unit` is the head unit's.
    Install {
        unit: &'static unit::Profile,
        launcher: &'static [u8],
        release: &'static [u8],
        key: &'static [u8],
        sha256: String,
        compatibility: String,
    },
    /// Stages the release with its own launcher, uploaded for the purpose
    /// (`--stage-update`), which then replaces the installed launcher and the
    /// iDrive plugin (`--refresh-setup`): the installed launcher's age never
    /// matters, so one release serves every car.
    Update {
        unit: &'static unit::Profile,
        launcher: &'static [u8],
        release: &'static [u8],
        sha256: String,
    },
    Bench {
        action: bench::Action,
        test_app: Option<TestApp>,
    },
    /// Pairs a phone (NBT, pair.rs) until the launcher's `RESULT`,
    /// then `PairingFinished`. Meanwhile the session takes the answer, the
    /// stop and Disconnect, and refuses other operations.
    Pair {
        method: pair::Method,
    },
    /// Answers the request `id` of the pairing under way.
    PairAnswer {
        id: String,
        yes: bool,
    },
    /// Ends the pairing under way (`RESULT STOPPED`).
    PairStop,
}

/// A bounded command from a verified action program. Bulk inputs stay in Rust.
pub struct Execution {
    pub command: String,
    pub inputs: Vec<Arc<[u8]>>,
    /// The platform of the release the inputs come from: refused with the
    /// error [`WRONG_PLATFORM`], before anything is sent, unless it is the
    /// head unit's.
    pub platform: Option<&'static str>,
    pub max_stdout: usize,
    pub seconds: u64,
}

/// What `Execute` answers when its release is for another head unit.
pub const WRONG_PLATFORM: &str = "platform";

pub struct Settings {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Zeroizing<String>,
    /// The vehicle gateway for enabling SSH; `None` searches the cable.
    pub gateway: Option<std::net::Ipv4Addr>,
    /// The head unit chosen in the window. Before SSH answers only this says
    /// whether enabling SSH targets an NBT EVO or the NBT.
    pub unit: &'static unit::Profile,
}

pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 120
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_'))
}

/// One bounded attempt at the SSH port, on the car's network (`net`).
async fn connect_tcp(host: &str, port: u16) -> Option<tokio::net::TcpStream> {
    let attempt = async {
        for address in tokio::net::lookup_host((host, port)).await.ok()? {
            if let Ok(stream) = crate::net::car_tcp(address).await {
                return Some(stream);
            }
        }
        None
    };
    tokio::time::timeout(Duration::from_secs(10), attempt)
        .await
        .ok()
        .flatten()
}

/// How long another unit's address may take: on the cable it answers at once,
/// and SSH still off on the chosen unit should not wait for long.
const OTHER_UNIT_PATIENCE: Duration = Duration::from_secs(4);

/// The SSH port at another head unit's own address, when the chosen unit's
/// does not answer: an EntryNav2 with NBT EVO left chosen (issue #5).
async fn connect_other_unit(
    settings: &mut Settings,
    events: &mpsc::Sender<Event>,
) -> Option<tokio::net::TcpStream> {
    for address in unit::other_addresses(&settings.host) {
        let _ = events.send(Event::Detail(format!(
            "No answer at {}; trying {address}, another head unit's address",
            settings.host
        )));
        let attempt = connect_tcp(address, settings.port);
        if let Ok(Some(stream)) = tokio::time::timeout(OTHER_UNIT_PATIENCE, attempt).await {
            let _ = events.send(Event::Note(format!(
                "No answer at {}; SSH answers at {address}.",
                settings.host
            )));
            settings.host = address.into();
            let _ = events.send(Event::Host(address.into()));
            return Some(stream);
        }
    }
    None
}

#[derive(Debug)]
pub(super) enum Found {
    Direct(tokio::net::TcpStream),
    Discovered(Vec<std::net::Ipv4Addr>),
}

/// Looks for the head unit on the car's own networks and returns all hosts
/// answering on the SSH port, when the configured address does not answer.
///
/// The car's modules are DHCP clients, so behind a Wi-Fi ENET adapter the head
/// unit holds an address on the adapter's network as well as its link-local
/// one, and this computer holds one there and none on `169.254`. The HSFZ
/// search says which networks the car is on; only those are searched.
///
/// `known` is a gateway already found or typed; the search runs when it is
/// empty or not on a network here. The networks are searched again every
/// `SEARCH_INTERVAL` until something accepts or `patience` has passed: just
/// after SSH is enabled, the head unit can take a while to accept.
/// Returns the answering addresses plus the gateways seen so a follow-up
/// activation does not repeat the UDP search.
pub(super) async fn find_elsewhere(
    settings: &Settings,
    events: &mpsc::Sender<Event>,
    known: Vec<std::net::Ipv4Addr>,
    patience: Duration,
) -> (Vec<std::net::Ipv4Addr>, Vec<std::net::Ipv4Addr>) {
    let skip = settings.host.parse::<std::net::Ipv4Addr>().ok();
    let mut gateways = known;
    let mut targets = sweep::around(&gateways, skip);
    if targets.is_empty() {
        gateways = car_gateways().await;
        targets = sweep::around(&gateways, skip);
    }
    if targets.is_empty() {
        return (Vec::new(), gateways);
    }
    let _ = events.send(Event::Message(
        "Looking for the head unit on the car's network…",
    ));
    let waiting = if patience.is_zero() {
        String::new()
    } else {
        format!(", for up to {} seconds", patience.as_secs())
    };
    let _ = events.send(Event::Detail(format!(
        "Vehicle gateway {}; searching {} addresses beside it for the SSH port{waiting}",
        list(&gateways),
        targets.len()
    )));
    let found = sweep::wait(settings.port, &targets, patience, SEARCH_INTERVAL).await;
    if !found.is_empty() {
        let _ = events.send(Event::Note(format!(
            "No answer at {}; SSH answers at {}.",
            settings.host,
            list(&found)
        )));
    }
    (found, gateways)
}

/// The end of a session behind a diagnostic Wi-Fi adapter; the phone app
/// matches it to say what to use instead.
pub const DIAGNOSTIC_ADAPTER: &str =
    "This Wi-Fi adapter relays diagnostics only; the head unit cannot be reached through it.";

/// The end of a session with a head unit whose SSH the owner has to unlock
/// first (`Profile::ssh_unlock`, noted before it).
pub const SSH_LOCKED: &str = "SSH did not answer: it has to be unlocked on the head unit first.";

/// How long the search keeps looking after SSH was enabled, and how often.
/// After Enable SSH failed: the online service is proven on NBT EVO only.
pub const ACTIVATION_ORIGINAL_NBT: &str = "Enabling SSH through the online service is known to \
     work on NBT EVO head units only. For an NBT, choose NBT as the head unit \
     and press Connect: the installer can enable SSH on it over the car's network. An EntryNav2 \
     needs a paid unlock first: https://nbtfoundry.github.io/compatibility.html#entrynav2";

const SEARCH_AFTER_ACTIVATION: Duration = Duration::from_secs(60);
const SEARCH_INTERVAL: Duration = Duration::from_secs(2);

/// The vehicle gateways answering the HSFZ search; empty when none does.
async fn car_gateways() -> Vec<std::net::Ipv4Addr> {
    match tokio::task::spawn_blocking(|| discovery::discover(Duration::from_secs(2))).await {
        Ok(Ok(search)) => search.gateways.iter().map(|gateway| gateway.ip).collect(),
        _ => Vec::new(),
    }
}

/// Whether ordinary routing can reach `host` from here. The head unit's
/// link-local address cannot be reached without a `169.254` address of our
/// own, as on a phone or behind a Wi-Fi ENET adapter: waiting on it only
/// delays the search.
fn reachable(host: &str) -> bool {
    !discovery::needs_link_local(&discovery::local_addresses(), host)
}

fn list(addresses: &[std::net::Ipv4Addr]) -> String {
    addresses
        .iter()
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Why the head unit is unreachable whatever SSH is doing, when this device
/// has no address on its network; `None` when ordinary routing should reach it.
///
/// The built-in address is the head unit's link-local one, which is what the
/// ENET cable gives it. Behind a Wi-Fi ENET adapter this device takes a DHCP
/// address from the adapter instead and has no `169.254` address, so the
/// connection fails at once and enabling SSH at that address cannot help; the
/// head unit has to be found on the adapter's network (`connect_elsewhere`).
fn unreachable_address(host: &str) -> Option<String> {
    let locals = discovery::local_addresses();
    if !discovery::needs_link_local(&locals, host) {
        return None;
    }
    // A phone cannot add addresses: say what to check instead.
    if crate::net::is_phone() {
        return Some(format!(
            "{host} is a link-local address, which this phone has no address for, and the head unit \
             was not found on the car's network. Check that the phone is on the Wi-Fi ENET \
             adapter's Wi-Fi (or on the ENET cable through a USB Ethernet adapter, with Ethernet sharing on) and the adapter \
             or cable is plugged into the car with the ignition on. If SSH is still off, enable it: \
             the search runs again afterwards."
        ));
    }
    Some(format!(
        "{host} is a link-local address and this computer has none, so nothing here can reach \
             the head unit, whether or not SSH is enabled. Give this network connection a fixed \
             address: 169.254.1.10, mask 255.255.0.0, gateway empty. Windows only adds addresses \
             once DHCP is off. Enabling SSH also needs the car's gateway, which answers on the \
             adapter's own network, so add a second fixed address under Advanced, for example \
             192.168.16.50 with mask 255.255.255.0."
    ))
}

/// Whether an offline starter.cfg unlock is a fit response to an online
/// activation failure. It is, only when the online service could not be
/// reached or declined to help; it is not when the service reported success
/// (so SSH simply has not come up yet) or when the failure came from the head
/// unit rejecting or mishandling the request. The strings are the ones
/// `reconnect::after_activation` returns.
///
/// Note: an activation that errored because the ECU itself rejected a request
/// currently reaches here as the same generic "did not complete" string as a
/// service-unreachable failure; the raw ECU error is only logged, not returned.
/// Distinguishing those two would need `after_activation` to carry the reason.
/// Until then the evo_ssh.rs identification guard is the backstop that refuses
/// to write unless the unit is positively a supported 007.xxx one.
#[cfg_attr(not(feature = "evo_offline_unlock"), allow(dead_code))]
fn offline_unlock_appropriate(error: &str) -> bool {
    matches!(
        error,
        "The activation service reported failure; SSH is not enabled."
            | "Activation did not complete and SSH did not become reachable."
    )
}

fn activation_hint(method: ActivationMethod, host: &str) -> Option<String> {
    let reason = unreachable_address(host)?;
    Some(match method {
        ActivationMethod::Service => reason,
        ActivationMethod::EvoOffline => reason,
        ActivationMethod::OriginalNbt => format!(
            "{host} is a link-local address and this computer has none. On a Wi-Fi ENET adapter \
             the installer searches the car's network for the NBT's diagnostic service \
             and switches to the head unit's address. On the ENET cable, give this computer a \
             fixed 169.254.1.10 / 255.255.0.0 address or enter 169.254.199.99 under Connection \
             settings."
        ),
    })
}

/* NBT EVO's HMI processor has /opt/hmi/ID5 (or /fs/sda0), its hu-jacinto
 * reaches it over Qnet; the NBT and the EntryNav2 have /opt/hmi/data/ro. */
const TARGET_PROBE: &str = "uname -s && uname -n && if test -d /opt/hmi/ID5/data/ro/Plugins || test -d /fs/sda0/opt; then echo direct; elif test -d /net/hu-omap/opt/hmi/ID5/data/ro/Plugins || test -d /net/hu-omap/fs/sda0/opt; then echo hu-omap; elif test -d /opt/hmi/data/ro; then echo direct; else echo other; fi";
const TARGET_PROBE_MAX: usize = 256;
/// In the EntryNav2's own name, `xse-j6-apn-entryevo`: any other Linux computer is refused.
const LINUX_NODE: &str = "entryevo";
const MAX_SSH_CANDIDATES: usize = 8;
const EXTRA_HANDSHAKE_SECONDS: u64 = 15;
const EXTRA_AUTH_SECONDS: u64 = 15;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Probe {
    HmiDirect { node: String },
    ViaOmap { node: String },
    OtherQnx { node: String },
    Unsupported,
}

impl Probe {
    fn rank(&self) -> u8 {
        match self {
            Self::HmiDirect { .. } => 3,
            Self::ViaOmap { .. } => 2,
            Self::OtherQnx { .. } => 1,
            Self::Unsupported => 0,
        }
    }
}

fn parse_probe(output: &Output) -> Probe {
    if output.exit != Some(0) || output.truncated {
        return Probe::Unsupported;
    }
    let Ok(text) = std::str::from_utf8(&output.stdout) else {
        return Probe::Unsupported;
    };
    let Some(text) = text.strip_suffix('\n') else {
        return Probe::Unsupported;
    };
    let mut lines = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    let Some(sys) = lines.next() else {
        return Probe::Unsupported;
    };
    let Some(node) = lines.next() else {
        return Probe::Unsupported;
    };
    let Some(role) = lines.next() else {
        return Probe::Unsupported;
    };
    if lines.next().is_some()
        || (sys != "QNX" && !(sys == "Linux" && node.contains(LINUX_NODE)))
        || node.is_empty()
        || !node.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return Probe::Unsupported;
    }
    let node = node.to_owned();
    match role {
        "direct" => Probe::HmiDirect { node },
        "hu-omap" => Probe::ViaOmap { node },
        "other" => Probe::OtherQnx { node },
        _ => Probe::Unsupported,
    }
}

/* Waits long enough for a slow link. A Wi-Fi ENET adapter bridges the car's
 * Ethernet onto Wi-Fi, which adds latency to every round trip of the old
 * sshd's handshake and of each channel; the car session of 2026-11-15 had
 * OpenSSH connecting while the installer gave up. Nothing is gained by
 * waiting less: every wait below is in a `select!` with the command channel,
 * so Disconnect and Cancel end it at once. */
const AUTH_SECONDS: u64 = 60;
const PROBE_SECONDS: u64 = 60;

/* Every command runs as if typed in an SSH session: in a login shell, which
 * reads the profile and so has the session's PATH and LD_LIBRARY_PATH. The
 * shell sshd starts for a command reads no profile (dev20, dev22:
 * OnOffDSICommander not found, then its libraries not found). When SSH lands on
 * hu-jacinto, `on -f hu-omap` runs the login shell on the HMI processor.
 * Commands are fixed text and validated values without single quotes. */
fn remote_shell(command: &str, on_omap: bool) -> Option<String> {
    if command.contains('\'') {
        return None;
    }
    Some(if on_omap {
        format!("on -f hu-omap /bin/sh -l -c '{command}'")
    } else {
        format!("/bin/sh -l -c '{command}'")
    })
}

#[cfg(test)]
fn login_shell(command: &str) -> Option<String> {
    remote_shell(command, false)
}

async fn probe_target(link: &Link, events: &mpsc::Sender<Event>) -> Probe {
    let started = std::time::Instant::now();
    let result = execute(
        link,
        TARGET_PROBE,
        &[],
        TARGET_PROBE_MAX,
        PROBE_SECONDS,
        |_| {},
    )
    .await;
    let scope = if link.on_omap { " on hu-omap" } else { "" };
    let _ = events.send(Event::Detail(format!(
        "`{TARGET_PROBE}`{scope} took {:.1} s",
        started.elapsed().as_secs_f32()
    )));
    match result {
        Ok(output) => {
            let probe = parse_probe(&output);
            if probe == Probe::Unsupported {
                let _ = events.send(Event::Detail(format!(
                    "`{TARGET_PROBE}`{scope}: {}",
                    output.describe()
                )));
            } else {
                let _ = events.send(Event::Detail(format!("Target probe{scope}: {probe:?}")));
            }
            probe
        }
        Err(error) => {
            let _ = events.send(Event::Detail(format!("`{TARGET_PROBE}`{scope}: {error}")));
            Probe::Unsupported
        }
    }
}

async fn disconnect_quietly(link: Link) {
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        link.session
            .disconnect(russh::Disconnect::ByApplication, "closed", "en"),
    )
    .await;
}

fn pick_error(current: &mut Option<(u8, &'static str)>, priority: u8, message: &'static str) {
    if current.is_none_or(|(best, _)| priority >= best) {
        *current = Some((priority, message));
    }
}

struct ConnectOptions<'a> {
    user: &'a str,
    password: &'a str,
    config: Arc<client::Config>,
    events: &'a mpsc::Sender<Event>,
    base: usize,
    count: usize,
    discovered: bool,
}

/// Connects to SSH candidates in order, preferring a host that directly mounts
/// `/opt/hmi` (`hu-omap`), then `hu-jacinto` with `/net/hu-omap` reachable, then
/// another QNX node. Returns `(chosen_host, link, probe)`.
async fn connect_candidates(
    candidates: Vec<(String, u16, Option<tokio::net::TcpStream>)>,
    options: &ConnectOptions<'_>,
    commands: &mut async_mpsc::UnboundedReceiver<Command>,
) -> Result<(String, Link, Probe), &'static str> {
    let emit_phase = |index: usize, label: &str| {
        let _ = options.events.send(Event::Phase {
            index,
            count: options.count,
            label: label.into(),
            bytes: 0,
        });
    };
    let mut best: Option<(String, Link, Probe)> = None;
    let mut last_error: Option<(u8, &'static str)> = None;
    let mut sent_login_phase = false;
    let mut sent_probe_phase = false;
    let candidates: Vec<_> = candidates.into_iter().take(MAX_SSH_CANDIDATES).collect();
    let total = candidates.len();
    for (index, (host, port, preconnected)) in candidates.into_iter().enumerate() {
        let remaining = total.saturating_sub(index + 1);
        let fallback_bounded = best.as_ref().is_some_and(|(_, _, probe)| {
            matches!(probe, Probe::ViaOmap { .. } | Probe::OtherQnx { .. })
        });
        let handshake_seconds = if fallback_bounded {
            EXTRA_HANDSHAKE_SECONDS
        } else {
            120
        };
        let auth_seconds = if fallback_bounded {
            EXTRA_AUTH_SECONDS
        } else {
            AUTH_SECONDS
        };
        let stream = match preconnected {
            Some(stream) => stream,
            None => {
                let attempt = tokio::select! {
                    result = connect_tcp(&host, port) => result,
                    _ = commands.recv() => {
                        if let Some((_, old, _)) = best {
                            disconnect_quietly(old).await;
                        }
                        return Err("Connection cancelled.");
                    }
                };
                match attempt {
                    Some(stream) => stream,
                    None => {
                        let _ = options.events.send(Event::Detail(format!(
                            "Could not open SSH connection to {host}:{port}."
                        )));
                        pick_error(&mut last_error, 0, "SSH connection failed.");
                        continue;
                    }
                }
            }
        };
        let wire = Arc::new(AtomicUsize::new(0));
        let handshake_started = std::time::Instant::now();
        let handler = Handler {
            events: options.events.clone(),
        };
        let connect = tokio::time::timeout(
            Duration::from_secs(handshake_seconds),
            client::connect_stream(
                Arc::clone(&options.config),
                Counted {
                    inner: stream,
                    written: wire.clone(),
                },
                handler,
            ),
        );
        let connected = tokio::select! {
            result = connect => result,
            _ = commands.recv() => {
                if let Some((_, old, _)) = best {
                    disconnect_quietly(old).await;
                }
                return Err("Connection cancelled.");
            }
        };
        let mut session = match connected {
            Ok(Ok(session)) => session,
            Ok(Err(error)) => {
                let _ = options
                    .events
                    .send(Event::Detail(format!("SSH handshake ({host}): {error}")));
                pick_error(&mut last_error, 1, "SSH connection failed.");
                continue;
            }
            Err(_) => {
                let _ = options.events.send(Event::Detail(format!(
                    "SSH handshake ({host}): no answer within {handshake_seconds} s"
                )));
                pick_error(&mut last_error, 1, "SSH connection failed.");
                continue;
            }
        };
        // A slow handshake is the sign of a bridged link, and explains a slow
        // install; the figure makes a later report specific.
        let _ = options.events.send(Event::Detail(format!(
            "SSH handshake took {:.1} s",
            handshake_started.elapsed().as_secs_f32()
        )));
        if !sent_login_phase {
            emit_phase(options.base + 1, "Logging in");
            sent_login_phase = true;
        }
        let auth = tokio::select! {
            result = tokio::time::timeout(
                Duration::from_secs(auth_seconds),
                session.authenticate_password(options.user.to_owned(), options.password.to_owned()),
            ) => result,
            _ = commands.recv() => {
                if let Some((_, old, _)) = best {
                    disconnect_quietly(old).await;
                }
                return Err("Connection cancelled.");
            }
        };
        match auth {
            Ok(Ok(ref result)) if result.success() => {}
            Ok(Ok(_)) => {
                let _ = options.events.send(Event::Detail(format!(
                    "SSH authentication ({host}): password rejected."
                )));
                pick_error(
                    &mut last_error,
                    3,
                    "SSH authentication failed: the head unit rejected the password.",
                );
                continue;
            }
            Ok(Err(error)) => {
                let _ = options.events.send(Event::Detail(format!(
                    "SSH authentication ({host}): {error}"
                )));
                pick_error(&mut last_error, 2, "SSH authentication failed.");
                continue;
            }
            Err(_) => {
                let _ = options.events.send(Event::Detail(format!(
                    "SSH authentication ({host}): no answer in time."
                )));
                pick_error(
                    &mut last_error,
                    2,
                    "SSH authentication failed: no answer in time.",
                );
                continue;
            }
        }
        let link = Link {
            session,
            wire,
            on_omap: false,
            unit: None,
        };
        if !sent_probe_phase {
            emit_phase(options.base + 2, "Checking the head unit");
            sent_probe_phase = true;
        }
        let probe = tokio::select! {
            result = probe_target(&link, options.events) => result,
            _ = commands.recv() => {
                disconnect_quietly(link).await;
                if let Some((_, old, _)) = best {
                    disconnect_quietly(old).await;
                }
                return Err("Connection cancelled.");
            }
        };
        match &probe {
            Probe::HmiDirect { node } => {
                if let Some((_, old, _)) = best {
                    disconnect_quietly(old).await;
                }
                if options.discovered {
                    let _ = options
                        .events
                        .send(Event::Note(format!("Using {host} ({node}).")));
                }
                return Ok((host, link, probe));
            }
            Probe::ViaOmap { node } if remaining > 0 => {
                let _ = options.events.send(Event::Detail(format!(
                    "{host} is {node} (not the HMI processor); checking remaining SSH addresses…"
                )));
            }
            Probe::OtherQnx { node } if remaining > 0 => {
                let _ = options.events.send(Event::Detail(format!(
                    "{host} is QNX ({node}) without the HMI filesystem; checking remaining SSH addresses…"
                )));
            }
            Probe::Unsupported if remaining > 0 => {
                let _ = options.events.send(Event::Detail(format!(
                    "{host} did not answer as an NBT EVO QNX host; checking remaining SSH addresses…"
                )));
            }
            _ => {}
        }
        let keep = best
            .as_ref()
            .is_none_or(|(_, _, existing)| probe.rank() > existing.rank());
        if keep {
            if let Some((_, old, _)) = best.replace((host, link, probe)) {
                disconnect_quietly(old).await;
            }
        } else {
            disconnect_quietly(link).await;
        }
    }
    best.ok_or_else(|| {
        last_error
            .map(|(_, message)| message)
            .unwrap_or("SSH connection failed.")
    })
}

/// After a Connect, which head unit answered (unit.rs): its profile, or
/// `None`, with a note, for one NBT Manager does not know or that did not
/// say. The phone's actions (`ACTIONS`) learn it from the `Target` event.
async fn read_unit(link: &Link, events: &mpsc::Sender<Event>) -> Option<&'static unit::Profile> {
    let read = match execute(
        link,
        unit::COMMAND,
        &[],
        unit::MAX_OUTPUT,
        PROBE_SECONDS,
        |_| {},
    )
    .await
    {
        Ok(output) if output.exit == Some(0) && !output.truncated => unit::parse(&output.stdout),
        _ => None,
    };
    let Some(read) = read else {
        let _ = events.send(Event::Note(
            "The head unit did not say which unit it is (processor and software), so the \
             installer stops here; nothing was changed. Connect again; if it persists, send the \
             log with Debug log on."
                .into(),
        ));
        return None;
    };
    let Some(profile) = read.profile() else {
        let _ = events.send(Event::Note(format!(
            "This head unit ({}, {} processor) is not one NBT Manager runs on: it knows the NBT \
             EVO, the NBT and the EntryNav2. The installer stops here; nothing was changed.",
            read.describe(),
            read.processor
        )));
        return None;
    };
    let _ = events.send(Event::Detail(format!(
        "Head unit: {} ({}).",
        profile.name,
        read.describe()
    )));
    if profile == &unit::ORIGINAL_NBT {
        let _ = events.send(Event::Note(format!(
            "This head unit is an NBT ({}). NBT Manager for the NBT is a first \
             beta: install it only to test, and send Collect everything after a run.",
            read.describe()
        )));
    } else if profile == &unit::ENTRYNAV2 {
        let _ = events.send(Event::Note(format!(
            "This head unit is an EntryNav2 ({}). NBT Manager for the EntryNav2 is a first \
             beta: install it only to test, and send Collect everything after a run.",
            read.describe()
        )));
    } else if !read.wifi_direct {
        let _ = events.send(Event::Note(
            "This head unit has no Wi-Fi Direct, so the phone app cannot connect to NBT Manager \
             in this car. NBT Manager works on the car screen; install and update it with this \
             installer over the ENET adapter."
                .into(),
        ));
    }
    Some(profile)
}

/// After a Connect, whether the head unit is coded for apps. The values are
/// read with iDrive's coding shell (coding.rs, read-only); when they are off,
/// App Manager cannot appear: the note says how to code it (or, while coding
/// writes are on, the window offers Code for apps). A head unit the installer
/// coded before gets a note to check its coding. Where the values cannot be
/// read (no coding shell, output not understood), the installed launcher's
/// `--plugin-status` still tells a head unit that installs the plugin but
/// never loads it. Best effort: errors only reach the details.
async fn coding_check(link: &Link, unit: &'static unit::Profile, events: &mpsc::Sender<Event>) {
    if unit != &unit::EVO {
        // The coding is read with NBT EVO's coding shell only: elsewhere the
        // hint, unless the plugin is known to load.
        let _ = events.send(Event::Coding(coding::Status::default()));
        if plugin_status(link, unit, events, true).await.as_deref() != Some("loaded") {
            let _ = events.send(Event::Note(coding::guidance(unit).into()));
        }
        return;
    }
    let found = match read_coding(link, events).await {
        Ok(found) => found,
        Err(error) => {
            let _ = events.send(Event::Detail(format!("Coding not read: {error}")));
            let _ = events.send(Event::Coding(coding::Status::default()));
            plugin_status(link, unit, events, true).await;
            return;
        }
    };
    let status = found.status();
    let _ = events.send(Event::Coding(status));
    if status.changed {
        let _ = events.send(Event::Note(coding::CHECK.into()));
    }
    if found.coded() {
        let _ = events.send(Event::Detail(format!(
            "Coded for apps: {}.",
            found.describe()
        )));
        plugin_status(link, unit, events, false).await;
    } else if status.codable {
        let _ = events.send(Event::Note(format!(
            "This head unit is not coded for apps ({} off), so iDrive will not show App \
             Manager. Press Code for apps: the installer switches them on, then the head unit \
             restarts to apply it. (BimmerCode or E-Sys do the same: module HU_NBT, REMOTE_HMI, \
             A4A and A4A_REMOTE_APPS to aktiv.)",
            found.off().join(", ")
        )));
    } else {
        let _ = events.send(Event::Note(format!(
            "This head unit is not coded for apps ({}), so iDrive will not show App Manager. \
             {} Steps: https://nbtfoundry.github.io/install.html#coding",
            found.describe(),
            coding::GUIDANCE
        )));
    }
}

/// What to tell the owner when the plugin's guard keeps it from working because
/// iDrive crashed soon after its start (NBT Manager 0.58.0, NBT EVO).
fn crash_note(status: &str) -> Option<&'static str> {
    match status {
        "paused-after-crashes" => Some(
            "iDrive crashed twice in a row soon after starting, so it runs without NBT Manager \
             this time. App Manager does not open until the next start of the head unit, which \
             tries it again. Please send a report with Collect everything.",
        ),
        "off-after-crashes" => Some(
            "NBT Manager has switched itself off because iDrive kept crashing soon after \
             starting. iDrive works normally without it. Press Collect everything and send a \
             report first; installing or updating NBT Manager switches it on again.",
        ),
        _ => None,
    }
}

/// Whether iDrive loaded the plugin: the installed launcher's `--plugin-status`
/// (read-only, like the bench tools), whose word it returns. Says nothing
/// without the verb or on any error. With `warn`, "not-coded" (installed,
/// restarted since, never loaded) raises the coding note; otherwise the coding
/// was read and it is a detail.
async fn plugin_status(
    link: &Link,
    unit: &'static unit::Profile,
    events: &mpsc::Sender<Event>,
    warn: bool,
) -> Option<String> {
    let command = format!("{} --plugin-status", bench::LAUNCHER);
    let output = match execute(link, &command, &[], 64, PROBE_SECONDS, |_| {}).await {
        Ok(output) if output.exit == Some(0) => output,
        result => {
            let _ = events.send(Event::Detail(format!(
                "Plugin status not checked: {}",
                match result {
                    Ok(output) => output.describe(),
                    Err(error) => error,
                }
            )));
            return None;
        }
    };
    let token = String::from_utf8_lossy(&output.stdout);
    let token = token.strip_prefix("PLUGIN ").map(str::trim);
    match token {
        Some("not-coded") if warn => {
            let _ = events.send(Event::Note(format!(
                "NBT Manager is installed, but iDrive is not loading it: this head unit is not \
                 coded for apps, so App Manager will not appear. {} Steps: \
                 https://nbtfoundry.github.io/install.html#coding",
                coding::guidance(unit)
            )));
        }
        Some(status) => {
            let _ = events.send(match crash_note(status) {
                Some(note) => Event::Note(note.into()),
                None => Event::Detail(format!("Plugin status: {status}.")),
            });
        }
        None => {
            let _ = events.send(Event::Detail(format!(
                "Plugin status: {}",
                output.describe()
            )));
        }
    }
    token.map(str::to_owned)
}

async fn third_party_check(link: &Link, events: &mpsc::Sender<Event>, announce: bool) {
    let status = match inspect_third_party(link, events).await {
        Ok(status) => status,
        Err(error) => {
            let _ = events.send(Event::Detail(format!(
                "Third-party plugins not inspected: {error}"
            )));
            let _ = events.send(Event::ThirdParty(third_party::Status::default()));
            return;
        }
    };
    let _ = events.send(Event::ThirdParty(status.clone()));
    if !announce || status.items.is_empty() {
        return;
    }
    let names = status
        .items
        .iter()
        .map(|item| item.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if status.items.iter().any(|item| item.id_conflict) {
        let clashing = status
            .items
            .iter()
            .filter(|item| item.id_conflict)
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>();
        let (uses, it) = if clashing.len() == 1 {
            ("uses", "it")
        } else {
            ("use", "them")
        };
        let clashing = clashing.join(", ");
        let _ = events.send(Event::Note(format!(
            "{clashing} {uses} the same iDrive IDs as NBT Manager. iDrive cannot run both: App Manager's entry may not respond and {clashing} may stop working. Remove {it} above, or keep {it} and do not install NBT Manager."
        )));
    } else if status.items.iter().any(|item| item.runtime_conflict) {
        let _ = events.send(Event::Note(format!(
            "Found companion or standalone software on the head unit ({names}). Review or remove it above if you intend to use NBT Manager's built-in equivalent."
        )));
    } else {
        let _ = events.send(Event::Note(format!(
            "Found other iDrive plugin(s) on the head unit: {names}."
        )));
    }
}

async fn inspect_third_party(
    link: &Link,
    events: &mpsc::Sender<Event>,
) -> Result<third_party::Status, String> {
    let output = execute(
        link,
        third_party::INSPECT_COMMAND,
        &[],
        third_party::INSPECT_MAX,
        third_party::INSPECT_SECONDS,
        |_| {},
    )
    .await?;
    let _ = events.send(Event::Detail(format!(
        "Third-party inspect: {}",
        output.describe()
    )));
    if output.exit != Some(0) || output.truncated {
        return Err(output.describe());
    }
    third_party::parse(&output.stdout).ok_or_else(|| "unexpected inspect output".into())
}

async fn run_remove_third_party(
    link: &Link,
    ids: &[String],
    events: &mpsc::Sender<Event>,
) -> (bool, String) {
    if ids.is_empty() || ids.len() > 64 || !ids.iter().all(|id| third_party::valid_item_id(id)) {
        return (false, "Invalid third-party plugin identifier.".into());
    }
    let mut unique_ids = Vec::with_capacity(ids.len());
    for id in ids {
        if !unique_ids.contains(&id.as_str()) {
            unique_ids.push(id.as_str());
        }
    }
    let status = match inspect_third_party(link, events).await {
        Ok(status) => status,
        Err(error) => return (false, format!("Could not inspect the head unit: {error}")),
    };
    let mut matched = Vec::with_capacity(unique_ids.len());
    for id in &unique_ids {
        let Some(item) = status.items.iter().find(|entry| entry.id == *id) else {
            let _ = events.send(Event::ThirdParty(status));
            return (false, format!("{id} was not found on the head unit."));
        };
        if !item.removable {
            let name = item.name.clone();
            let _ = events.send(Event::ThirdParty(status));
            return (false, format!("{name} cannot be removed automatically."));
        }
        matched.push(item.clone());
    }
    let refs: Vec<&third_party::Item> = matched.iter().collect();
    let Some(command) = third_party::clean_command(&refs) else {
        let _ = events.send(Event::ThirdParty(status));
        return (false, "Third-party item has no removable paths.".into());
    };
    let needs_remount = matched.iter().any(|item| item.needs_remount);
    let needs_restart = matched.iter().any(|item| item.needs_restart);
    let steps = if needs_remount { 3 } else { 1 };
    if needs_remount {
        phase(
            events,
            0,
            steps,
            "Making the iDrive plugin folder writable",
            0,
        );
        // Third-party plugins are inspected on NBT EVO only.
        if let Err(error) = make_writable(link, &unit::EVO, events).await {
            return (false, error);
        }
    }
    phase(
        events,
        usize::from(needs_remount),
        steps,
        "Removing third-party files",
        0,
    );
    let _ = events.send(Event::Detail(format!("Running: {command}")));
    let names = matched
        .iter()
        .map(|item| item.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let result = match execute(link, &command, &[], 256, 120, |_| {}).await {
        Ok(output) if output.succeeded(b"REMOVED\n") => {
            let message = if needs_restart {
                if matched.len() == 1 {
                    format!("Removed {names}. Restart the head unit for iDrive to unload it.")
                } else {
                    format!("Removed {names}. Restart the head unit for iDrive to unload them.")
                }
            } else {
                format!("Removed {names}.")
            };
            (true, message)
        }
        Ok(output) => (false, format!("Removal failed ({}).", output.describe())),
        Err(error) => (false, format!("The command did not complete: {error}")),
    };
    if needs_remount {
        phase(events, 2, steps, READ_ONLY_STEP, 0);
        make_read_only(link, &unit::EVO, events).await;
    }
    third_party_check(link, events, false).await;
    if result.0 && needs_restart {
        let _ = events.send(Event::RestartNeeded);
    }
    result
}

/// The coding shell starts in a second or two; reading or writing three values
/// is quick. The limit only bounds a shell that never ends.
const CODING_SECONDS: u64 = 60;
/// The shell's prompts and traces around the few lines read.
const CODING_OUTPUT_MAX: usize = 16 * 1024;

/// Reads the three coding values, and whether a backup exists.
async fn read_coding(link: &Link, events: &mpsc::Sender<Event>) -> Result<coding::Coding, String> {
    let script = coding::read_script();
    let output = execute(
        link,
        &coding::read_command(),
        &[&script],
        CODING_OUTPUT_MAX,
        CODING_SECONDS,
        |_| {},
    )
    .await?;
    let _ = events.send(Event::Detail(format!("Coding read: {}", output.describe())));
    if output.exit == Some(5) {
        return Err("iDrive's coding shell (sysetshellevo) is not on this head unit".into());
    }
    coding::parse(&output.stdout)
}

/// Code for apps and Restore coding: read the values, save them (before the
/// first change only) or load the saved ones, write, then read again to check.
/// Asks for the head unit restart that applies the coding.
async fn run_coding(
    link: &Link,
    action: bench::Action,
    events: &mpsc::Sender<Event>,
) -> (bool, String) {
    let restore = action == bench::Action::RestoreCoding;
    // Off until a car proves a write that survives a restart (coding.rs):
    // nothing is read, saved or written.
    if !coding::writes() {
        return (false, coding::writes_off(restore));
    }
    let count = 4;
    phase(events, 0, count, "Reading the coding", 0);
    let found = match read_coding(link, events).await {
        Ok(found) => found,
        Err(error) => {
            return (
                false,
                format!("The head unit's coding could not be read ({error}). Nothing changed."),
            );
        }
    };
    let _ = events.send(Event::Coding(found.status()));
    let saved = if restore {
        phase(events, 1, count, "Reading the saved coding", 0);
        match load_backup(link, events).await {
            Ok(saved) => Some(saved),
            Err(error) => return (false, error),
        }
    } else {
        None
    };
    let script = match &saved {
        Some(saved) if saved.same_values(&found) => {
            let dropped = drop_backup(link, events).await;
            let _ = events.send(Event::Coding(coding::Status {
                restorable: !dropped,
                changed: !dropped,
                ..found.status()
            }));
            return (
                true,
                format!(
                    "The coding already holds the saved values ({}): nothing changed.",
                    found.describe()
                ),
            );
        }
        Some(saved) => saved.restore_script(),
        None if found.coded() => {
            return (
                true,
                format!(
                    "Already coded for apps ({}): nothing changed.",
                    found.describe()
                ),
            );
        }
        None => {
            let Some(script) = found.write_script() else {
                return (
                    false,
                    format!(
                        "The installer does not change these coding values ({}). Nothing changed: code the head unit with BimmerCode or E-Sys.",
                        found.describe()
                    ),
                );
            };
            phase(events, 1, count, "Saving the coding found", 0);
            if let Err(error) = save_backup(link, &found, events).await {
                return (false, error);
            }
            script
        }
    };
    phase(events, 2, count, "Writing the coding", 0);
    let _ = events.send(Event::Detail(format!(
        "Coding script: {}",
        printable(&script)
    )));
    let written = execute(
        link,
        &coding::write_command(),
        &[&script],
        CODING_OUTPUT_MAX,
        CODING_SECONDS,
        |_| {},
    )
    .await;
    let refused = match &written {
        Ok(output) => {
            let _ = events.send(Event::Detail(format!(
                "Coding write: {}",
                output.describe()
            )));
            let mut errors = coding::errors(&output.stdout);
            errors.extend(coding::errors(&output.stderr));
            errors
        }
        Err(error) => vec![error.clone()],
    };
    // Whatever the shell said, the values now in place decide.
    phase(events, 3, count, "Checking the coding", 0);
    let after = match read_coding(link, events).await {
        Ok(after) => after,
        Err(error) => {
            return (
                false,
                format!(
                    "The coding could not be read back ({error}); writing it said: {}.",
                    if refused.is_empty() {
                        "nothing wrong".to_owned()
                    } else {
                        refused.join("; ")
                    }
                ),
            );
        }
    };
    let _ = events.send(Event::Coding(after.status()));
    let applied = match &saved {
        Some(saved) => after.same_values(saved),
        None => after.coded(),
    };
    if !applied || !refused.is_empty() {
        return (
            false,
            format!(
                "The head unit did not take the new coding (now {}){}.",
                after.describe(),
                if refused.is_empty() {
                    String::new()
                } else {
                    format!("; the coding shell said: {}", refused.join("; "))
                }
            ),
        );
    }
    if restore && drop_backup(link, events).await {
        let _ = events.send(Event::Coding(coding::Status {
            restorable: false,
            changed: false,
            ..after.status()
        }));
    }
    let _ = events.send(Event::RestartNeeded);
    (true, bench::done(&action, 0))
}

/// Coding checked: the owner checked the coding after an earlier Code for
/// apps ([`coding::CHECK`]). Deletes the installer's own backup folder only
/// ([`coding::drop_backup_command`]), never the coding, so it runs while coding
/// writes are off; then reads the coding again, and the note is gone for every
/// installer that connects next.
async fn run_coding_checked(link: &Link, events: &mpsc::Sender<Event>) -> (bool, String) {
    let count = 2;
    phase(events, 0, count, "Removing the installer's note", 0);
    if !drop_backup(link, events).await {
        return (
            false,
            "The installer's note could not be removed (see the details). The coding did not change."
                .into(),
        );
    }
    phase(events, 1, count, "Reading the coding", 0);
    match read_coding(link, events).await {
        Ok(found) => {
            let _ = events.send(Event::Coding(found.status()));
            if found.backup {
                return (
                    false,
                    "The installer's note is still on the head unit. The coding did not change."
                        .into(),
                );
            }
        }
        Err(error) => {
            let _ = events.send(Event::Detail(format!("Coding not read: {error}")));
            let _ = events.send(Event::Coding(coding::Status::default()));
        }
    }
    (true, bench::done(&bench::Action::CodingChecked, 0))
}

/// Saves the values found before the first change; an existing backup is kept.
async fn save_backup(
    link: &Link,
    found: &coding::Coding,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    let text = found.backup_text();
    match execute(
        link,
        &coding::save_backup_command(),
        &[&text],
        64,
        PROBE_SECONDS,
        |_| {},
    )
    .await
    {
        Ok(output) if output.succeeded(b"SAVED\n") || output.succeeded(b"KEPT\n") => {
            let saved = load_backup(link, events).await?;
            if saved
                .values
                .iter()
                .zip(&found.values)
                .any(|(a, b)| a.target != b.target)
                || (output.succeeded(b"SAVED\n") && !saved.same_values(found))
            {
                return Err("The coding backup could not be verified; nothing changed.".into());
            }
            let _ = events.send(Event::Detail(format!(
                "Coding backup {}: {}",
                coding::BACKUP,
                if output.stdout == b"KEPT\n" {
                    "kept from an earlier change"
                } else {
                    "saved"
                }
            )));
            Ok(())
        }
        Ok(output) => Err(format!(
            "The coding found could not be saved on the head unit, so nothing changed ({}).",
            output.describe()
        )),
        Err(error) => Err(format!(
            "The coding found could not be saved on the head unit, so nothing changed ({error})."
        )),
    }
}

/// The values saved before the installer's first change.
async fn load_backup(link: &Link, events: &mpsc::Sender<Event>) -> Result<coding::Coding, String> {
    let output = execute(
        link,
        &coding::load_backup_command(),
        &[],
        1024,
        PROBE_SECONDS,
        |_| {},
    )
    .await
    .map_err(|error| format!("The saved coding could not be read ({error}). Nothing changed."))?;
    let _ = events.send(Event::Detail(format!(
        "Coding backup: {}",
        output.describe()
    )));
    match output.exit {
        Some(6) => Err("There is no saved coding on this head unit: the installer has not changed its coding, or it was restored already. Nothing changed.".into()),
        Some(0) => coding::parse(&output.stdout).map_err(|error| {
            format!("The saved coding in {} is not readable ({error}). Nothing changed.", coding::BACKUP)
        }),
        _ => Err(format!(
            "The saved coding could not be read ({}). Nothing changed.",
            output.describe()
        )),
    }
}

/// Deletes the backup once restored, or once the owner checked the coding
/// (Coding checked); says whether it is gone.
async fn drop_backup(link: &Link, events: &mpsc::Sender<Event>) -> bool {
    match execute(
        link,
        &coding::drop_backup_command(),
        &[],
        64,
        PROBE_SECONDS,
        |_| {},
    )
    .await
    {
        Ok(output) if output.succeeded(b"OK\n") => true,
        result => {
            let _ = events.send(Event::Detail(format!(
                "The coding backup was not deleted: {}",
                match result {
                    Ok(output) => output.describe(),
                    Err(error) => error,
                }
            )));
            false
        }
    }
}

/// The launcher's known refusals, explained; the raw text is logged as well.
/// Its reason is the last line: the login shell's profile can print first
/// (`/etc/profile[28]: bind: cannot bind, not a tty` on the car).
/// `unit`: the head unit, whose plugin folder a refusal names (NBT EVO's
/// when not read).
fn known_error(stderr: &[u8], unit: Option<&unit::Profile>) -> Option<String> {
    let unit = unit.unwrap_or(&unit::EVO);
    let text = std::str::from_utf8(stderr).ok()?.strip_suffix('\n')?;
    let text = text.rsplit('\n').next()?;
    if let Some(reason) = text.strip_prefix("HMI layout: ") {
        return Some(format!(
            "The head unit refused the iDrive plugin folder: {reason}."
        ));
    }
    if let Some(reason) = text.strip_prefix("manager storage: ") {
        return Some(format!(
            "The head unit refused the manager storage (/var/opt/nbt-manager): {reason}."
        ));
    }
    Some(match text {
        // The launcher found no /var/opt/nbt-manager (or not one it owns).
        "nbt-manager-launcher: managed root must be an owned, private directory" => {
            "NBT Manager is not installed on this head unit: use Install.".into()
        }
        "insufficient HMI storage" => "There is not enough space for the iDrive plugin.".into(),
        "unsupported platform" => format!(
            "The head unit does not run this release: it is not the {} the release is for.",
            unit.name
        ),
        "unsafe HMI plugin directory" => format!(
            "The head unit refused {} (unexpected permissions, ownership, symbolic link, or \
             files). Run Collect everything in Test tools to inspect it.",
            unit.plugins()
        ),
        "existing HMI plugin conflicts with release" => {
            "A different NBT Manager iDrive plugin is installed. Remove NBT Manager first.".into()
        }
        "manager operation is in progress" => {
            "NBT Manager is open or busy on the head unit. Close it and try again.".into()
        }
        "manager update awaiting confirmation" => "The manager update is not confirmed yet. Open \
            NBT Manager on the car, keep it open for 10 seconds, close it, then try again."
            .into(),
        "manager release sequence rejected" => {
            "NBT Manager on the head unit is already at this version or newer.".into()
        }
        "manager state requires recovery" => "NBT Manager's previous release on the head unit \
            failed verification. Remove NBT Manager, then install it again."
            .into(),
        "conflicting manager setup files" => {
            "NBT Manager is already installed with another release: use Update instead.".into()
        }
        "application already provisioned" => "This application is already installed. To replace it \
            with this kit's build, send the kit's phone package from Install or update in the manager, \
            or uninstall it in the manager (hold its name, then Uninstall) and install it again."
            .into(),
        _ => return None,
    })
}

fn phase(events: &mpsc::Sender<Event>, index: usize, count: usize, label: &str, bytes: usize) {
    let _ = events.send(Event::Phase {
        index,
        count,
        label: label.to_owned(),
        bytes,
    });
}

/* One logged command with its inputs; Ok when it exits 0 and prints exactly
 * `expected`, else an error naming the step with what the head unit said.
 * Commands carry only generated paths, sizes, digests and compatibility
 * tokens, never credentials. */
async fn step(
    link: &Link,
    label: &str,
    command: &str,
    inputs: &[&[u8]],
    expected: &[u8],
    seconds: u64,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    let total: usize = inputs.iter().map(|input| input.len()).sum();
    let _ = events.send(Event::Detail(format!("{label}: {command}")));
    let output = match execute(link, command, inputs, 64, seconds, |done| {
        let _ = events.send(Event::Progress {
            sent: done.min(total),
            total,
        });
    })
    .await
    {
        Ok(output) => output,
        Err(error) => {
            let _ = events.send(Event::Detail(format!("{label} failed: {error}")));
            return Err(format!(
                "{label} failed: the connection broke or the head unit stopped answering."
            ));
        }
    };
    if output.succeeded(expected) {
        let _ = events.send(Event::Detail(format!("{label}: done.")));
        return Ok(());
    }
    let _ = events.send(Event::Detail(format!(
        "{label} failed: {} (expected stdout {})",
        output.describe(),
        printable(expected)
    )));
    Err(known_error(&output.stderr, link.unit)
        .unwrap_or_else(|| format!("{label} failed on the head unit.")))
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 32 lowercase hex digits from OS randomness.
fn nonce() -> Result<String, String> {
    let mut random = [0u8; 16];
    rand::rngs::SysRng
        .try_fill_bytes(&mut random)
        .map_err(|_| "No randomness available on this computer.".to_owned())?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

/* NBT EVO's plugin folder is on a partition mounted read-only at boot;
 * installing and removing write to it, so they remount it first, every time.
 * Whether it worked is checked by the launcher (install) and by the removal
 * command. The NBT's is always writable: nothing to do. */
async fn make_writable(
    link: &Link,
    unit: &unit::Profile,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    let Some(command) = bench::remount(unit) else {
        return Ok(());
    };
    step(link, WRITABLE_STEP, &command, &[], b"OK\n", 30, events)
        .await
        .map_err(|_| "The head unit refused to make the iDrive plugin folder writable.".to_owned())
}

async fn tighten_plugins(link: &Link, unit: &unit::Profile, events: &mpsc::Sender<Event>) {
    for (name, command) in [
        ("plugin folder", bench::tighten_plugins(unit)),
        ("/var/opt", bench::TIGHTEN_VAR_OPT.to_owned()),
    ] {
        // On original NBT this check must succeed before staging there.
        if unit == &unit::ORIGINAL_NBT && command == bench::TIGHTEN_VAR_OPT {
            continue;
        }
        let _ = events.send(Event::Detail(format!(
            "Tightening {name} permissions: {command}"
        )));
        match execute(link, &command, &[], 256, 30, |_| {}).await {
            Ok(output) if output.succeeded(b"OK\n") => {}
            Ok(output) => {
                let _ = events.send(Event::Detail(format!(
                    "Tightening {name} permissions returned {}",
                    output.describe()
                )));
            }
            Err(error) => {
                let _ = events.send(Event::Detail(format!(
                    "Tightening {name} permissions skipped: {error}"
                )));
            }
        }
    }
}

/* Back to read-only, as after boot, whatever the outcome. A failure only
 * leaves the partition writable until the next reboot, so it is reported
 * as a note and does not change the operation's own result. */
async fn make_read_only(link: &Link, unit: &unit::Profile, events: &mpsc::Sender<Event>) {
    let Some(command) = bench::remount_read_only(unit) else {
        return;
    };
    if step(link, READ_ONLY_STEP, &command, &[], b"OK\n", 30, events)
        .await
        .is_err()
    {
        let _ = events.send(Event::Note(
            "The iDrive plugin folder could not be made read-only again; it is read-only after the next reboot.".into(),
        ));
    }
}

const WRITABLE_STEP: &str = "Making the iDrive plugin folder writable";
const READ_ONLY_STEP: &str = "Making the iDrive plugin folder read-only again";

/// The steps of an operation on `unit`: `middle`, between making the plugin
/// folder writable and read-only again where the unit remounts it.
fn steps(unit: &unit::Profile, middle: &[&'static str]) -> Vec<&'static str> {
    let remount = unit.partition.is_some();
    let mut steps = Vec::new();
    if remount {
        steps.push(WRITABLE_STEP);
    }
    steps.extend_from_slice(middle);
    if remount {
        steps.push(READ_ONLY_STEP);
    }
    steps
}

/// Step `label` of `steps` begins.
fn begin(events: &mpsc::Sender<Event>, steps: &[&str], label: &str, bytes: usize) {
    let index = steps.iter().position(|step| *step == label).unwrap_or(0);
    phase(events, index, steps.len(), label, bytes);
}

fn installer_valid(
    launcher: &[u8],
    release: &[u8],
    key: &[u8],
    digest: &str,
    compat: &str,
) -> bool {
    !launcher.is_empty()
        && launcher.len() <= 64 * 1024 * 1024
        && !key.is_empty()
        && key.len() <= 16384
        && !release.is_empty()
        && release.len() <= 128 * 1024 * 1024 + 4096 + 400
        && valid_digest(digest)
        && !compat.is_empty()
        && compat.len() <= 48
        && compat
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}

const UPLOAD_STEP: &str = "Uploading the launcher";
const INSTALL_STEP: &str = "Installing the manager and iDrive plugin";
const CLEANUP_STEP: &str = "Removing the staging folder";
/// Install's steps between the remounts.
const INSTALL_STEPS: [&str; 3] = [UPLOAD_STEP, INSTALL_STEP, CLEANUP_STEP];

/// Why Install or Update sends nothing: the release is for the other unit.
fn wrong_unit(release: &unit::Profile, head_unit: &unit::Profile) -> String {
    format!(
        "This NBT Manager release is for the {}, and this head unit is an {}: nothing was sent. \
         Choose the {}'s release, then try again.",
        release.name, head_unit.name, head_unit.name
    )
}

/* Remount where needed, upload the launcher to a private staging folder, let
 * it verify and install the signed release (it checks the head unit and names
 * what it refuses), always remove the staging folder, and always remount
 * read-only. The staging path is generated locally; every shell argument is
 * fixed or validated. */
#[allow(clippy::too_many_arguments)]
async fn install(
    link: &Link,
    unit: &'static unit::Profile,
    launcher: &'static [u8],
    release: &'static [u8],
    key: &'static [u8],
    digest: &str,
    compat: &str,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    if !installer_valid(launcher, release, key, digest, compat) {
        return Err(format!(
            "The bundled installer is invalid: launcher {} bytes, key {} bytes, release {} bytes, compatibility {compat:?}.",
            launcher.len(),
            key.len(),
            release.len()
        ));
    }
    let steps = steps(unit, &INSTALL_STEPS);
    let result = install_writable(
        link, unit, &steps, launcher, release, key, digest, compat, events,
    )
    .await;
    if unit.partition.is_some() {
        begin(events, &steps, READ_ONLY_STEP, 0);
        make_read_only(link, unit, events).await;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn install_writable(
    link: &Link,
    unit: &'static unit::Profile,
    steps: &[&str],
    launcher: &'static [u8],
    release: &'static [u8],
    key: &'static [u8],
    digest: &str,
    compat: &str,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    let path = staging_path(unit)?;
    if unit.partition.is_some() {
        begin(events, steps, WRITABLE_STEP, 0);
    }
    make_writable(link, unit, events).await?;
    tighten_plugins(link, unit, events).await;
    let _ = events.send(Event::Detail(format!(
        "Sending launcher ({} bytes), key ({} bytes) and release ({} bytes) to {path}.",
        launcher.len(),
        key.len(),
        release.len()
    )));
    begin(events, steps, UPLOAD_STEP, launcher.len());
    upload_launcher(link, unit, &path, launcher, events).await?;
    let _ = events.send(Event::Message("Verifying and installing on the head unit…"));
    begin(events, steps, INSTALL_STEP, key.len() + release.len());
    let installed = step(
        link,
        INSTALL_STEP,
        &format!(
            "{path}/launcher --bootstrap-manager {} {} {compat} {digest}",
            key.len(),
            release.len()
        ),
        &[key, release],
        b"INSTALLED\n",
        600,
        events,
    )
    .await;
    begin(events, steps, CLEANUP_STEP, 0);
    cleanup_staging(link, unit, &path, events).await;
    installed
}

const STAGE_STEP: &str = "Sending the update";
const REFRESH_STEP: &str = "Updating the launcher and iDrive entry";
/// Update's steps between the remounts.
const UPDATE_STEPS: [&str; 4] = [UPLOAD_STEP, STAGE_STEP, REFRESH_STEP, CLEANUP_STEP];

/* Remount where needed, upload the release's own launcher to a private
 * staging folder, let it stage the release (`--stage-update`) and replace the
 * installed launcher and iDrive plugin (`--refresh-setup`), always remove the
 * staging folder and always remount read-only. The installed launcher is not
 * used: a launcher older than the release's format (NBTRLS2, NBTRLS3) could
 * not stage it. */
async fn update(
    link: &Link,
    unit: &'static unit::Profile,
    launcher: &'static [u8],
    release: &'static [u8],
    digest: &str,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    if release.is_empty()
        || release.len() > 128 * 1024 * 1024 + 4096 + 400
        || !valid_digest(digest)
        || launcher.is_empty()
        || launcher.len() > 64 * 1024 * 1024
    {
        return Err("The bundled release or launcher is invalid.".into());
    }
    let steps = steps(unit, &UPDATE_STEPS);
    let result = update_writable(link, unit, &steps, launcher, release, digest, events).await;
    if unit.partition.is_some() {
        begin(events, &steps, READ_ONLY_STEP, 0);
        make_read_only(link, unit, events).await;
    }
    result
}

async fn update_writable(
    link: &Link,
    unit: &'static unit::Profile,
    steps: &[&str],
    launcher: &'static [u8],
    release: &'static [u8],
    digest: &str,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    let path = staging_path(unit)?;
    if unit.partition.is_some() {
        begin(events, steps, WRITABLE_STEP, 0);
    }
    make_writable(link, unit, events).await?;
    tighten_plugins(link, unit, events).await;
    begin(events, steps, UPLOAD_STEP, launcher.len());
    upload_launcher(link, unit, &path, launcher, events).await?;
    let result = stage_and_refresh(link, steps, &path, release, digest, events).await;
    begin(events, steps, CLEANUP_STEP, 0);
    cleanup_staging(link, unit, &path, events).await;
    result
}

async fn stage_and_refresh(
    link: &Link,
    steps: &[&str],
    path: &str,
    release: &'static [u8],
    digest: &str,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    begin(events, steps, STAGE_STEP, release.len());
    step(
        link,
        STAGE_STEP,
        &format!("{path}/launcher --stage-update {} {digest}", release.len()),
        &[release],
        b"PENDING\n",
        600,
        events,
    )
    .await?;
    begin(events, steps, REFRESH_STEP, 0);
    match refresh(link, path, events).await {
        Ok(true) => {
            let _ = events.send(Event::Message(
                "iDrive entry replaced. iDrive loads it after a restart.",
            ));
            let _ = events.send(Event::RestartNeeded);
        }
        Ok(false) => {
            let _ = events.send(Event::Message(
                "iDrive entry unchanged (same checksums): no iDrive restart needed.",
            ));
        }
        // The update is staged: NBT Manager replaces its launcher and iDrive
        // entry itself the first time it opens.
        Err(error) => {
            let _ = events.send(Event::Note(format!(
                "{error} The update is staged; NBT Manager updates its launcher and iDrive entry \
                 itself the first time it opens."
            )));
        }
    }
    Ok(())
}

/// Ok(true) when the iDrive plugin was replaced (iDrive loads it after a
/// restart); files whose checksums match the release are left alone.
async fn refresh(link: &Link, path: &str, events: &mpsc::Sender<Event>) -> Result<bool, String> {
    let label = REFRESH_STEP;
    let command = format!("{path}/launcher --refresh-setup");
    let _ = events.send(Event::Detail(format!("{label}: {command}")));
    match execute(link, &command, &[], 64, 120, |_| {}).await {
        Ok(output) if output.succeeded(b"REFRESHED plugin\n") => {
            shim_refused(&output.stderr, events);
            Ok(true)
        }
        Ok(output) if output.succeeded(b"REFRESHED\n") => {
            shim_refused(&output.stderr, events);
            Ok(false)
        }
        Ok(output) => {
            let _ = events.send(Event::Detail(format!(
                "{label} failed: {}",
                output.describe()
            )));
            Err(known_error(&output.stderr, link.unit)
                .unwrap_or_else(|| format!("{label} failed on the head unit.")))
        }
        Err(error) => {
            let _ = events.send(Event::Detail(format!("{label} failed: {error}")));
            Err(format!(
                "{label} failed: the connection broke or the head unit stopped answering."
            ))
        }
    }
}

/// The launcher names a capture shim its tests refused on standard error; the
/// rest of the update went on, so it is a note, not a failure.
fn shim_refused(stderr: &[u8], events: &mpsc::Sender<Event>) {
    for line in String::from_utf8_lossy(stderr).lines() {
        if let Some(reason) = line.strip_prefix("capture shim refused, nothing changed: ") {
            let _ = events.send(Event::Note(format!(
                "The capture shim failed its tests on the head unit and was not installed: {reason}"
            )));
        }
    }
}

// Some original NBT units reject mkdir under /tmp (installer #4).
// Use the same writable filesystem as the launcher, outside its live tree.
fn staging_path(unit: &unit::Profile) -> Result<String, String> {
    let prefix = if unit == &unit::ORIGINAL_NBT {
        "/var/opt/nbt-manager-stage-"
    } else {
        "/tmp/nbt-manager-"
    };
    Ok(format!("{prefix}{}", nonce()?))
}

async fn upload_launcher(
    link: &Link,
    unit: &unit::Profile,
    path: &str,
    launcher: &[u8],
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    if unit != &unit::ORIGINAL_NBT {
        return step(
            link,
            UPLOAD_STEP,
            &upload_command(path),
            &[launcher],
            b"READY\n",
            600,
            events,
        )
        .await;
    }
    // Confirm exclusive creation before sending bytes. Never clean up a
    // folder whose creation was refused or not acknowledged.
    let create = format!(
        "umask 077; test ! -L /var/opt && test -d /var/opt && chmod 755 /var/opt && mkdir {path} && echo CREATED"
    );
    step(link, UPLOAD_STEP, &create, &[], b"CREATED\n", 30, events)
        .await
        .map_err(|error| format!("{error} Could not confirm a private staging folder in /var/opt. Check the SSH target and writable storage on the NBT."))?;
    let upload = format!("cat > {path}/launcher && chmod 700 {path}/launcher && echo READY");
    let result = step(
        link,
        UPLOAD_STEP,
        &upload,
        &[launcher],
        b"READY\n",
        600,
        events,
    )
    .await;
    if result.is_err() {
        cleanup_staging(link, unit, path, events).await;
    }
    result
}

async fn cleanup_staging(
    link: &Link,
    unit: &unit::Profile,
    path: &str,
    events: &mpsc::Sender<Event>,
) {
    if let Err(error) = step(
        link,
        CLEANUP_STEP,
        &cleanup_command(path),
        &[],
        b"",
        30,
        events,
    )
    .await
    {
        let detail = if unit == &unit::ORIGINAL_NBT {
            format!("The staging folder may remain at {path}.")
        } else {
            "It is cleared at the next reboot.".to_owned()
        };
        let _ = events.send(Event::Note(format!("{error} {detail}")));
    }
}

/* Commands for the head unit's host processor use only what its minimal image
 * is known to have: the QNX shell's built-ins (echo, test, umask, :) and mkdir,
 * cat, chmod, rm (the car inventory ran them there). There is no printf there:
 * the first in-car install failed on it (exit status 126) after the upload. */
fn upload_command(path: &str) -> String {
    format!(
        "umask 077; mkdir {path} && cat > {path}/launcher && chmod 700 {path}/launcher && echo READY"
    )
}

/* `path` is the locally generated, nonce-suffixed staging folder. */
fn cleanup_command(path: &str) -> String {
    format!("rm -rf {path}; test ! -e {path}")
}

/// How long the head unit restart waits for an answer before taking it as under way.
const RESTART_ANSWER_SECONDS: u64 = 5;

/// `execute` errors raised before the head unit had the command: a restart
/// that ends with one of these never started.
fn not_sent(error: &str) -> bool {
    [
        "could not open",
        "timed out opening",
        "command contains",
        "could not send",
        "timed out sending",
    ]
    .iter()
    .any(|prefix| error.starts_with(prefix))
}

/// The session's display test (NBT), for Collect everything.
#[derive(Default)]
struct DisplayRecord {
    /// Each run's command and output, and what the user saw.
    report: Option<Vec<u8>>,
    /// The last read-only run found a usable window configuration: the test
    /// picture may run.
    picture: bool,
    /// The test picture made a window: what was seen may be noted.
    seen: bool,
}

/* Removal writes to the plugin folder: remount it writable first and
 * read-only last, whatever happened in between, where the unit remounts it.
 * `display`: the session's display test, kept for Collect everything. */
async fn run_bench(
    link: &Link,
    unit: &'static unit::Profile,
    action: bench::Action,
    test_app: Option<TestApp>,
    display: &mut DisplayRecord,
    events: &mpsc::Sender<Event>,
) -> (bool, String) {
    match action {
        bench::Action::CollectAll => {
            return run_collect(link, unit, display.report.as_deref(), events).await;
        }
        bench::Action::DisplayTest => {
            return run_display_test(link, unit, false, display, events).await;
        }
        bench::Action::DisplayPicture if !display.picture => {
            return (
                false,
                "Run the display test first: the test picture needs a usable window configuration."
                    .into(),
            );
        }
        bench::Action::DisplayPicture => {
            return run_display_test(link, unit, true, display, events).await;
        }
        bench::Action::DisplaySeen(_) if !display.seen => {
            return (false, "Show the test picture first.".into());
        }
        bench::Action::CarScreen(request) => {
            return run_car_screen(link, unit, request, events).await;
        }
        bench::Action::DisplaySeen(seen) => {
            display.seen = false;
            display
                .report
                .get_or_insert_with(Vec::new)
                .extend_from_slice(
                    format!("Seen on the car screen: {}.\n", seen.describe()).as_bytes(),
                );
            return (true, bench::done(&action, 0));
        }
        _ => {}
    }
    if matches!(
        action,
        bench::Action::CodeForApps | bench::Action::RestoreCoding
    ) {
        return run_coding(link, action, events).await;
    }
    if action == bench::Action::CodingChecked {
        return run_coding_checked(link, events).await;
    }
    let third_party = matches!(
        action,
        bench::Action::RemoveThirdParty(_) | bench::Action::CleanThirdParty(_)
    );
    // Third-party plugins are known on NBT EVO only (third_party.rs).
    if third_party && unit != &unit::EVO {
        return (false, unavailable(unit));
    }
    if let bench::Action::RemoveThirdParty(ref id) = action {
        return run_remove_third_party(link, std::slice::from_ref(id), events).await;
    }
    if let bench::Action::CleanThirdParty(ref ids) = action {
        return run_remove_third_party(link, ids, events).await;
    }
    if action != bench::Action::RemoveAll {
        return run_bench_command(link, unit, action, test_app, events).await;
    }
    let result = match make_writable(link, unit, events).await {
        Ok(()) => run_bench_command(link, unit, action, test_app, events).await,
        Err(error) => (false, error),
    };
    make_read_only(link, unit, events).await;
    result
}

/// A tool the head unit lacks.
fn unavailable(unit: &unit::Profile) -> String {
    format!("This tool is not available on the {}.", unit.name)
}

/// How long the display test may run, and the most it prints.
const DISPLAY_SECONDS: u64 = 300;
const DISPLAY_MAX: usize = 256 * 1024;

/* The installed launcher's display probe (NBT): each line it prints
 * is shown as it comes; its whole output is kept for Collect everything. The
 * read-only run starts the record afresh and, when it finds a usable window
 * configuration, offers the test picture; the picture adds its run and asks
 * what was seen once it made a window. */
async fn run_display_test(
    link: &Link,
    unit: &'static unit::Profile,
    picture: bool,
    display: &mut DisplayRecord,
    events: &mpsc::Sender<Event>,
) -> (bool, String) {
    let action = if picture {
        bench::Action::DisplayPicture
    } else {
        bench::Action::DisplayTest
    };
    let Some(command) = bench::command(&action, unit) else {
        return (false, unavailable(unit));
    };
    if !picture {
        *display = DisplayRecord::default();
    }
    display.seen = false;
    let report = display.report.get_or_insert_with(Vec::new);
    report.extend_from_slice(format!("$ {command}\n").as_bytes());
    phase(
        events,
        0,
        1,
        if picture {
            "Showing the test picture on the car screen"
        } else {
            "Running the display test on the head unit"
        },
        0,
    );
    let _ = events.send(Event::Detail(format!("Running: {command}")));
    let mut pending = Vec::new();
    let show = |line: &[u8]| {
        let text = String::from_utf8_lossy(line);
        let _ = events.send(Event::Note(format!(
            "Display test: {}",
            text.trim_end_matches('\r')
        )));
    };
    let result = execute_streaming(
        link,
        &command,
        &[],
        DISPLAY_MAX,
        DISPLAY_SECONDS,
        |_| {},
        |data| {
            pending.extend_from_slice(data);
            while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                show(&line[..end]);
            }
        },
    )
    .await;
    if !pending.is_empty() {
        show(&pending);
    }
    let output = match result {
        Ok(output) => output,
        Err(error) => {
            report.extend_from_slice(format!("----- not completed: {error} -----\n").as_bytes());
            return (false, format!("The display test did not complete: {error}"));
        }
    };
    let _ = events.send(Event::Detail(format!(
        "Display test: {}",
        output.describe()
    )));
    report.extend_from_slice(&output.stdout);
    if !report.ends_with(b"\n") {
        report.push(b'\n');
    }
    if !output.stderr.is_empty() {
        report.extend_from_slice(b"----- standard error -----\n");
        report.extend_from_slice(&output.stderr);
        if !report.ends_with(b"\n") {
            report.push(b'\n');
        }
    }
    report.extend_from_slice(format!("----- {} -----\n", output.describe_exit()).as_bytes());
    let clean = output.exit == Some(0) && output.signal.is_none() && !output.truncated;
    if picture {
        // A window was made: the user may have seen something on the screen.
        if output
            .stdout
            .split(|&b| b == b'\n')
            .any(|line| line.starts_with(b"WINDOW "))
        {
            display.seen = true;
            let _ = events.send(Event::Display(bench::DisplayNext::Seen));
        }
    } else if clean && bench::display_window_usable(&output.stdout) {
        display.picture = true;
        let _ = events.send(Event::Display(bench::DisplayNext::Picture));
    }
    match output.exit {
        Some(0) if clean => (true, bench::done(&action, 0)),
        // A launcher without the verb exits 2 and prints nothing.
        Some(2) if output.stdout.is_empty() => (
            false,
            "The NBT Manager on this head unit has no display test yet: Update it, then try again."
                .into(),
        ),
        exit => (false, bench::failure(&action, exit, &output.stderr).into()),
    }
}

/* Reads or switches the car screen setting (NBT, screen.rs): the
 * launcher prints the state that holds afterwards, sent as `CarScreen`. */
async fn run_car_screen(
    link: &Link,
    unit: &'static unit::Profile,
    request: screen::Request,
    events: &mpsc::Sender<Event>,
) -> (bool, String) {
    let action = bench::Action::CarScreen(request);
    let Some(command) = bench::command(&action, unit) else {
        return (false, unavailable(unit));
    };
    phase(events, 0, 1, "Car screen setting", 0);
    match read_car_screen(link, &command, events).await {
        Ok(state) => {
            let message = if request == screen::Request::Status {
                state.describe()
            } else {
                let _ = events.send(Event::Note(state.describe()));
                // It applies when the manager starts again: offer the restart.
                let _ = events.send(Event::RestartNeeded);
                bench::done(&action, 0)
            };
            let _ = events.send(Event::CarScreen(state));
            (true, message)
        }
        Err(error) => (false, error),
    }
}

/// Runs a car screen command: the state it reports.
async fn read_car_screen(
    link: &Link,
    command: &str,
    events: &mpsc::Sender<Event>,
) -> Result<screen::State, String> {
    let _ = events.send(Event::Detail(format!("Running: {command}")));
    let output = execute(link, command, &[], 1024, 30, |_| {})
        .await
        .map_err(|error| format!("The car screen setting was not reached: {error}"))?;
    let _ = events.send(Event::Detail(format!("Car screen: {}", output.describe())));
    match screen::parse(&output.stdout) {
        Some(state) if output.exit == Some(0) => Ok(state),
        _ => Err(screen::failure(output.exit, &output.stdout)),
    }
}

/// Runs every collect.rs section in turn; one that fails is noted in the
/// report and the others still run. The session's last display test follows
/// them on the NBT.
async fn run_collect(
    link: &Link,
    unit: &'static unit::Profile,
    display: Option<&[u8]>,
    events: &mpsc::Sender<Event>,
) -> (bool, String) {
    let sections = crate::collect::sections(unit);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut report = crate::collect::title(now);
    for (index, section) in sections.iter().enumerate() {
        phase(events, index, sections.len(), section.name, 0);
        let _ = events.send(Event::Detail(format!("Collecting: {}", section.command)));
        match execute(
            link,
            &section.command,
            &[],
            section.limit,
            section.seconds,
            |_| {},
        )
        .await
        {
            Ok(output) => crate::collect::append(
                &mut report,
                section,
                Ok(crate::collect::Output {
                    stdout: &output.stdout,
                    stderr: &output.stderr,
                    exit: output.exit,
                    truncated: output.truncated,
                }),
            ),
            Err(error) => crate::collect::append(&mut report, section, Err(error.as_str())),
        }
    }
    if bench::command(&bench::Action::DisplayTest, unit).is_some() {
        crate::collect::append_display_test(
            &mut report,
            display.unwrap_or(b"Not run this session (Test tools, Display test)."),
        );
    }
    let bytes = report.len();
    let _ = events.send(Event::Collected(report));
    (true, bench::done(&bench::Action::CollectAll, bytes))
}

async fn run_bench_command(
    link: &Link,
    unit: &'static unit::Profile,
    action: bench::Action,
    test_app: Option<TestApp>,
    events: &mpsc::Sender<Event>,
) -> (bool, String) {
    let (command, inputs): (Option<String>, Vec<&[u8]>) = match (&action, &test_app) {
        // The bundled test application is an NBT EVO program.
        (bench::Action::ProvisionTestApp, _) if unit != &unit::EVO => {
            return (false, unavailable(unit));
        }
        (bench::Action::ProvisionTestApp, Some(app)) => (
            bench::provision(
                &app.compatibility,
                app.key.len(),
                app.package.len(),
                &app.sha256,
            ),
            vec![app.key, app.package],
        ),
        (bench::Action::ProvisionTestApp, None) => {
            return (
                false,
                "This installer has no embedded test application.".into(),
            );
        }
        (bench::Action::WriteConfig(text), _) if !bench::valid_config(text) => {
            return (false, "The controller configuration must start with NBTCTL1 and contain only plain text lines (at most 1024 bytes).".into());
        }
        (bench::Action::WriteConfig(text), _) => {
            (bench::command(&action, unit), vec![text.as_bytes()])
        }
        _ => (bench::command(&action, unit), Vec::new()),
    };
    let Some(command) = command else {
        return (
            false,
            if matches!(action, bench::Action::TryShim | bench::Action::Shim(_)) {
                unavailable(unit)
            } else {
                "Invalid request.".into()
            },
        );
    };
    let limit = match action {
        bench::Action::FetchLog => bench::LOG_MAX,
        bench::Action::FetchSystemLog => bench::SYSTEM_LOG_MAX,
        bench::Action::RestartIdrive
        | bench::Action::RestartHmiOnly
        | bench::Action::TryShim
        | bench::Action::Shim(_) => 4096,
        _ => 64,
    };
    let total: usize = inputs.iter().map(|input| input.len()).sum();
    let label = if total > 0 {
        "Sending to the head unit"
    } else {
        "Running on the head unit"
    };
    phase(events, 0, 1, label, total);
    let _ = events.send(Event::Detail(format!("Running: {command}")));
    // The iDrive restart takes SSH down with it before its exit status gets
    // back (every car log waited out the limit): once the command was sent,
    // no answer or a dropped connection means it is under way. A refusal
    // (exit status) comes at once, so a few seconds are enough to wait.
    let restart = action == bench::Action::RestartIdrive;
    let seconds = if restart { RESTART_ANSWER_SECONDS } else { 300 };
    let output = match execute(link, &command, &inputs, limit, seconds, |done| {
        let _ = events.send(Event::Progress {
            sent: done.min(total),
            total,
        });
    })
    .await
    {
        Ok(output) => output,
        Err(error) if restart && !not_sent(&error) => {
            let _ = events.send(Event::Detail(format!(
                "No answer from the restart: {error}"
            )));
            return (true, bench::done(&action, 0));
        }
        Err(error)
            if matches!(
                action,
                bench::Action::RestartHmiOnly | bench::Action::TryShim
            ) =>
        {
            return (
                false,
                format!(
                    "The connection dropped while iDrive restarted ({error}): the head unit probably reset itself."
                ),
            );
        }
        Err(error) => return (false, format!("The command did not complete: {error}")),
    };
    if let Some(marker) = bench::marker(&action) {
        // The launcher's progress lines, then success only with its final OK.
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let _ = events.send(Event::Detail(line.to_string()));
        }
        if output.exit != Some(0) || !output.stdout.windows(marker.len()).any(|w| w == marker) {
            return (
                false,
                bench::failure(&action, output.exit, &output.stderr).into(),
            );
        }
        return (true, bench::done(&action, 0));
    }
    // The EntryNav2 closes the channel at once, with no exit status: under way too.
    if output.exit != Some(0) && !(restart && output.exit.is_none()) {
        return (
            false,
            format!(
                "{} ({})",
                bench::failure(&action, output.exit, &output.stderr),
                output.describe()
            ),
        );
    }
    if action == bench::Action::FetchLog || action == bench::Action::FetchSystemLog {
        let system = action == bench::Action::FetchSystemLog;
        if output.truncated {
            return (
                false,
                format!(
                    "The {} log is larger than the installer accepts.",
                    if system { "system" } else { "debug" }
                ),
            );
        }
        let bytes = output.stdout.len();
        let _ = events.send(Event::LogFetched {
            system,
            data: output.stdout,
        });
        return (true, bench::done(&action, bytes));
    }
    if action == bench::Action::RestartIdrive {
        let _ = events.send(Event::Detail(output.describe()));
    } else if !output.succeeded(bench::expected(&action)) {
        return (
            false,
            format!(
                "The head unit gave an unexpected answer: {}",
                output.describe()
            ),
        );
    }
    (true, bench::done(&action, 0))
}

struct Handler {
    events: mpsc::Sender<Event>,
}

impl client::Handler for Handler {
    type Error = russh::Error;

    /* Every host key is accepted, by the user's decision: the installer only
     * talks to a head unit on a direct ENET cable, and asking about a key
     * nobody can check beforehand only got in the way. The fingerprint is
     * still logged. */
    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = key.public_key().fingerprint(HashAlg::Sha256);
        let _ = self.events.send(Event::Detail(format!(
            "Host key {} {fingerprint} accepted without verification.",
            key.public_key().algorithm()
        )));
        Ok(true)
    }
}

pub fn start(
    settings: Settings,
    events: mpsc::Sender<Event>,
) -> async_mpsc::UnboundedSender<Command> {
    start_mode::<false>(settings, events)
}

pub fn start_actions(
    settings: Settings,
    events: mpsc::Sender<Event>,
) -> async_mpsc::UnboundedSender<Command> {
    start_mode::<true>(settings, events)
}

fn start_mode<const ACTIONS: bool>(
    settings: Settings,
    events: mpsc::Sender<Event>,
) -> async_mpsc::UnboundedSender<Command> {
    let (commands, receive) = async_mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let result = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(run::<ACTIONS>(settings, events.clone(), receive)),
            Err(_) => "Could not start the SSH worker.",
        };
        let _ = events.send(Event::Finished(result));
    });
    commands
}

fn ssh_config() -> Arc<client::Config> {
    // The NBT-EVO runs an old sshd: AAD's documented command needs
    // `ssh -o HostKeyAlgorithms=+ssh-rsa -m hmac-sha1`, so it predates
    // rsa-sha2 signatures and hmac-sha2 (OpenSSH < 5.9) and has no
    // curve25519/ECDH key exchange. russh already accepts `ssh-rsa` host keys;
    // HMAC-SHA1 and the legacy key exchanges and ciphers are appended after
    // the modern ones, so they are only used when nothing better is offered.
    let mut macs = Preferred::default().mac.to_vec();
    macs.push(mac::HMAC_SHA1);
    let mut keys = Preferred::default().key.to_vec();
    keys.push(russh::keys::Algorithm::Dsa);
    let mut kex = Preferred::default().kex.to_vec();
    kex.extend([
        russh::kex::DH_GEX_SHA1,
        russh::kex::DH_G14_SHA1,
        russh::kex::DH_G1_SHA1,
    ]);
    let mut ciphers = Preferred::default().cipher.to_vec();
    ciphers.extend([russh::cipher::AES_128_CBC, russh::cipher::AES_256_CBC]);
    Arc::new(client::Config {
        preferred: Preferred {
            kex: Cow::Owned(kex),
            key: Cow::Owned(keys),
            cipher: Cow::Owned(ciphers),
            mac: Cow::Owned(macs),
            ..Preferred::default()
        },
        // Group exchange is the only key exchange such a server shares with
        // a modern client, and an sshd that old without large moduli answers
        // with the 2048-bit group 14. russh requires 3072 bits by default,
        // which matches the car's "SSH connection or host verification
        // failed" (inferred from the documented flags, not yet observed);
        // OpenSSH's client, which works on the car, accepts 2048 bits.
        gex: client::GexParams::new(2048, 3072, 8192).expect("valid group exchange sizes"),
        ..Default::default()
    })
}

async fn run<const ACTIONS: bool>(
    mut settings: Settings,
    events: mpsc::Sender<Event>,
    mut commands: async_mpsc::UnboundedReceiver<Command>,
) -> &'static str {
    let config = ssh_config();
    let phase = |index: usize, count: usize, label: &str| {
        let _ = events.send(Event::Phase {
            index,
            count,
            label: label.into(),
            bytes: 0,
        });
    };
    // Connecting takes three steps, six when SSH has to be enabled first.
    let (mut base, mut count) = (0, 3);
    let _ = events.send(Event::Message("Connecting over SSH…"));
    phase(base, count, "Opening the SSH connection");
    let direct = reachable(&settings.host);
    let tcp = if direct {
        let attempt = async {
            match connect_tcp(&settings.host, settings.port).await {
                Some(stream) => Some(stream),
                None => connect_other_unit(&mut settings, &events).await,
            }
        };
        tokio::select! {
            result = attempt => result,
            _ = commands.recv() => return "Connection cancelled.",
        }
    } else {
        let _ = events.send(Event::Detail(format!(
            "No 169.254 address here, so {} cannot be reached; searching instead",
            settings.host
        )));
        None
    };
    // The head unit may hold another address, on the car's own network, with
    // SSH already enabled there: look before concluding SSH is off.
    let (found, discovered_gateways) = match tcp {
        Some(stream) => (Some(Found::Direct(stream)), Vec::new()),
        None => {
            let known = settings.gateway.into_iter().collect();
            let (hosts, gateways) = tokio::select! {
                result = find_elsewhere(&settings, &events, known, Duration::ZERO) => result,
                _ = commands.recv() => return "Connection cancelled.",
            };
            let found = (!hosts.is_empty()).then_some(Found::Discovered(hosts));
            (found, gateways)
        }
    };
    let found = match found {
        Some(found) => found,
        // Refused, unreachable or timed out: SSH is probably not enabled yet,
        // unless this computer has no address on the head unit's network.
        // (Failures after the TCP connection opens, such as a wrong password or
        // a changed host key, mean SSH is on and never offer activation.)
        None => {
            // Behind a diagnostic Wi-Fi adapter nothing reaches the head unit:
            // say so now rather than enable SSH and search in vain.
            if !direct {
                let relay = tokio::select! {
                    relay = sweep::diagnostic_relay(&discovered_gateways) => relay,
                    _ = commands.recv() => return "Connection cancelled.",
                };
                if let Some(ip) = relay {
                    let _ = events.send(Event::Note(format!(
                        "The vehicle gateway at {ip} is the Wi-Fi adapter itself, a diagnostic \
                         adapter (MHD's): it relays the gateway's diagnostic port only, never the \
                         head unit, so SSH cannot work through it, enabled or not. Use the ENET \
                         cable."
                    )));
                    return DIAGNOSTIC_ADAPTER;
                }
            }
            if let Some(needs) = settings.unit.ssh_unlock {
                let _ = events.send(Event::Note(needs.into()));
                if let Some(text) = unreachable_address(&settings.host) {
                    let _ = events.send(Event::Note(text));
                }
                return SSH_LOCKED;
            }
            let method = if settings.unit == &unit::ORIGINAL_NBT {
                ActivationMethod::OriginalNbt
            } else {
                ActivationMethod::Service
            };
            let hint = activation_hint(method, &settings.host);
            if let Some(text) = &hint {
                let _ = events.send(Event::Note(text.clone()));
            }
            let (send, receive) = oneshot::channel();
            if events
                .send(Event::ConfirmActivation {
                    host: format!("{}:{}", settings.host, settings.port),
                    hint,
                    method,
                    respond: send,
                })
                .is_err()
            {
                return "Connection cancelled.";
            }
            let approved = tokio::select! {
                result = receive => result.unwrap_or(false),
                _ = commands.recv() => return "Connection cancelled.",
            };
            if !approved {
                return "SSH did not answer; enabling it was declined.";
            }
            // Enabling SSH takes three more steps after the connect attempt:
            // prepare the head unit's diagnostic service or gateway, enable
            // SSH, then open the SSH connection.
            (base, count) = (3, 6);
            if method == ActivationMethod::OriginalNbt {
                phase(1, count, "Finding the head unit's diagnostic service");
                let mut gateways = discovered_gateways.clone();
                if let Some(gateway) = settings.gateway
                    && !gateways.contains(&gateway)
                {
                    gateways.push(gateway);
                }
                let target = tokio::select! {
                    result = original_ssh::find_target(&settings.host, &gateways) => result,
                    _ = commands.recv() => return "Connection cancelled.",
                };
                let target = match target {
                    Ok(target) => target,
                    Err(error) => {
                        let _ = events.send(Event::Note(error));
                        return "Enabling SSH failed.";
                    }
                };
                let _ = events.send(Event::Detail(format!(
                    "NBT diagnostic service at {}:{}.",
                    target.ip,
                    original_ssh::DIAG_PORT
                )));
                let result = if target.ssh_open {
                    let _ = events.send(Event::Note(format!(
                        "SSH already answers at {}; connecting…",
                        target.ip
                    )));
                    Ok(())
                } else {
                    phase(2, count, "Enabling SSH on the NBT");
                    let _ = events.send(Event::Note(format!(
                        "Enabling SSH on the NBT through its diagnostic service at {}…",
                        target.ip
                    )));
                    tokio::select! {
                        result = original_ssh::enable_ssh(target.ip) => result,
                        _ = commands.recv() => return "Connection cancelled.",
                    }
                };
                if let Err(error) = result {
                    let _ = events.send(Event::Note(format!(
                        "Enabling SSH on the NBT did not complete: {error}"
                    )));
                    return "Enabling SSH failed.";
                }
                if !target.ssh_open {
                    let _ = events.send(Event::Note(
                        "SSH enabled on the NBT; SSH, telnet and qconn stay on until the \
                         head unit restarts."
                            .into(),
                    ));
                }
                settings.host = target.ip.to_string();
                let _ = events.send(Event::Host(settings.host.clone()));
                phase(base, count, "Opening the SSH connection");
                match reconnect::after_original_enable(&settings, &events, &mut commands).await {
                    Ok(found) => found,
                    Err(error) => return error,
                }
            } else {
                // Activation talks to the vehicle gateway, found by HSFZ discovery
                // as the working BMW SSH client does; it is not the SSH address.
                // A gateway address typed under Connection settings skips the
                // search: after a Wi-Fi ENET adapter, the car can keep an address
                // the search does not reach. Reuse a gateway found seconds ago too.
                let found = if let Some(ip) = settings.gateway {
                    phase(
                        1,
                        count,
                        "Using the gateway address from Connection settings",
                    );
                    Ok(ip)
                } else if let [ip] = discovered_gateways.as_slice() {
                    phase(1, count, "Using the vehicle gateway found on the network");
                    Ok(*ip)
                } else {
                    phase(1, count, "Searching for the vehicle gateway");
                    let _ = events.send(Event::Message("Searching for the vehicle gateway…"));
                    tokio::select! {
                        result = tokio::task::spawn_blocking(activation::find_gateway) => {
                            result.unwrap_or_else(|_| Err("Gateway search failed.".into()))
                        }
                        _ = commands.recv() => return "Connection cancelled.",
                    }
                };
                let ip = match found {
                    Ok(ip) => ip,
                    Err(error) => {
                        let _ = events.send(Event::Note(error));
                        let _ = events.send(Event::Note(ACTIVATION_ORIGINAL_NBT.into()));
                        return "Enabling SSH failed.";
                    }
                };
                let _ = events.send(Event::Note(format!(
                    "Vehicle gateway {ip}; enabling SSH through {}…",
                    activation::SERVER
                )));
                phase(2, count, "Enabling SSH");
                let notes = events.clone();
                let result = tokio::select! {
                    result = activation::run(std::net::SocketAddr::from((ip, 6801)), move |text| {
                        let _ = notes.send(Event::Note(text));
                    }) => result,
                    _ = commands.recv() => return "Connection cancelled.",
                };
                phase(base, count, "Opening the SSH connection");
                let online = reconnect::after_activation(
                    result.map_err(|error| error.to_string()),
                    &mut settings,
                    &events,
                    &mut commands,
                    ip,
                    direct,
                )
                .await;
                match online {
                    Ok(found) => found,
                    Err(error) if error == "Connection cancelled." => return error,
                    Err(error) => {
                        let _ = events.send(Event::Note(format!(
                            "Online activation did not enable SSH ({error})."
                        )));
                        // The offline starter.cfg unlock is a persistent flash
                        // write that can leave a head unit unable to boot, and
                        // no pre-write diagnostic read can reliably tell a
                        // supported 007.xxx unit from a 001_05x one
                        // (evo_ssh.rs). It is therefore not offered
                        // automatically unless the `evo_offline_unlock` feature
                        // is built in.
                        #[cfg(not(feature = "evo_offline_unlock"))]
                        {
                            let _ = events.send(Event::Note(ACTIVATION_ORIGINAL_NBT.into()));
                            return error;
                        }
                        // Only offer after a failure that means the online
                        // service could not be reached or declined to help,
                        // never after the head unit itself rejected or
                        // misbehaved, and never on the phone.
                        #[cfg(feature = "evo_offline_unlock")]
                        if net::is_phone() || !offline_unlock_appropriate(error) {
                            let _ = events.send(Event::Note(ACTIVATION_ORIGINAL_NBT.into()));
                            return error;
                        }
                        #[cfg(feature = "evo_offline_unlock")]
                        let found = {
                            let (send, receive) = oneshot::channel();
                            if events
                                .send(Event::ConfirmActivation {
                                    host: format!("{}:{}", settings.host, settings.port),
                                    hint: None,
                                    method: ActivationMethod::EvoOffline,
                                    respond: send,
                                })
                                .is_err()
                            {
                                return "Connection cancelled.";
                            }
                            let approved = tokio::select! {
                                result = receive => result.unwrap_or(false),
                                _ = commands.recv() => return "Connection cancelled.",
                            };
                            if !approved {
                                let _ = events.send(Event::Note(
                                    "Offline unlock declined; SSH was not enabled.".into(),
                                ));
                                return error;
                            }
                            // The online attempt was steps 1-2; offline is step 3 of
                            // seven, followed by opening SSH, login and the probe.
                            (base, count) = (4, 7);
                            phase(3, count, "Unlocking the NBT EVO offline");
                            let _ = events.send(Event::Message("Unlocking the NBT EVO offline…"));
                            let _ = events.send(Event::Note(format!(
                            "Writing the inetd-only starter.cfg through the flash bootloader at {ip}; \
                             this is a persistent flash write and the head unit will restart."
                        )));
                            let notes = events.clone();
                            let offline = evo_ssh::enable_ssh(ip, &notes).await;
                            match offline {
                                Ok(()) => {
                                    let _ = events.send(Event::Note(
                                    "Offline unlock written: stock SSH and telnet start with the head \
                                     unit's root password (the debug package stays off). Waiting for \
                                     the head unit to restart…"
                                        .into(),
                                ));
                                    phase(base, count, "Opening the SSH connection");
                                    match reconnect::after_evo_unlock(
                                        &settings,
                                        &events,
                                        &mut commands,
                                        ip,
                                        direct,
                                    )
                                    .await
                                    {
                                        Ok(found) => found,
                                        Err(error) => {
                                            if error != "Connection cancelled." {
                                                let _ = events.send(Event::Note(error.into()));
                                            }
                                            return error;
                                        }
                                    }
                                }
                                Err(error) => {
                                    let _ = events.send(Event::Note(format!(
                                        "Offline unlock failed: {error}"
                                    )));
                                    return "Enabling SSH failed.";
                                }
                            }
                        };
                        #[cfg(feature = "evo_offline_unlock")]
                        found
                    }
                }
            }
        }
    };
    let (candidates, discovered) = match found {
        Found::Direct(stream) => (
            vec![(settings.host.clone(), settings.port, Some(stream))],
            false,
        ),
        Found::Discovered(hosts) => (
            hosts
                .into_iter()
                .map(|ip| (ip.to_string(), settings.port, None))
                .collect(),
            true,
        ),
    };
    if candidates.len() > MAX_SSH_CANDIDATES {
        let _ = events.send(Event::Detail(format!(
            "Found {} SSH hosts; checking the first {MAX_SSH_CANDIDATES}.",
            candidates.len()
        )));
    }
    let secret = Zeroizing::new(std::mem::take(&mut *settings.password));
    let connected = connect_candidates(
        candidates,
        &ConnectOptions {
            user: &settings.user,
            password: &secret,
            config,
            events: &events,
            base,
            count,
            discovered,
        },
        &mut commands,
    )
    .await;
    drop(secret);
    let (chosen_host, mut link, probe) = match connected {
        Ok(chosen) => chosen,
        Err(error) => return error,
    };
    settings.host = chosen_host.clone();
    let _ = events.send(Event::Connected);
    let target = match probe {
        Probe::HmiDirect { .. } => true,
        Probe::ViaOmap { node } => {
            link.on_omap = true;
            let verified = tokio::select! {
                result = probe_target(&link, &events) => result,
                _ = commands.recv() => {
                    disconnect_quietly(link).await;
                    return "Connection cancelled.";
                }
            };
            if matches!(verified, Probe::HmiDirect { .. }) {
                let _ = events.send(Event::Note(format!(
                    "Connected to {node} ({chosen_host}); running commands on hu-omap."
                )));
                true
            } else {
                link.on_omap = false;
                let _ = events.send(Event::Note(format!(
                    "Connected to {node} ({chosen_host}), but running commands on hu-omap over Qnet failed. Installation remains unavailable."
                )));
                false
            }
        }
        Probe::OtherQnx { node } if node == "hu-jacinto" => {
            let _ = events.send(Event::Note(format!(
                "Connected to hu-jacinto ({chosen_host}), but the HMI processor (hu-omap) is not reachable over Qnet yet. Wait a moment and try again."
            )));
            false
        }
        Probe::OtherQnx { node } => {
            if discovered {
                let _ = events.send(Event::Note(format!("Using {chosen_host} ({node}).")));
            }
            true
        }
        Probe::Unsupported => false,
    };
    let unit = if target {
        read_unit(&link, &events).await
    } else {
        None
    };
    link.unit = unit;
    let _ = events.send(Event::Message(match unit {
        Some(_) => {
            "The head unit responded. Storage and installation compatibility remain unverified."
        }
        None if target => "The head unit was not recognised. Installation remains unavailable.",
        None => "Could not verify that this is a head unit. Installation remains unavailable.",
    }));
    if let Some(unit) = unit {
        let _ = events.send(Event::Unit(unit));
    }
    let _ = events.send(Event::Target(unit.is_some()));
    if let Some(unit) = unit
        && !ACTIONS
    {
        // Installed-but-not-loaded means the head unit is not coded for apps.
        coding_check(&link, unit, &events).await;
        // Whether the manager uses the car screen (NBT), read-only.
        if let Some(command) =
            bench::command(&bench::Action::CarScreen(screen::Request::Status), unit)
        {
            match read_car_screen(&link, &command, &events).await {
                Ok(state) => {
                    let _ = events.send(Event::Note(state.describe()));
                    let _ = events.send(Event::CarScreen(state));
                }
                Err(error) => {
                    let _ = events.send(Event::Detail(error));
                }
            }
        }
        if unit == &unit::EVO {
            third_party_check(&link, &events, true).await;
        } else {
            let _ = events.send(Event::Detail(format!(
                "Other plugins are not inspected on the {}.",
                unit.name
            )));
        }
    }
    // The session's display test, for Collect everything.
    let mut display = DisplayRecord::default();
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                // Each operation checks the head unit again: `target` only
                // enables the buttons.
                Some(Command::Execute { request, reply }) => {
                    let Some(unit) = unit.filter(|_| ACTIONS) else {
                        let _ = reply.send(Err("invalid".into()));
                        continue;
                    };
                    // A release for the other unit: nothing is sent.
                    if request.platform.is_some_and(|platform| platform != unit.platform) {
                        let _ = events.send(Event::Detail(format!(
                            "Refused: the release is for {}, the head unit is {}.",
                            request.platform.unwrap_or_default(),
                            unit.platform
                        )));
                        let _ = reply.send(Err(WRONG_PLATFORM.into()));
                        continue;
                    }
                    let inputs: Vec<&[u8]> = request.inputs.iter().map(|b| b.as_ref()).collect();
                    let command = execute(&link, &request.command, &inputs, request.max_stdout, request.seconds,
                        |sent| { let _ = events.send(Event::Progress { sent, total: inputs.iter().map(|b| b.len()).sum() }); });
                    let result = tokio::select! {
                        result = command => result,
                        _ = commands.recv() => {
                            let _ = reply.send(Err("cancelled".into()));
                            break;
                        }
                    };
                    let _ = reply.send(result);
                }
                Some(Command::Install { unit: release_unit, launcher, release, key, sha256, compatibility }) if !ACTIONS => {
                    let result = match unit {
                        Some(unit) if unit == release_unit => {
                            install(&link, unit, launcher, release, key, &sha256, &compatibility, &events).await
                        }
                        Some(unit) => Err(wrong_unit(release_unit, unit)),
                        None => Err("The head unit was not recognised: nothing was sent.".into()),
                    };
                    match &result {
                        // A new plugin loads only when iDrive restarts.
                        Ok(()) => { let _ = events.send(Event::RestartNeeded); }
                        Err(error) => { let _ = events.send(Event::Note(error.clone())); }
                    }
                    let _ = events.send(Event::InstallFinished(result.is_ok()));
                }
                Some(Command::Update { unit: release_unit, launcher, release, sha256 }) if !ACTIONS => {
                    let result = match unit {
                        Some(unit) if unit == release_unit => {
                            update(&link, unit, launcher, release, &sha256, &events).await
                        }
                        Some(unit) => Err(wrong_unit(release_unit, unit)),
                        None => Err("The head unit was not recognised: nothing was sent.".into()),
                    };
                    if let Err(error) = &result {
                        let _ = events.send(Event::Note(error.clone()));
                    }
                    let _ = events.send(Event::UpdateFinished(result.is_ok()));
                }
                Some(Command::Bench { action, test_app }) if !ACTIONS => {
                    let restart = action == bench::Action::RestartIdrive;
                    let (ok, message) = match unit {
                        Some(unit) => run_bench(&link, unit, action, test_app, &mut display, &events).await,
                        None => (false, "The head unit was not recognised.".into()),
                    };
                    let _ = events.send(Event::BenchFinished { ok, message });
                    // The restart drops SSH anyway: close it now rather than
                    // wait for it to time out.
                    if restart && ok {
                        // Bounded: the head unit's end may already be gone.
                        let _ = tokio::time::timeout(
                            Duration::from_secs(1),
                            link.session.disconnect(russh::Disconnect::ByApplication, "closed", "en"),
                        )
                        .await;
                        // SSH unlocked by its owner stays on.
                        return if unit.is_some_and(|unit| unit.ssh_unlock.is_some()) {
                            "Disconnected while iDrive restarts. Once iDrive is back, press Connect."
                        } else {
                            "Disconnected while iDrive restarts, which also switches SSH off. Once iDrive is back, press Connect: the installer offers to enable SSH again."
                        };
                    }
                }
                Some(Command::Pair { method }) if !ACTIONS => {
                    let ended = match unit {
                        Some(unit) if pair::available(unit) => {
                            pairing::run(&link, method, &mut commands, &events).await
                        }
                        Some(unit) => pairing::Ended { ok: false, message: unavailable(unit), leave: false },
                        None => pairing::Ended {
                            ok: false,
                            message: "The head unit was not recognised.".into(),
                            leave: false,
                        },
                    };
                    let _ = events.send(Event::PairingFinished { ok: ended.ok, message: ended.message });
                    if ended.leave {
                        break;
                    }
                }
                // An answer or a stop that came after its pairing ended.
                Some(Command::PairAnswer { .. } | Command::PairStop) => {
                    let _ = events.send(Event::Detail("No pairing is under way.".into()));
                }
                _ => break,
            },
            _ = &mut link.session => return "SSH connection closed.",
        }
    }
    let _ = link
        .session
        .disconnect(russh::Disconnect::ByApplication, "closed", "en")
        .await;
    "Disconnected."
}

#[cfg(test)]
mod tests {
    use super::*;
    include!("ssh_js_tests.rs");
    include!("ssh_unit_tests.rs");
    use russh::{
        keys::{Algorithm, PrivateKey},
        server::{self, Server as _},
    };
    #[cfg(unix)]
    use std::time::{SystemTime, UNIX_EPOCH};
    use std::{net::SocketAddr, path::PathBuf};

    /// The simulated head unit's folders are only used on Unix hosts.
    #[cfg(unix)]
    fn set_mode(path: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    fn set_mode(_: &std::path::Path, _: u32) {}

    #[test]
    fn phone_destinations_stay_on_the_selected_network() {
        // Network policy itself is covered in net's tests; preserve command quoting here.
        assert!(
            remote_shell("echo OK", true)
                .unwrap()
                .starts_with("on -f hu-omap")
        );
        assert!(remote_shell("echo 'oops'", false).is_none());
    }

    #[test]
    fn a_plugin_off_after_crashes_is_explained() {
        let paused = crash_note("paused-after-crashes").unwrap();
        assert!(paused.contains("next start of the head unit"));
        let off = crash_note("off-after-crashes").unwrap();
        assert!(off.contains("switched itself off") && off.contains("switches it on again"));
        for other in ["loaded", "not-coded", "pending-restart", "no-idrive", ""] {
            assert!(crash_note(other).is_none(), "{other}");
        }
    }

    #[test]
    fn known_errors_are_read_past_the_login_profile() {
        let car = b"/bin/sh: /etc/profile[28]: bind: cannot bind, not a tty\napplication already provisioned\n";
        assert!(
            known_error(car, None)
                .unwrap()
                .starts_with("This application is already installed.")
        );
        let car = b"/bin/sh: /etc/profile[28]: bind: cannot bind, not a tty\nconflicting manager setup files\n";
        assert!(
            known_error(car, None)
                .unwrap()
                .contains("use Update instead")
        );
        assert!(
            known_error(b"HMI layout: owner\n", None)
                .unwrap()
                .contains("plugin folder: owner.")
        );
        assert!(
            known_error(
                b"HMI layout: Plugins writable by other users (mode 0777, gid 0)\n",
                None
            )
            .unwrap()
            .contains("Plugins writable by other users (mode 0777, gid 0).")
        );
        let unsafe_dir =
            known_error(b"/bin/sh: /etc/profile[28]: bind: cannot bind, not a tty\nunsafe HMI plugin directory\n", None)
                .unwrap();
        assert!(
            unsafe_dir.contains("/opt/hmi/ID5/data/ro/Plugins")
                && unsafe_dir.contains("Collect everything"),
            "{unsafe_dir}"
        );
        let car = b"/bin/sh: /etc/profile[28]: bind: cannot bind, not a tty\nmanager operation is in progress\n";
        assert!(
            known_error(car, None)
                .unwrap()
                .contains("Close it and try again")
        );
        let car = b"/bin/sh: /etc/profile[28]: bind: cannot bind, not a tty\nmanager update awaiting confirmation\n";
        assert!(
            known_error(car, None)
                .unwrap()
                .contains("keep it open for 10 seconds")
        );
        let car = b"/bin/sh: /etc/profile[28]: bind: cannot bind, not a tty\nmanager release sequence rejected\n";
        assert!(
            known_error(car, None)
                .unwrap()
                .contains("already at this version or newer")
        );
        assert!(known_error(b"something else\n", None).is_none());
    }
    #[cfg(unix)]
    fn group_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).unwrap().gid()
    }
    #[cfg(not(unix))]
    fn group_of(_: &std::path::Path) -> u32 {
        0
    }

    #[derive(Clone)]
    struct NativeTarget {
        executable: PathBuf,
        root: PathBuf,
        hmi: PathBuf,
        launcher: Vec<u8>,
    }

    /// Runs the real remote commands with /bin/sh, the head unit's paths mapped
    /// to temporary directories and the launcher to launcher-host.
    #[derive(Clone)]
    struct ShellTarget {
        root: PathBuf,
        plugins: PathBuf,
        launcher: Option<PathBuf>,
        /// A stand-in for iDrive's coding shell; without one there is none.
        coding: Option<PathBuf>,
    }

    #[derive(Clone, Copy)]
    enum ServerRole {
        Omap,
        Jacinto { omap_reachable: bool },
        OtherQnx(&'static str),
    }

    #[derive(Clone)]
    struct TestServer {
        response: u8,
        role: ServerRole,
        upload: Option<(String, Vec<u8>)>,
        install_path: Option<String>,
        native: Option<NativeTarget>,
        shell: Option<ShellTarget>,
        /// Answer group exchange with the 2048-bit group 14 whatever the
        /// client asks, as an old sshd without large moduli does.
        legacy_gex: bool,
        /// The remount command ran.
        remounted: bool,
        /// The car screen was turned off (NBT, 13).
        screen_off: bool,
        /// The pairing under way takes its answer or stop here.
        pairing: Option<async_mpsc::UnboundedSender<&'static str>>,
    }

    impl server::Server for TestServer {
        type Handler = Self;
        fn new_client(&mut self, _: Option<SocketAddr>) -> Self {
            self.clone()
        }
    }

    impl server::Handler for TestServer {
        type Error = russh::Error;
        async fn lookup_dh_gex_group(
            &mut self,
            gex_params: &russh::client::GexParams,
        ) -> Result<Option<russh::kex::dh::groups::DhGroup>, Self::Error> {
            if self.legacy_gex {
                return Ok(Some(russh::kex::dh::groups::DH_GROUP14));
            }
            // Otherwise the group closest to the client's preferred size, as
            // russh's own default does.
            use russh::kex::dh::groups::{
                DH_GROUP14, DH_GROUP15, DH_GROUP16, DH_GROUP17, DH_GROUP18,
            };
            Ok([DH_GROUP14, DH_GROUP15, DH_GROUP16, DH_GROUP17, DH_GROUP18]
                .into_iter()
                .filter(|group| {
                    group.bit_size() >= gex_params.min_group_size()
                        && group.bit_size() <= gex_params.max_group_size()
                })
                .min_by_key(|group| group.bit_size().abs_diff(gex_params.preferred_group_size())))
        }
        async fn channel_open_session(
            &mut self,
            _channel: russh::Channel<server::Msg>,
            reply: server::ChannelOpenHandle,
            _session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            Ok(())
        }
        async fn exec_request(
            &mut self,
            channel: russh::ChannelId,
            command: &[u8],
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            let (via_omap, command) = if let Some(rest) = command.strip_prefix(b"on -f hu-omap ") {
                (true, rest)
            } else {
                (false, command)
            };
            let command = command
                .strip_prefix(b"/bin/sh -l -c '")
                .and_then(|command| command.strip_suffix(b"'"))
                .expect("every command runs in a login shell");
            if via_omap {
                match self.role {
                    ServerRole::Jacinto {
                        omap_reachable: true,
                    } => {}
                    ServerRole::Jacinto {
                        omap_reachable: false,
                    } => {
                        session.channel_success(channel)?;
                        session.extended_data(
                            channel,
                            1,
                            b"on: No such file or directory (hu-omap)\n".to_vec(),
                        )?;
                        session.exit_status_request(channel, 1)?;
                        session.eof(channel)?;
                        session.close(channel)?;
                        return Ok(());
                    }
                    ServerRole::Omap | ServerRole::OtherQnx(_) => {
                        panic!("unexpected `on -f hu-omap` on non-Jacinto mock server");
                    }
                }
            }
            if command == TARGET_PROBE.as_bytes() {
                session.channel_success(channel)?;
                if via_omap {
                    session.data(channel, b"QNX\nhu-omap\ndirect\n".to_vec())?;
                    session.exit_status_request(channel, 0)?;
                } else {
                    match self.role {
                        ServerRole::Omap => {
                            let output: Vec<u8> = match self.response {
                                1 => b"Linux\nmyhost\nother\n".to_vec(),
                                2 => vec![b'X'; TARGET_PROBE_MAX + 4],
                                _ => b"QNX\nhu-omap\ndirect\n".to_vec(),
                            };
                            session.data(channel, output)?;
                            session.exit_status_request(
                                channel,
                                if self.response == 3 { 1 } else { 0 },
                            )?;
                        }
                        ServerRole::Jacinto { omap_reachable } => {
                            let output = if omap_reachable {
                                b"QNX\nhu-jacinto\nhu-omap\n".to_vec()
                            } else {
                                b"QNX\nhu-jacinto\nother\n".to_vec()
                            };
                            session.data(channel, output)?;
                            session.exit_status_request(channel, 0)?;
                        }
                        ServerRole::OtherQnx(name) => {
                            session.data(channel, format!("QNX\n{name}\nother\n").into_bytes())?;
                            session.exit_status_request(channel, 0)?;
                        }
                    }
                }
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            // The head unit's processor and build (unit.rs); response 13 is
            // an NBT.
            if command == unit::COMMAND.as_bytes() {
                session.channel_success(channel)?;
                session.data(
                    channel,
                    if self.response == 13 {
                        b"x86\nNBT_I13072A\r\n\nnbt-unit-end\n".to_vec()
                    } else {
                        b"armle\nNBTevo_Y21432J\r\n\nwifi-direct\nnbt-unit-end\n".to_vec()
                    },
                )?;
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            if !via_omap && matches!(self.role, ServerRole::Jacinto { .. }) {
                session.channel_success(channel)?;
                session.extended_data(
                    channel,
                    1,
                    b"mkdir: /tmp/nbt-manager-x: Function not implemented\n".to_vec(),
                )?;
                session.exit_status_request(channel, 1)?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            // The remount makes the simulated plugin folder writable, as the
            // car's makes /fs/sda0 writable; response 11 refuses it.
            // The read-only remount restores the boot state; response 12
            // refuses it.
            if command == bench::remount_read_only(&unit::EVO).unwrap().as_bytes() {
                session.channel_success(channel)?;
                if self.response == 12 {
                    session.extended_data(channel, 1, b"mount: Resource busy\n".to_vec())?;
                    session.exit_status_request(channel, 1)?;
                } else {
                    if let Some(shell) = &self.shell {
                        set_mode(&shell.plugins, 0o555);
                    }
                    if let Some(native) = &self.native {
                        set_mode(&native.hmi, 0o555);
                    }
                    session.data(channel, b"OK\n".to_vec())?;
                    session.exit_status_request(channel, 0)?;
                }
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            if command == bench::remount(&unit::EVO).unwrap().as_bytes() {
                session.channel_success(channel)?;
                if self.response == 11 {
                    session.extended_data(channel, 1, b"mount: Permission denied\n".to_vec())?;
                    session.exit_status_request(channel, 1)?;
                } else {
                    if let Some(shell) = &self.shell {
                        set_mode(&shell.plugins, 0o755);
                    }
                    if let Some(native) = &self.native {
                        set_mode(&native.hmi, 0o775);
                    }
                    self.remounted = true;
                    session.data(channel, b"OK\n".to_vec())?;
                    session.exit_status_request(channel, 0)?;
                }
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            // Only a shell target runs the coding commands; elsewhere the
            // head unit refuses them, as one without a coding shell would fail.
            if self.shell.is_none()
                && (command.windows(13).any(|part| part == b"sysetshellevo")
                    || command
                        .windows(coding::BACKUP_DIR.len())
                        .any(|part| part == coding::BACKUP_DIR.as_bytes())
                    || command == third_party::INSPECT_COMMAND.as_bytes())
            {
                session.channel_failure(channel)?;
                return Ok(());
            }
            // NBT_M15392A (#4): SSH works but /tmp cannot create directories.
            if self.response == 13 && command.windows(11).any(|w| w == b"mkdir /tmp/") {
                session.channel_success(channel)?;
                session.extended_data(
                    channel,
                    1,
                    b"mkdir: /tmp/nbt-manager-x: Function not implemented\n".to_vec(),
                )?;
                session.exit_status_request(channel, 1)?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            // The launcher's car screen switch (NBT, 13).
            if self.response == 13
                && command.windows(10).any(|part| part == b"--display-")
                && !command.windows(15).any(|part| part == b"--display-probe")
            {
                use crate::screen::{Request, command as screen};
                let request = [Request::Status, Request::On, Request::Off, Request::Retry]
                    .into_iter()
                    .find(|request| screen(*request).as_bytes() == command)
                    .expect("a car screen command");
                match request {
                    Request::On => self.screen_off = false,
                    Request::Off => self.screen_off = true,
                    Request::Status | Request::Retry => {}
                }
                session.channel_success(channel)?;
                session.data(
                    channel,
                    if self.screen_off {
                        b"DISPLAY off\n".to_vec()
                    } else {
                        b"DISPLAY on\n".to_vec()
                    },
                )?;
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            // The launcher's pairing (NBT, 13): Wi-Fi shows its code
            // and a phone's request, then ends as the answer or the stop
            // (`stop`) says; USB finds its cable busy.
            if self.response == 13 && command.windows(13).any(|part| part == b"--pair-phone ") {
                let wifi =
                    command == pair::start_command(pair::Method::Wifi, pair::SECONDS).as_bytes();
                assert!(
                    wifi || command
                        == pair::start_command(pair::Method::Usb, pair::SECONDS).as_bytes()
                );
                session.channel_success(channel)?;
                if !wifi {
                    session.data(channel, b"PAIR_PID 4711\nPAIR_PHONE 1 method=usb timeout=120\nRESULT BUSY usb-busy\n".to_vec())?;
                    session.exit_status_request(channel, 3)?;
                    session.eof(channel)?;
                    session.close(channel)?;
                    return Ok(());
                }
                session.data(
                    channel,
                    b"PAIR_PID 4711\nPAIR_PHONE 1 method=wifi timeout=120\nLISTENING 192.168.2.1:7333\nQR WIFI:T:WPA;S:NBT car;P:car-secret-key;;\nWAITING 120\nPROPOSAL 9f00 123456 Pixel 8\n".to_vec(),
                )?;
                let (send, mut receive) = async_mpsc::unbounded_channel();
                self.pairing = Some(send);
                let handle = session.handle();
                tokio::spawn(async move {
                    let (line, exit): (&[u8], u32) = match receive.recv().await {
                        Some("9f00 yes") => (b"RESULT PAIRED Pixel 8\n", 0),
                        Some("9f00 no") => (b"RESULT REFUSED declined\n", 1),
                        _ => (b"RESULT STOPPED\n", 1),
                    };
                    let _ = handle.data(channel, line.to_vec()).await;
                    let _ = handle.exit_status_request(channel, exit).await;
                    let _ = handle.eof(channel).await;
                    let _ = handle.close(channel).await;
                });
                return Ok(());
            }
            if self.response == 13
                && (command
                    .windows(20)
                    .any(|part| part == b"--pair-phone-answer ")
                    || command == pair::stop_command(4711).as_bytes())
            {
                let said = [("9f00", true, "9f00 yes"), ("9f00", false, "9f00 no")]
                    .into_iter()
                    .find(|(id, yes, _)| {
                        pair::answer_command(id, *yes).unwrap().as_bytes() == command
                    })
                    .map_or("stop", |(_, _, said)| said);
                let delivered = self
                    .pairing
                    .take()
                    .is_some_and(|pairing| pairing.send(said).is_ok());
                session.channel_success(channel)?;
                session.data(
                    channel,
                    match (delivered, said) {
                        (true, "stop") => b"OK\n".to_vec(),
                        (true, _) => pair::ANSWERED.to_vec(),
                        (false, _) => b"RESULT FAILED No such file or directory\n".to_vec(),
                    },
                )?;
                session.exit_status_request(channel, if delivered { 0 } else { 1 })?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            // Collect everything's read-only sections (NBT, 13): no output.
            if self.response == 13
                && crate::collect::sections(&unit::ORIGINAL_NBT)
                    .iter()
                    .any(|section| section.command.as_bytes() == command)
            {
                session.channel_success(channel)?;
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            // The installed launcher's display probe (NBT, 13).
            if command.windows(15).any(|part| part == b"--display-probe") {
                let picture =
                    bench::command(&bench::Action::DisplayPicture, &unit::ORIGINAL_NBT).unwrap();
                let lines: &[u8] = if command == picture.as_bytes() {
                    b"DISPLAY_PROBE 1 window=1 show=1 id=4752 gradient=5 timeout=10\nWINDOW 4752 config=3 size=1280x480 surface=1280x480\nRESULT OK\n"
                } else {
                    assert_eq!(
                        command,
                        bench::command(&bench::Action::DisplayTest, &unit::ORIGINAL_NBT)
                            .unwrap()
                            .as_bytes()
                    );
                    b"\nCONFIGS 4 window=2 lock=2\nRESULT OK\n"
                };
                session.channel_success(channel)?;
                if command != picture.as_bytes() {
                    session.data(
                        channel,
                        b"DISPLAY_PROBE 1 window=0 show=0 id=4752 gradient=0 timeout=10\r\nKD init 0"
                            .to_vec(),
                    )?;
                }
                session.data(channel, lines.to_vec())?;
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            let tighten = |unit| command == bench::tighten_plugins(unit).as_bytes();
            if self.shell.is_none()
                && (tighten(&unit::EVO)
                    || (self.response == 13 && tighten(&unit::ORIGINAL_NBT))
                    || command == bench::TIGHTEN_VAR_OPT.as_bytes())
            {
                session.channel_success(channel)?;
                if let Some(native) = &self.native {
                    let target = if command == bench::tighten_plugins(&unit::EVO).as_bytes() {
                        Some(native.hmi.join("Plugins"))
                    } else {
                        native.root.parent().map(std::path::Path::to_path_buf)
                    };
                    if let Some(target) = target
                        && std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_dir())
                    {
                        set_mode(&target, 0o755);
                    }
                }
                session.data(channel, b"OK\n".to_vec())?;
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            if self.shell.is_some() {
                self.upload = Some((String::from_utf8_lossy(command).into_owned(), Vec::new()));
                session.channel_success(channel)?;
                return Ok(());
            }
            if self.response >= 4
                && (!command.starts_with(b"/")
                    || ((command.starts_with(b"/tmp/nbt-manager-")
                        || command.starts_with(b"/var/opt/nbt-manager-stage-"))
                        && (command
                            .windows(19)
                            .any(|part| part == b"--bootstrap-manager")
                            || command.windows(14).any(|part| part == b"--stage-update")
                            || command.ends_with(b"--refresh-setup"))))
            {
                if self.response == 8 {
                    session.channel_success(channel)?;
                    session.eof(channel)?;
                    session.close(channel)?;
                    return Ok(());
                }
                // The staging command fails at once, without reading its input.
                if self.response == 10 && command.windows(9).any(|part| part == b"umask 077") {
                    session.channel_success(channel)?;
                    session.extended_data(
                        channel,
                        1,
                        b"mkdir: /tmp/nbt-manager-x: Read-only file system\n".to_vec(),
                    )?;
                    session.exit_status_request(channel, 1)?;
                    session.eof(channel)?;
                    session.close(channel)?;
                    return Ok(());
                }
                self.upload = Some((String::from_utf8_lossy(command).into_owned(), Vec::new()));
                session.channel_success(channel)?;
                return Ok(());
            }
            session.channel_failure(channel)?;
            Ok(())
        }
        async fn data(
            &mut self,
            _channel: russh::ChannelId,
            data: &[u8],
            _session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            if let Some((_, bytes)) = &mut self.upload {
                bytes.extend_from_slice(data);
            }
            Ok(())
        }
        async fn channel_eof(
            &mut self,
            channel: russh::ChannelId,
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            if let Some((command, bytes)) = self.upload.take() {
                if let Some(shell) = &self.shell {
                    use std::process::{Command, Stdio};
                    let mut script = command.clone();
                    if let Some(launcher) = &shell.launcher {
                        script = script.replace(bench::LAUNCHER, launcher.to_str().unwrap());
                    }
                    let hmi_root = shell.plugins.parent().unwrap();
                    // Before ROOT, which is a prefix of the backup folder.
                    script = script
                        .replace(
                            coding::BACKUP_DIR,
                            shell.root.with_extension("coding").to_str().unwrap(),
                        )
                        .replace(
                            coding::SHELL,
                            shell
                                .coding
                                .as_deref()
                                .unwrap_or(std::path::Path::new("/nonexistent/sysetshellevo"))
                                .to_str()
                                .unwrap(),
                        );
                    script = script
                        .replace(&unit::EVO.plugins(), shell.plugins.to_str().unwrap())
                        .replace(
                            third_party::VAR_PLUGINS,
                            shell.root.with_extension("var-plugins").to_str().unwrap(),
                        )
                        .replace(
                            third_party::VAR_AA,
                            shell.root.with_extension("var-aa").to_str().unwrap(),
                        )
                        .replace(
                            third_party::OPT_AA,
                            shell.root.with_extension("opt-aa").to_str().unwrap(),
                        )
                        .replace(
                            third_party::VAR_NBTAPP,
                            shell.root.with_extension("var-nbtapp").to_str().unwrap(),
                        )
                        .replace(
                            &bench::capture(&unit::EVO).unwrap(),
                            hmi_root.join("NbtCapture").to_str().unwrap(),
                        )
                        .replace(bench::ROOT, shell.root.to_str().unwrap())
                        .replace(
                            bench::VAR_OPT,
                            shell.root.parent().unwrap().to_str().unwrap(),
                        );
                    let child = Command::new("/bin/sh")
                        .arg("-c")
                        .arg(script)
                        .env("NBT_TEST_MANAGER_ROOT", &shell.root)
                        .env("NBT_TEST_HMI_ROOT", hmi_root)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .unwrap();
                    let output = finish_child(child, &bytes);
                    if !output.stdout.is_empty() {
                        session.data(channel, output.stdout)?;
                    }
                    if !output.stderr.is_empty() {
                        session.extended_data(channel, 1, output.stderr)?;
                    }
                    session
                        .exit_status_request(channel, output.status.code().unwrap_or(1) as u32)?;
                    session.eof(channel)?;
                    session.close(channel)?;
                    return Ok(());
                }
                if command.contains("--stage-update")
                    && let Some(native) = &self.native
                {
                    let path = self.install_path.as_ref().unwrap();
                    assert!(command.starts_with(&format!("{path}/launcher --stage-update ")));
                    let output = run_native(native, &command, &bytes);
                    send_output(session, channel, output)?;
                } else if command.contains("--stage-update") {
                    // Staged by the launcher just uploaded, never the installed one.
                    let path = self.install_path.as_ref().unwrap();
                    assert_eq!(
                        command,
                        format!(
                            "{path}/launcher --stage-update {} {}",
                            bytes.len(),
                            crate::release::hash_hex(&bytes)
                        )
                    );
                    session.data(
                        channel,
                        if self.response == 4 || self.response >= 13 {
                            b"PENDING\n".to_vec()
                        } else {
                            b"BAD\n".to_vec()
                        },
                    )?;
                    session.exit_status_request(channel, 0)?;
                } else if command.contains("mkdir /tmp/nbt-manager-")
                    || command.contains("mkdir /var/opt/nbt-manager-stage-")
                {
                    let path = command
                        .split("mkdir ")
                        .nth(1)
                        .unwrap()
                        .split(" &&")
                        .next()
                        .unwrap();
                    let prefix = if self.response == 13 {
                        "/var/opt/nbt-manager-stage-"
                    } else {
                        "/tmp/nbt-manager-"
                    };
                    let nonce = path.strip_prefix(prefix).unwrap();
                    assert!(nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()));
                    // The NBT (13) has nothing to remount.
                    assert!(
                        self.remounted != (self.response == 13),
                        "uploaded before the remount, or remounted on the NBT"
                    );
                    if command.ends_with("&& echo CREATED") {
                        assert!(bytes.is_empty());
                        self.install_path = Some(path.to_owned());
                        session.data(channel, b"CREATED\n".to_vec())?;
                        session.exit_status_request(channel, 0)?;
                        session.eof(channel)?;
                        session.close(channel)?;
                        return Ok(());
                    }
                    if let Some(native) = &self.native {
                        assert_eq!(bytes, native.launcher);
                    } else {
                        assert_eq!(bytes, b"test-launcher");
                    }
                    self.install_path = Some(path.to_owned());
                    session.data(channel, b"READY\n".to_vec())?;
                    session.exit_status_request(channel, 0)?;
                } else if command.starts_with("cat > /") {
                    let path = self.install_path.as_ref().unwrap();
                    assert_eq!(
                        command,
                        format!("cat > {path}/launcher && chmod 700 {path}/launcher && echo READY")
                    );
                    if bytes == b"failed-upload" {
                        session.exit_status_request(channel, 1)?;
                    } else {
                        assert_eq!(bytes, b"test-launcher");
                        session.data(channel, b"READY\n".to_vec())?;
                        session.exit_status_request(channel, 0)?;
                    }
                } else if command.ends_with("--refresh-setup")
                    && let Some(native) = &self.native
                {
                    let path = self.install_path.as_ref().unwrap();
                    assert_eq!(command, format!("{path}/launcher --refresh-setup"));
                    assert!(bytes.is_empty() && (self.remounted || self.response == 13));
                    let output = run_native(native, &command, &bytes);
                    send_output(session, channel, output)?;
                } else if command.ends_with("--refresh-setup") {
                    let path = self.install_path.as_ref().unwrap();
                    assert_eq!(command, format!("{path}/launcher --refresh-setup"));
                    assert!(bytes.is_empty() && (self.remounted || self.response == 13));
                    // 14: the iDrive entry replaced, the release's shim refused.
                    if self.response == 14 {
                        session.data(channel, b"REFRESHED plugin\n".to_vec())?;
                        session.extended_data(
                            channel,
                            1,
                            b"capture shim refused, nothing changed: live test: FAILED step 2\n"
                                .to_vec(),
                        )?;
                    } else {
                        session.data(channel, b"REFRESHED\n".to_vec())?;
                    }
                    session.exit_status_request(channel, 0)?;
                } else if command.contains("--bootstrap-manager") {
                    let path = self.install_path.as_ref().unwrap();
                    if let Some(native) = &self.native {
                        let words: Vec<_> = command.split_ascii_whitespace().collect();
                        assert_eq!(words.len(), 6);
                        assert_eq!(words[0], format!("{path}/launcher"));
                        assert_eq!(words[1], "--bootstrap-manager");
                        let output = run_native(native, &command, &bytes);
                        if !output.stdout.is_empty() {
                            session.data(channel, output.stdout)?;
                        }
                        if !output.stderr.is_empty() {
                            session.extended_data(channel, 1, output.stderr)?;
                        }
                        session.exit_status_request(
                            channel,
                            output.status.code().unwrap_or(1) as u32,
                        )?;
                    } else {
                        assert_eq!(
                            command,
                            format!(
                                "{path}/launcher --bootstrap-manager 3 12 demo-1 {}",
                                crate::release::hash_hex(b"test-release")
                            )
                        );
                        assert_eq!(bytes, b"keytest-release");
                        if self.response == 7 {
                            session.extended_data(
                                channel,
                                1,
                                b"HMI layout: plugin folder writable by other users\n".to_vec(),
                            )?;
                            session.exit_status_request(channel, 1)?;
                        } else {
                            session.data(channel, b"INSTALLED\n".to_vec())?;
                            session.exit_status_request(channel, 0)?;
                        }
                    }
                } else {
                    let path = self.install_path.take().unwrap();
                    assert_eq!(command, format!("rm -rf {path}; test ! -e {path}"));
                    assert!(bytes.is_empty());
                    session.exit_status_request(channel, 0)?;
                }
                session.eof(channel)?;
                session.close(channel)?;
            }
            Ok(())
        }
        async fn auth_password(
            &mut self,
            user: &str,
            password: &str,
        ) -> Result<server::Auth, Self::Error> {
            Ok(if user == "root" && password == "test-secret" {
                server::Auth::Accept
            } else {
                server::Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                }
            })
        }
    }

    /// A remote command can reject its input and still return a useful exit status.
    fn finish_child(mut child: std::process::Child, input: &[u8]) -> std::process::Output {
        use std::io::Write as _;
        if let Err(error) = child.stdin.take().unwrap().write_all(input) {
            assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe, "{error}");
        }
        child.wait_with_output().unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn mock_command_can_reject_stdin_without_losing_its_exit_status() {
        use std::process::{Command, Stdio};
        let child = Command::new("/bin/sh")
            .args(["-c", "exec 0<&-; echo REFUSED >&2; exit 7"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = finish_child(child, &vec![b'x'; 128 * 1024]);
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stderr, b"REFUSED\n");
    }

    fn run_native(native: &NativeTarget, command: &str, input: &[u8]) -> std::process::Output {
        use std::process::{Command, Stdio};
        let words: Vec<_> = command.split_ascii_whitespace().collect();
        let child = Command::new(&native.executable)
            .args(&words[1..])
            .env("NBT_TEST_MANAGER_ROOT", &native.root)
            .env("NBT_TEST_HMI_ROOT", &native.hmi)
            // The car's folder is root:root 0775: this group stands in for root's.
            .env(
                "NBT_TEST_HMI_TRUSTED_GID",
                group_of(&native.hmi).to_string(),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        finish_child(child, input)
    }

    fn send_output(
        session: &mut server::Session,
        channel: russh::ChannelId,
        output: std::process::Output,
    ) -> Result<(), russh::Error> {
        if !output.stdout.is_empty() {
            session.data(channel, output.stdout)?;
        }
        if !output.stderr.is_empty() {
            session.extended_data(channel, 1, output.stderr)?;
        }
        session.exit_status_request(channel, output.status.code().unwrap_or(1) as u32)
    }

    fn serve(response: u8) -> u16 {
        serve_with_native(response, None)
    }

    fn serve_with_native(response: u8, native: Option<NativeTarget>) -> u16 {
        serve_target(response, native, None, Algorithm::Ed25519)
    }

    fn serve_target(
        response: u8,
        native: Option<NativeTarget>,
        shell: Option<ShellTarget>,
        host_key: Algorithm,
    ) -> u16 {
        serve_role(response, ServerRole::Omap, native, shell, host_key)
    }

    fn serve_role(
        response: u8,
        role: ServerRole,
        native: Option<NativeTarget>,
        shell: Option<ShellTarget>,
        host_key: Algorithm,
    ) -> u16 {
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                send.send(listener.local_addr().unwrap().port()).unwrap();
                let key = PrivateKey::random(&mut rand::rng(), host_key.clone()).unwrap();
                let config = server::Config {
                    keys: vec![key],
                    preferred: Preferred {
                        key: Cow::Owned(vec![host_key]),
                        mac: Cow::Owned(vec![mac::HMAC_SHA1]),
                        cipher: Cow::Owned(vec![russh::cipher::AES_128_CTR]),
                        ..Preferred::default()
                    },
                    auth_rejection_time: Duration::ZERO,
                    auth_rejection_time_initial: Some(Duration::ZERO),
                    ..Default::default()
                };
                let _ = tokio::time::timeout(
                    Duration::from_secs(30),
                    TestServer {
                        response,
                        role,
                        upload: None,
                        install_path: None,
                        native,
                        shell,
                        legacy_gex: false,
                        remounted: false,
                        screen_off: false,
                        pairing: None,
                    }
                    .run_on_socket(Arc::new(config), &listener),
                )
                .await;
            });
        });
        receive.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn settings(port: u16, password: &str) -> Settings {
        Settings {
            host: "127.0.0.1".into(),
            port,
            user: "root".into(),
            password: Zeroizing::new(password.into()),
            gateway: None,
            unit: &unit::EVO,
        }
    }

    /// The next event that is not a log note, detail or step start.
    fn next(receive: &mpsc::Receiver<Event>) -> Event {
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::Note(_)
                | Event::Detail(_)
                | Event::Phase { .. }
                | Event::Unit(_)
                | Event::Coding(_)
                | Event::ThirdParty(_) => {}
                event => return event,
            }
        }
    }

    /// The head unit's host processor has no printf (exit status 126 in the car)
    /// and rmdir is not known to exist there: no remote command may use them.
    #[test]
    fn remote_commands_use_only_known_head_unit_tools() {
        let path = "/tmp/nbt-manager-0123456789abcdef0123456789abcdef";
        let mut commands = vec![upload_command(path), cleanup_command(path)];
        for action in [
            bench::Action::LogOn,
            bench::Action::LogOff,
            bench::Action::FetchLog,
            bench::Action::FetchSystemLog,
            bench::Action::WriteConfig("NBTCTL1\n".into()),
            bench::Action::RemoveConfig,
            bench::Action::RemoveAll,
            bench::Action::RestartIdrive,
        ] {
            commands.push(bench::command(&action, &unit::EVO).unwrap());
        }
        commands.push(bench::remount(&unit::EVO).unwrap());
        commands.push(bench::tighten_plugins(&unit::EVO));
        commands.push(bench::TIGHTEN_VAR_OPT.into());
        commands.push(bench::remount_read_only(&unit::EVO).unwrap());
        commands.push(TARGET_PROBE.into());
        commands.push(third_party::INSPECT_COMMAND.into());
        let sample = third_party::Item {
            id: "plugin:ro:NbtApp".into(),
            kind: third_party::Kind::Plugin,
            name: "NbtApp".into(),
            location: third_party::Location::Ro,
            paths: vec![
                format!("{}/NbtApp", third_party::RO_PLUGINS),
                third_party::VAR_NBTAPP.into(),
            ],
            connector_ids: vec![211],
            focus_ids: vec![32754],
            id_conflict: false,
            runtime_conflict: true,
            removable: true,
            needs_restart: true,
            needs_remount: true,
            stop_agent: true,
        };
        let sample_aad = third_party::Item {
            id: "plugin:ro:NbtAad".into(),
            kind: third_party::Kind::Plugin,
            name: "NbtAad".into(),
            location: third_party::Location::Ro,
            paths: vec![
                format!("{}/NbtAad", third_party::RO_PLUGINS),
                third_party::OPT_AA.into(),
                third_party::VAR_AA.into(),
            ],
            connector_ids: vec![210],
            focus_ids: vec![32752],
            id_conflict: false,
            runtime_conflict: true,
            removable: true,
            needs_restart: true,
            needs_remount: true,
            stop_agent: false,
        };
        commands.push(third_party::remove_command(&sample).unwrap());
        commands.push(third_party::clean_command(&[&sample, &sample_aad]).unwrap());
        commands.extend([
            coding::read_command(),
            coding::write_command(),
            coding::save_backup_command(),
            coding::load_backup_command(),
            coding::drop_backup_command(),
        ]);
        commands.push(bench::provision("nbt-test-1", 1, 1, &"ab".repeat(32)).unwrap());
        commands.push(format!(
            "{path}/launcher --stage-update 1 {}",
            "ab".repeat(32)
        ));
        for command in &commands {
            // Each runs in a login shell, quoted once (`login_shell` / `remote_shell`).
            assert_eq!(
                login_shell(command),
                Some(format!("/bin/sh -l -c '{command}'"))
            );
            assert_eq!(
                remote_shell(command, true),
                Some(format!("on -f hu-omap /bin/sh -l -c '{command}'"))
            );
            for word in command.split(|c: char| !c.is_ascii_alphanumeric()) {
                assert!(!["printf", "rmdir"].contains(&word), "{command}");
            }
        }
        assert!(upload_command(path).ends_with("&& echo READY"));
        assert_eq!(
            cleanup_command(path),
            format!("rm -rf {path}; test ! -e {path}")
        );
        // rm's exit status is undocumented for missing files (QNX 6.5): no
        // command chains on it.
        for command in &commands {
            assert!(
                !command.contains("rm -f")
                    || !command
                        .split("rm -f")
                        .nth(1)
                        .unwrap()
                        .split(';')
                        .next()
                        .unwrap()
                        .contains("&&"),
                "{command}"
            );
            for after_rm in command.split("rm -rf").skip(1) {
                assert!(
                    !after_rm.split(';').next().unwrap().contains("&&"),
                    "{command}"
                );
            }
        }
    }

    #[test]
    fn action_worker_returns_uninterpreted_output_over_real_ssh() {
        let port = serve(0);
        let (send, receive) = mpsc::channel();
        let commands = start_actions(settings(port, "test-secret"), send);
        loop {
            if matches!(next(&receive), Event::Target(true)) {
                break;
            }
        }
        let (reply, result) = oneshot::channel();
        commands
            .send(Command::Execute {
                request: Execution {
                    command: bench::remount(&unit::EVO).unwrap(),
                    inputs: vec![],
                    max_stdout: 64,
                    seconds: 5,
                    platform: None,
                },
                reply,
            })
            .unwrap();
        let output = result.blocking_recv().unwrap().unwrap();
        assert_eq!(output.exit, Some(0));
        assert_eq!(output.stdout, b"OK\n");
        assert!(!output.truncated);
        commands.send(Command::Disconnect).unwrap();
    }

    #[test]
    fn password_authentication_accepts_and_logs_any_host_key() {
        let port = serve(0);
        for _ in 0..2 {
            let (send, receive) = mpsc::channel();
            let commands = start(settings(port, "test-secret"), send);
            assert!(matches!(
                receive.recv_timeout(Duration::from_secs(10)).unwrap(),
                Event::Message(_)
            ));
            assert!(matches!(
                receive.recv_timeout(Duration::from_secs(10)).unwrap(),
                Event::Phase {
                    index: 0,
                    count: 3,
                    ..
                }
            ));
            match receive.recv_timeout(Duration::from_secs(10)).unwrap() {
                Event::Detail(note) => assert!(
                    note.starts_with("Host key ")
                        && note.contains(" SHA256:")
                        && note.ends_with(" accepted without verification."),
                    "{note}"
                ),
                _ => panic!("expected the host key note"),
            }
            assert!(matches!(next(&receive), Event::Connected));
            assert!(matches!(
                next(&receive),
                Event::Message(
                    "The head unit responded. Storage and installation compatibility remain unverified."
                )
            ));
            assert!(matches!(next(&receive), Event::Target(true)));
            commands.send(Command::Disconnect).unwrap();
            assert!(matches!(next(&receive), Event::Finished("Disconnected.")));
        }

        let (send, receive) = mpsc::channel();
        let _commands = start(settings(port, "wrong"), send);
        assert!(matches!(next(&receive), Event::Message(_)));
        assert!(matches!(
            next(&receive),
            Event::Finished("SSH authentication failed: the head unit rejected the password.")
        ));
    }

    #[test]
    fn first_install_streams_launcher_and_release_and_handles_target_failure() {
        // 6 installs, 7 is refused by the launcher, 12 installs but the
        // read-only remount is refused.
        for response in [6, 7, 12] {
            let port = serve(response);
            let (send, receive) = mpsc::channel();
            let commands = start(settings(port, "test-secret"), send);
            assert!(matches!(next(&receive), Event::Message(_)));
            assert!(matches!(next(&receive), Event::Connected));
            assert!(matches!(next(&receive), Event::Message(_)));
            assert!(matches!(next(&receive), Event::Target(true)));
            commands
                .send(Command::Install {
                    unit: &unit::EVO,
                    launcher: b"test-launcher",
                    release: b"test-release",
                    key: b"key",
                    sha256: crate::release::hash_hex(b"test-release"),
                    compatibility: "demo-1".into(),
                })
                .unwrap();
            // Each step reports its own bytes; steps are numbered of five.
            let mut steps = Vec::new();
            let mut progress = 0;
            let mut sent_total = 0;
            let mut saw_error = false;
            let mut saw_writable = false;
            let mut restart = false;
            loop {
                match receive.recv_timeout(Duration::from_secs(10)).unwrap() {
                    Event::Phase {
                        index,
                        count,
                        label,
                        bytes,
                    } => {
                        sent_total += progress;
                        progress = 0;
                        steps.push((index, count, label, bytes));
                    }
                    Event::Progress { sent, total } => {
                        assert!(sent > progress && sent <= total);
                        assert_eq!(total, steps.last().unwrap().3);
                        progress = sent;
                    }
                    Event::Note(message)
                        if message
                            == "The head unit refused the iDrive plugin folder: plugin folder writable by other users." =>
                    {
                        saw_error = true
                    }
                    Event::Note(message)
                        if message.starts_with(
                            "The iDrive plugin folder could not be made read-only again",
                        ) =>
                    {
                        saw_writable = true
                    }
                    Event::Message(_)
                    | Event::Note(_)
                    | Event::Detail(_)
                    | Event::Coding(_)
                    | Event::ThirdParty(_) => {}
                    Event::RestartNeeded => restart = true,
                    Event::InstallFinished(success) => {
                        assert_eq!(success, response != 7);
                        // Only a completed install asks for an iDrive restart.
                        assert_eq!(restart, success);
                        break;
                    }
                    _ => panic!("unexpected install event"),
                }
            }
            sent_total += progress;
            assert_eq!(
                sent_total,
                b"test-launcher".len() + b"key".len() + b"test-release".len()
            );
            assert_eq!(
                steps,
                [
                    (
                        0,
                        5,
                        "Making the iDrive plugin folder writable".to_owned(),
                        0
                    ),
                    (1, 5, "Uploading the launcher".to_owned(), 13),
                    (
                        2,
                        5,
                        "Installing the manager and iDrive plugin".to_owned(),
                        15
                    ),
                    (3, 5, "Removing the staging folder".to_owned(), 0),
                    (
                        4,
                        5,
                        "Making the iDrive plugin folder read-only again".to_owned(),
                        0
                    ),
                ]
            );
            assert_eq!(saw_error, response == 7);
            assert_eq!(saw_writable, response == 12);
            commands.send(Command::Disconnect).unwrap();
            assert!(matches!(next(&receive), Event::Finished(_)));
        }
    }

    /// Every install step is logged with its command; a failed one with the
    /// remote exit status and error text, also when the command exits
    /// before taking its input.
    #[test]
    fn failed_install_steps_log_exit_status_and_error_text() {
        // Larger than the SSH window, so the command exits mid-upload.
        let large: &'static [u8] = Box::leak(vec![0u8; 8 << 20].into_boxed_slice());
        for (response, launcher, step, error) in [
            (
                10,
                large,
                "Uploading the launcher failed: exit status 1",
                "Read-only file system",
            ),
            (
                7,
                &b"test-launcher"[..],
                "Installing the manager and iDrive plugin failed: exit status 1",
                "HMI layout: plugin folder writable by other users",
            ),
        ] {
            let port = serve(response);
            let (send, receive) = mpsc::channel();
            let commands = start(settings(port, "test-secret"), send);
            while !matches!(next(&receive), Event::Target(true)) {}
            commands
                .send(Command::Install {
                    unit: &unit::EVO,
                    launcher,
                    release: b"test-release",
                    key: b"key",
                    sha256: crate::release::hash_hex(b"test-release"),
                    compatibility: "demo-1".into(),
                })
                .unwrap();
            let mut notes = Vec::new();
            loop {
                match receive.recv_timeout(Duration::from_secs(10)).unwrap() {
                    Event::Detail(note) => notes.push(note),
                    Event::InstallFinished(success) => {
                        assert!(!success);
                        break;
                    }
                    _ => {}
                }
            }
            assert!(
                notes.iter().any(|note| note
                    .starts_with("Uploading the launcher: umask 077; mkdir /tmp/nbt-manager-")),
                "{notes:#?}"
            );
            assert!(
                notes.iter().any(|note| note.starts_with(step)
                    && note.contains("exit status 1")
                    && note.contains(error)),
                "{notes:#?}"
            );
            commands.send(Command::Disconnect).unwrap();
            assert!(matches!(next(&receive), Event::Finished(_)));
        }
    }

    #[test]
    fn interrupted_install_and_invalid_compatibility_do_not_proceed() {
        // 8: the head unit closes the upload; 11: the remount is refused,
        // so nothing is uploaded (the mock asserts that); bad compatibility.
        for (response, compat) in [(8, "demo-1"), (11, "demo-1"), (6, "demo;bad")] {
            let port = serve(response);
            let (send, receive) = mpsc::channel();
            let commands = start(settings(port, "test-secret"), send);
            assert!(matches!(next(&receive), Event::Message(_)));
            assert!(matches!(next(&receive), Event::Connected));
            assert!(matches!(next(&receive), Event::Message(_)));
            assert!(matches!(next(&receive), Event::Target(true)));
            commands
                .send(Command::Install {
                    unit: &unit::EVO,
                    launcher: b"test-launcher",
                    release: b"test-release",
                    key: b"key",
                    sha256: crate::release::hash_hex(b"test-release"),
                    compatibility: compat.into(),
                })
                .unwrap();
            loop {
                match next(&receive) {
                    Event::Message(_) | Event::Progress { .. } => {}
                    Event::InstallFinished(success) => {
                        assert!(!success);
                        break;
                    }
                    _ => panic!("unexpected install event"),
                }
            }
            commands.send(Command::Disconnect).unwrap();
            assert!(matches!(next(&receive), Event::Finished(_)));
        }
    }

    /* NBT Manager's release packer (with --compress): $NBT_MANAGER_DIR/tools/package_release.py,
     * by default in the sibling NBTFoundry/manager checkout. */
    #[cfg(unix)]
    fn manager_packer() -> PathBuf {
        std::env::var_os("NBT_MANAGER_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../manager"))
            .join("tools/package_release.py")
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires NBT_TEST_LAUNCHER_HOST (NBTFoundry/manager: make build/launcher-host)"]
    fn native_install_then_update_over_ssh() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command as ProcessCommand, Stdio};
        let launcher_host = PathBuf::from(
            std::env::var_os("NBT_TEST_LAUNCHER_HOST").expect("set NBT_TEST_LAUNCHER_HOST"),
        );
        let dir = std::env::temp_dir().join(format!(
            "nbt-native-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // As in the car: read-only until the installer remounts it, then
        // root:root 0775 (dev9 failed there on the group write bit).
        let hmi = dir.join("hmi");
        std::fs::create_dir(&hmi).unwrap();
        std::fs::set_permissions(&hmi, std::fs::Permissions::from_mode(0o555)).unwrap();
        let key = dir.join("key.pem");
        let public = dir.join("key.pub");
        let run = |command: &mut ProcessCommand| {
            let result = command
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(result.success());
        };
        run(ProcessCommand::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:3072",
                "-out",
            ])
            .arg(&key));
        run(ProcessCommand::new("openssl")
            .args(["pkey", "-in"])
            .arg(&key)
            .arg("-pubout")
            .arg("-out")
            .arg(&public));
        let mut elf = [0u8; 128];
        elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        elf[16] = 2;
        elf[18] = 40;
        for name in ["launcher", "gui", "worker"] {
            std::fs::write(dir.join(name), elf).unwrap();
        }
        let plugin = dir.join("plugin");
        std::fs::create_dir(&plugin).unwrap();
        elf[16] = 3;
        std::fs::write(plugin.join("libNbtManager.so"), elf).unwrap();
        for name in [
            "NbtManager.manifest",
            "NbtManager.xml",
            "NbtManager_ALL_Texts.zip",
            "NbtManager_ALL_Images.zip",
        ] {
            std::fs::write(plugin.join(name), name).unwrap();
        }
        let package = dir.join("release.nbtr");
        run(ProcessCommand::new("python3")
            .arg(manager_packer())
            .args([
                "--version",
                "v1",
                "--sequence",
                "1",
                "--compat",
                "demo-1",
                "--key",
            ])
            .arg(&key)
            .arg("--output")
            .arg(&package)
            .arg("--launcher")
            .arg(dir.join("launcher"))
            .arg("--gui")
            .arg(dir.join("gui"))
            .arg("--worker")
            .arg(dir.join("worker"))
            .arg("--plugin-dir")
            .arg(&plugin));
        let release = std::fs::read(&package).unwrap();
        let public = std::fs::read(&public).unwrap();
        let public2 = public.clone();
        let info = crate::release::verify(&release, &public, Some("demo-1")).unwrap();
        let launcher = release[info.launcher].to_vec();
        let launcher_bytes = launcher.clone();
        // Exercise a world-writable /var/opt parent (as seen when third-party installers
        // widen /var/opt) and confirm TIGHTEN_VAR_OPT tightens it to 0755 before bootstrap.
        let var_opt = dir.join("var-opt");
        std::fs::create_dir(&var_opt).unwrap();
        set_mode(&var_opt, 0o777);
        let target = NativeTarget {
            executable: launcher_host,
            root: var_opt.join("manager"),
            hmi: hmi.clone(),
            launcher: launcher.clone(),
        };
        let port = serve_with_native(9, Some(target));
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        assert!(matches!(next(&receive), Event::Message(_)));
        assert!(matches!(next(&receive), Event::Connected));
        assert!(matches!(next(&receive), Event::Message(_)));
        assert!(matches!(next(&receive), Event::Target(true)));
        let sha256 = crate::release::hash_hex(&release);
        commands
            .send(Command::Install {
                unit: &unit::EVO,
                launcher: Box::leak(launcher.into_boxed_slice()),
                release: Box::leak(release.into_boxed_slice()),
                key: Box::leak(public.into_boxed_slice()),
                sha256,
                compatibility: "demo-1".into(),
            })
            .unwrap();
        let mut restart = false;
        loop {
            match next(&receive) {
                Event::Message(_) | Event::Progress { .. } => {}
                Event::RestartNeeded => restart = true,
                Event::InstallFinished(success) => {
                    assert!(success && restart);
                    break;
                }
                _ => panic!("unexpected install event"),
            }
        }
        assert_eq!(
            std::fs::metadata(&var_opt).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(var_opt.join("manager/state/manager/activation").is_file());
        assert!(
            var_opt
                .join("manager/manager/nbt-manager-launcher")
                .is_file()
        );
        assert!(hmi.join("Plugins/NbtManager/NbtManager.manifest").is_file());
        // Read-only again after the install, as after boot.
        assert_eq!(
            std::fs::metadata(&hmi).unwrap().permissions().mode() & 0o777,
            0o555
        );
        // Update to v2: the uploaded launcher stages it and replaces the
        // installed launcher and the iDrive plugin; the installed launcher is
        // never run (the fake checks every command's path).
        std::fs::write(plugin.join("NbtManager.manifest"), "NbtManager.manifest v2").unwrap();
        let package2 = dir.join("release2.nbtr");
        run(ProcessCommand::new("python3")
            .arg(manager_packer())
            .args([
                "--version",
                "v2",
                "--sequence",
                "2",
                "--compat",
                "demo-1",
                "--key",
            ])
            .arg(&key)
            .arg("--output")
            .arg(&package2)
            .arg("--launcher")
            .arg(dir.join("launcher"))
            .arg("--gui")
            .arg(dir.join("gui"))
            .arg("--worker")
            .arg(dir.join("worker"))
            .arg("--plugin-dir")
            .arg(&plugin)
            .args(["--compress", "zstd"]));
        // NBTRLS4: the launcher is sent unpacked, the release as it is.
        let release2 = std::fs::read(&package2).unwrap();
        let info2 = crate::release::verify(&release2, &public2, Some("demo-1")).unwrap();
        assert!(info2.compressed);
        let launcher2 = crate::release::launcher(&release2, &info2)
            .unwrap()
            .into_owned();
        assert_eq!(launcher2, launcher_bytes);
        commands
            .send(Command::Update {
                unit: &unit::EVO,
                launcher: Box::leak(launcher2.into_boxed_slice()),
                sha256: crate::release::hash_hex(&release2),
                release: Box::leak(release2.into_boxed_slice()),
            })
            .unwrap();
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::UpdateFinished(success) => {
                    assert!(success);
                    break;
                }
                Event::Note(note) => panic!("unexpected note: {note}"),
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert_eq!(
            std::fs::read(hmi.join("Plugins/NbtManager/NbtManager.manifest")).unwrap(),
            b"NbtManager.manifest v2"
        );
        set_mode(&hmi, 0o755);
        commands.send(Command::Disconnect).unwrap();
        assert!(matches!(next(&receive), Event::Finished(_)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A shim refused by its tests on the head unit is a note: the update stands.
    #[test]
    fn update_notes_a_refused_shim() {
        let port = serve(14);
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        assert!(matches!(next(&receive), Event::Message(_)));
        assert!(matches!(next(&receive), Event::Connected));
        assert!(matches!(next(&receive), Event::Message(_)));
        assert!(matches!(next(&receive), Event::Target(true)));
        let release: &'static [u8] = b"verified test release";
        commands
            .send(Command::Update {
                unit: &unit::EVO,
                launcher: b"test-launcher",
                release,
                sha256: crate::release::hash_hex(release),
            })
            .unwrap();
        let (mut noted, mut restart) = (false, false);
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::Note(note) => {
                    noted |= note.contains("failed its tests") && note.contains("FAILED step 2")
                }
                Event::RestartNeeded => restart = true,
                Event::UpdateFinished(success) => {
                    assert!(success);
                    break;
                }
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert!(noted && restart);
        commands.send(Command::Disconnect).unwrap();
    }

    #[test]
    fn update_stream_checks_acknowledgement() {
        for response in [4, 5] {
            let port = serve(response);
            let (send, receive) = mpsc::channel();
            let commands = start(settings(port, "test-secret"), send);
            assert!(matches!(next(&receive), Event::Message(_)));
            assert!(matches!(next(&receive), Event::Connected));
            assert!(matches!(next(&receive), Event::Message(_)));
            assert!(matches!(next(&receive), Event::Target(true)));
            let release: &'static [u8] = b"verified test release";
            commands
                .send(Command::Update {
                    unit: &unit::EVO,
                    launcher: b"test-launcher",
                    release,
                    sha256: crate::release::hash_hex(release),
                })
                .unwrap();
            // Staged, then (response 4) the launcher and plugin replaced at once.
            let mut refreshed = false;
            loop {
                match next(&receive) {
                    Event::UpdateFinished(success) => {
                        assert_eq!(success, response == 4);
                        break;
                    }
                    Event::Message(message) => {
                        refreshed |= message
                            == "iDrive entry unchanged (same checksums): no iDrive restart needed."
                    }
                    Event::Note(note) => panic!("unexpected note: {note}"),
                    Event::RestartNeeded => panic!("unchanged plugin, but a restart was asked"),
                    _ => {}
                }
            }
            assert_eq!(refreshed, response == 4);
            commands.send(Command::Disconnect).unwrap();
            assert!(matches!(next(&receive), Event::Finished(_)));
        }
    }

    /// An NBTRLS2 release updates any installed launcher: the uploaded one
    /// stages it (the fake checks the path), and nothing asks the installed
    /// launcher what it can read.
    #[test]
    fn v2_update_is_staged_by_the_uploaded_launcher() {
        let v2_release: &'static [u8] = b"NBTRLS2\npayload";
        let port = serve(4);
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        assert!(matches!(next(&receive), Event::Message(_)));
        assert!(matches!(next(&receive), Event::Connected));
        assert!(matches!(next(&receive), Event::Message(_)));
        assert!(matches!(next(&receive), Event::Target(true)));
        commands
            .send(Command::Update {
                unit: &unit::EVO,
                launcher: b"test-launcher",
                release: v2_release,
                sha256: crate::release::hash_hex(v2_release),
            })
            .unwrap();
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::UpdateFinished(ok) => {
                    assert!(ok);
                    break;
                }
                Event::Note(note) => panic!("unexpected note: {note}"),
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        commands.send(Command::Disconnect).unwrap();
        assert!(matches!(next(&receive), Event::Finished(_)));
    }

    #[test]
    fn update_on_a_car_without_the_manager_says_to_install() {
        let said = known_error(
            b"/etc/profile[28]: bind: cannot bind, not a tty\n\
              nbt-manager-launcher: managed root must be an owned, private directory\n",
            None,
        );
        assert_eq!(
            said.as_deref(),
            Some("NBT Manager is not installed on this head unit: use Install.")
        );
    }

    #[test]
    fn refused_ssh_requires_activation_confirmation_and_can_be_declined() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let (send, receive) = mpsc::channel();
        let _commands = start(settings(port, "test-secret"), send);
        // A refused connection asks first, before any gateway search.
        loop {
            match next(&receive) {
                Event::Message(_) => {}
                Event::ConfirmActivation {
                    host,
                    hint,
                    method,
                    respond,
                } => {
                    assert_eq!(host, format!("127.0.0.1:{port}"));
                    // A routable address: reachable by ordinary routing, so no advice.
                    assert_eq!(hint, None);
                    assert_eq!(method, ActivationMethod::Service);
                    respond.send(false).unwrap();
                    break;
                }
                _ => panic!("expected activation confirmation"),
            }
        }
        assert!(matches!(
            next(&receive),
            Event::Finished("SSH did not answer; enabling it was declined.")
        ));
    }

    /// An EntryNav2 with NBT EVO left chosen (issue #5): the installer finds it
    /// at its own address instead of offering to enable SSH.
    #[test]
    fn another_units_address_is_tried_when_the_chosen_ones_is_silent() {
        let port = serve(0);
        let mut settings = settings(port, "test-secret");
        settings.host = "127.0.0.119".into();
        let (send, receive) = mpsc::channel();
        let commands = start(settings, send);
        let mut notes = Vec::new();
        let mut host = None;
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::Note(note) => notes.push(note),
                Event::Host(address) => host = Some(address),
                Event::ConfirmActivation { .. } => panic!("offered to enable SSH"),
                Event::Finished(error) => panic!("{error}"),
                Event::Connected => break,
                _ => {}
            }
        }
        assert_eq!(host.as_deref(), Some("127.0.0.1"));
        assert_eq!(
            notes[0],
            "No answer at 127.0.0.119; SSH answers at 127.0.0.1."
        );
        drop(commands);
    }

    #[test]
    fn original_nbt_activation_confirmation_uses_the_network_unlock() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut settings = settings(port, "test-secret");
        settings.unit = &unit::ORIGINAL_NBT;
        let (send, receive) = mpsc::channel();
        let _commands = start(settings, send);
        loop {
            match next(&receive) {
                Event::Message(_) => {}
                Event::ConfirmActivation {
                    host,
                    method,
                    respond,
                    ..
                } => {
                    assert_eq!(host, format!("127.0.0.1:{port}"));
                    assert_eq!(method, ActivationMethod::OriginalNbt);
                    respond.send(false).unwrap();
                    break;
                }
                _ => panic!("expected activation confirmation"),
            }
        }
        assert!(matches!(
            next(&receive),
            Event::Finished("SSH did not answer; enabling it was declined.")
        ));
    }

    /// After an online activation failure the installer must NOT offer the
    /// offline starter.cfg unlock by default: that write can leave a head unit
    /// unable to boot and cannot be confirmed safe before it runs (evo_ssh.rs).
    /// The flow ends on the online failure, having asked only about the online
    /// service. (With the `evo_offline_unlock` feature the offer returns; see
    /// `evo_online_failure_offers_offline_unlock_when_feature_on`.)
    #[cfg(not(feature = "evo_offline_unlock"))]
    #[test]
    fn evo_online_failure_does_not_offer_offline_unlock_by_default() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut settings = settings(port, "test-secret");
        // Keep the gateway local and closed so no discovery or service is used.
        settings.gateway = Some(std::net::Ipv4Addr::LOCALHOST);
        let (send, receive) = mpsc::channel();
        let _commands = start(settings, send);
        let mut asked_service = false;
        loop {
            match next(&receive) {
                Event::Message(_) | Event::Note(_) => {}
                Event::ConfirmActivation {
                    method, respond, ..
                } => {
                    assert_eq!(
                        method,
                        ActivationMethod::Service,
                        "the offline unlock must never be offered by default"
                    );
                    asked_service = true;
                    respond.send(true).unwrap();
                }
                Event::Finished(message) => {
                    assert_eq!(
                        message,
                        "Activation did not complete and SSH did not become reachable."
                    );
                    break;
                }
                _ => panic!("unexpected event before the online failure"),
            }
        }
        assert!(asked_service);
    }

    #[cfg(feature = "evo_offline_unlock")]
    #[test]
    fn evo_online_failure_offers_offline_unlock_when_feature_on() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut settings = settings(port, "test-secret");
        settings.gateway = Some(std::net::Ipv4Addr::LOCALHOST);
        let (send, receive) = mpsc::channel();
        let _commands = start(settings, send);
        let mut asked_service = false;
        let mut asked_offline = false;
        loop {
            match next(&receive) {
                Event::Message(_) | Event::Note(_) => {}
                Event::ConfirmActivation {
                    method, respond, ..
                } => {
                    assert!(!asked_offline);
                    respond.send(method == ActivationMethod::Service).unwrap();
                    if method == ActivationMethod::Service {
                        asked_service = true;
                    } else {
                        assert_eq!(method, ActivationMethod::EvoOffline);
                        asked_offline = true;
                        break;
                    }
                }
                _ => panic!("expected activation confirmation"),
            }
        }
        assert!(asked_service && asked_offline);
    }

    #[test]
    fn offline_unlock_offered_only_for_service_reach_or_decline() {
        // Offer only when the online service could not be reached or declined.
        assert!(offline_unlock_appropriate(
            "The activation service reported failure; SSH is not enabled."
        ));
        assert!(offline_unlock_appropriate(
            "Activation did not complete and SSH did not become reachable."
        ));
        // Not when the service reported success (SSH just has not come up),
        // nor on any other failure (e.g. one the head unit caused).
        assert!(!offline_unlock_appropriate(
            "Activation reported success, but SSH did not become reachable."
        ));
        assert!(!offline_unlock_appropriate(
            "the head unit rejected the request"
        ));
    }

    #[test]
    fn unsupported_or_invalid_target_probe_fails_closed() {
        for response in 1..=3 {
            let port = serve(response);
            let (send, receive) = mpsc::channel();
            let commands = start(settings(port, "test-secret"), send);
            assert!(matches!(next(&receive), Event::Message(_)));
            assert!(matches!(next(&receive), Event::Connected));
            assert!(matches!(
                next(&receive),
                Event::Message(
                    "Could not verify that this is a head unit. Installation remains unavailable."
                )
            ));
            assert!(matches!(next(&receive), Event::Target(false)));
            commands.send(Command::Disconnect).unwrap();
            assert!(matches!(next(&receive), Event::Finished(_)));
        }
    }

    /// The NBT (13): recognised, an NBT EVO release refused before
    /// anything is sent, its own installed without a remount, the display test.
    #[test]
    fn original_nbt_takes_its_own_release_without_a_remount() {
        let port = serve(13);
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        let mut notes = Vec::new();
        let mut unit = None;
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::Note(text) => notes.push(text),
                Event::Unit(read) => unit = Some(read),
                Event::Target(target) => {
                    assert!(target);
                    break;
                }
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert_eq!(unit, Some(&unit::ORIGINAL_NBT));
        assert!(
            notes[0].starts_with("This head unit is an NBT (software NBT_I13072A)."),
            "{notes:?}"
        );
        // Its coding cannot be read: its own hint, and no third-party check.
        let wait_hint = |receive: &mpsc::Receiver<Event>, notes: &mut Vec<String>| loop {
            if notes.iter().any(|note| note == coding::GUIDANCE_ORIGINAL) {
                break;
            }
            if let Event::Note(text) = receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                notes.push(text);
            }
        };
        wait_hint(&receive, &mut notes);
        // Then whether the manager uses the car screen.
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::CarScreen(state) => break assert_eq!(state, screen::State::On),
                Event::Note(text) => notes.push(text),
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert_eq!(
            notes.last().unwrap(),
            "Car screen: on. NBT Manager uses it."
        );
        let install = |unit| Command::Install {
            unit,
            launcher: b"test-launcher",
            release: b"test-release",
            key: b"key",
            sha256: crate::release::hash_hex(b"test-release"),
            compatibility: "demo-1".into(),
        };
        let finished = |receive: &mpsc::Receiver<Event>| {
            let mut notes = Vec::new();
            let mut phases = Vec::new();
            loop {
                match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                    Event::Note(text) => notes.push(text),
                    Event::Phase { label, count, .. } => phases.push((label, count)),
                    Event::InstallFinished(ok) => return (ok, notes, phases),
                    Event::Finished(message) => panic!("{message}"),
                    _ => {}
                }
            }
        };
        commands.send(install(&unit::EVO)).unwrap();
        let (ok, notes, phases) = finished(&receive);
        assert!(!ok && phases.is_empty());
        assert_eq!(
            notes,
            [
                "This NBT Manager release is for the NBT EVO, and this head unit is an \
              NBT: nothing was sent. Choose the NBT's release, then try again."
            ]
        );
        // The mock panics on a remount for 13.
        commands.send(install(&unit::ORIGINAL_NBT)).unwrap();
        let (ok, notes, phases) = finished(&receive);
        assert!(ok, "{notes:?}");
        assert_eq!(
            phases,
            [
                ("Uploading the launcher".to_owned(), 3),
                ("Installing the manager and iDrive plugin".to_owned(), 3),
                ("Removing the staging folder".to_owned(), 3),
            ]
        );
        commands
            .send(Command::Update {
                unit: &unit::ORIGINAL_NBT,
                launcher: b"test-launcher",
                release: b"test-release",
                sha256: crate::release::hash_hex(b"test-release"),
            })
            .unwrap();
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::UpdateFinished(ok) => {
                    assert!(ok);
                    break;
                }
                Event::Note(note) => panic!("{note}"),
                Event::Finished(note) => panic!("{note}"),
                _ => {}
            }
        }
        // A refused upload must remove exactly the folder acknowledged by mkdir.
        commands
            .send(Command::Update {
                unit: &unit::ORIGINAL_NBT,
                launcher: b"failed-upload",
                release: b"test-release",
                sha256: crate::release::hash_hex(b"test-release"),
            })
            .unwrap();
        let mut cleaned = false;
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::Detail(line) if line == format!("{CLEANUP_STEP}: done.") => cleaned = true,
                Event::UpdateFinished(ok) => {
                    assert!(!ok && cleaned);
                    break;
                }
                Event::Finished(note) => panic!("{note}"),
                _ => {}
            }
        }
        // A tool's notes, its display question and its result.
        let tool = |action| {
            commands
                .send(Command::Bench {
                    action,
                    test_app: None,
                })
                .unwrap();
            let (mut lines, mut question, mut report) = (Vec::new(), None, None);
            loop {
                match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                    Event::Note(text) => lines.push(text),
                    Event::Display(asked) => question = Some(asked),
                    Event::Collected(data) => report = Some(data),
                    Event::BenchFinished { ok, message } => {
                        break (ok, message, lines, question, report);
                    }
                    Event::Finished(message) => panic!("{message}"),
                    _ => {}
                }
            }
        };
        // The test picture and its question come only after a usable read-only run.
        for action in [
            bench::Action::DisplayPicture,
            bench::Action::DisplaySeen(bench::Seen::Both),
        ] {
            let (ok, message, _, question, _) = tool(action);
            assert!(!ok && question.is_none(), "{message}");
        }
        let (ok, message, lines, question, _) = tool(bench::Action::DisplayTest);
        assert!(ok, "{message}");
        assert_eq!(question, Some(bench::DisplayNext::Picture));
        assert_eq!(
            lines,
            [
                "Display test: DISPLAY_PROBE 1 window=0 show=0 id=4752 gradient=0 timeout=10",
                "Display test: KD init 0",
                "Display test: CONFIGS 4 window=2 lock=2",
                "Display test: RESULT OK"
            ]
        );
        let (ok, message, lines, question, _) = tool(bench::Action::DisplayPicture);
        assert!(ok, "{message}");
        assert_eq!(question, Some(bench::DisplayNext::Seen));
        assert_eq!(
            lines[1],
            "Display test: WINDOW 4752 config=3 size=1280x480 surface=1280x480"
        );
        let (ok, message, _, _, _) = tool(bench::Action::DisplaySeen(bench::Seen::OnlyRed));
        assert!(ok, "{message}");
        assert_eq!(
            message,
            "Noted for Collect everything: you saw only the red screen."
        );
        // Asked once per picture.
        assert!(!tool(bench::Action::DisplaySeen(bench::Seen::Both)).0);
        // Collect everything keeps both runs and the answer.
        let (_, _, _, _, report) = tool(bench::Action::CollectAll);
        let report = String::from_utf8(report.unwrap()).unwrap();
        let section = &report[report
            .find("===== display test (last run this session) =====")
            .unwrap()..];
        assert!(
            section.contains("--display-probe\nDISPLAY_PROBE 1 window=0")
                && section.contains(
                    "--display-probe --window --show --hold 3 --gradient 5\nDISPLAY_PROBE 1 window=1"
                )
                && section.ends_with(
                    "RESULT OK\n----- exit status 0 -----\nSeen on the car screen: only the red screen.\n"
                ),
            "{section}"
        );
        assert!(
            report.contains("--display-status\nDISPLAY on\n"),
            "{report}"
        );
        // The car screen switch: each answer is the state that holds after it.
        let screen_tool = |request| {
            commands
                .send(Command::Bench {
                    action: bench::Action::CarScreen(request),
                    test_app: None,
                })
                .unwrap();
            let mut state = None;
            loop {
                match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                    Event::CarScreen(read) => state = Some(read),
                    Event::BenchFinished { ok, message } => break (ok, message, state),
                    Event::Finished(message) => panic!("{message}"),
                    _ => {}
                }
            }
        };
        let (ok, message, state) = screen_tool(screen::Request::Off);
        assert!(
            ok && message.starts_with("Car screen turned off"),
            "{message}"
        );
        assert_eq!(state, Some(screen::State::Off));
        // Trying again after a failure leaves off as it is.
        for request in [screen::Request::Retry, screen::Request::Status] {
            assert_eq!(screen_tool(request).2, Some(screen::State::Off));
        }
        let (ok, message, state) = screen_tool(screen::Request::On);
        assert!(
            ok && message.starts_with("Car screen turned on"),
            "{message}"
        );
        assert_eq!(state, Some(screen::State::On));
        // Pairing a phone: the steps for the window, the answer as a second
        // command, and the Wi-Fi key never in a note or a detail.
        let pairing = |method, answer: Option<bool>| {
            commands.send(Command::Pair { method }).unwrap();
            let (mut texts, mut steps) = (Vec::new(), Vec::new());
            loop {
                match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                    Event::Note(text) | Event::Detail(text) => texts.push(text),
                    Event::Pairing(step) => {
                        if let pair::Step::Proposal { id, .. } = &step {
                            commands
                                .send(match answer {
                                    Some(yes) => Command::PairAnswer {
                                        id: id.clone(),
                                        yes,
                                    },
                                    None => Command::PairStop,
                                })
                                .unwrap();
                        }
                        steps.push(step);
                    }
                    Event::PairingFinished { ok, message } => break (ok, message, steps, texts),
                    Event::Finished(message) => panic!("{message}"),
                    _ => {}
                }
            }
        };
        let (ok, message, steps, texts) = pairing(pair::Method::Wifi, Some(true));
        assert!(ok, "{message}");
        assert_eq!(
            message,
            "Paired with Pixel 8. The NBT Manager phone app connects from now on."
        );
        let [
            pair::Step::Started(120),
            pair::Step::Code(code),
            pair::Step::Waiting(120),
            pair::Step::Proposal {
                id,
                code: Some(digits),
                name,
            },
        ] = &steps[..]
        else {
            panic!("{steps:?}");
        };
        assert_eq!(
            (id.as_str(), digits.as_str(), name.as_str()),
            ("9f00", "123456", "Pixel 8")
        );
        let (network, key) = pair::wifi_details(code.as_str()).unwrap();
        assert_eq!(
            (network.as_str(), key.as_str()),
            ("NBT car", "car-secret-key")
        );
        assert!(
            texts
                .iter()
                .any(|text| text == "Pairing: answer delivered.")
                && !texts
                    .iter()
                    .any(|text| text.contains("secret") || text.contains("WIFI:")),
            "{texts:?}"
        );
        // Stopped while a phone asks: the window closes on the head unit.
        let (ok, message, _, texts) = pairing(pair::Method::Wifi, None);
        assert!(!ok && message == "Pairing stopped.", "{message}");
        assert!(
            texts
                .iter()
                .any(|text| text == "Running: kill 4711; echo OK"),
            "{texts:?}"
        );
        let (ok, message, _, _) = pairing(pair::Method::Usb, None);
        assert!(!ok && message.contains("unplug"), "{message}");
        // An answer after its pairing ended keeps the session.
        commands
            .send(Command::PairAnswer {
                id: "9f00".into(),
                yes: true,
            })
            .unwrap();
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::Detail(text) if text == "No pairing is under way." => break,
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        // No capture shim on the NBT, nor the NBT EVO test application.
        for action in [bench::Action::Shim(true), bench::Action::ProvisionTestApp] {
            commands
                .send(Command::Bench {
                    action,
                    test_app: None,
                })
                .unwrap();
            assert!(matches!(
                next(&receive),
                Event::BenchFinished { ok: false, message } if message == "This tool is not available on the NBT."
            ));
        }
        commands.send(Command::Disconnect).unwrap();
        assert!(matches!(next(&receive), Event::Finished(_)));
    }

    /// The phone's actions: a release for the other unit is refused before
    /// anything is sent.
    #[test]
    fn phone_commands_carry_only_the_head_units_release() {
        let port = serve(13);
        let (send, receive) = mpsc::channel();
        let commands = start_actions(settings(port, "test-secret"), send);
        let mut unit = None;
        loop {
            match next_with_unit(&receive) {
                Event::Unit(read) => unit = Some(read),
                Event::Target(target) => {
                    assert!(target);
                    break;
                }
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert_eq!(unit, Some(&unit::ORIGINAL_NBT));
        let execute = |platform| {
            let (reply, result) = oneshot::channel();
            commands
                .send(Command::Execute {
                    request: Execution {
                        command: "cat > /dev/null && echo READY".into(),
                        inputs: vec![b"launcher".as_slice().into()],
                        max_stdout: 64,
                        seconds: 5,
                        platform,
                    },
                    reply,
                })
                .unwrap();
            result.blocking_recv().unwrap()
        };
        assert_eq!(
            execute(Some(unit::EVO.platform)).err().as_deref(),
            Some(WRONG_PLATFORM)
        );
        commands.send(Command::Disconnect).unwrap();
        assert!(matches!(next(&receive), Event::Finished(_)));
    }

    /// `next`, keeping the head unit's event.
    fn next_with_unit(receive: &mpsc::Receiver<Event>) -> Event {
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::Note(_)
                | Event::Detail(_)
                | Event::Phase { .. }
                | Event::Coding(_)
                | Event::ThirdParty(_) => {}
                event => return event,
            }
        }
    }

    #[cfg(unix)]
    fn connect_trusted(port: u16) -> (async_mpsc::UnboundedSender<Command>, mpsc::Receiver<Event>) {
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        loop {
            match next(&receive) {
                Event::Target(target) => {
                    assert!(target);
                    break;
                }
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        (commands, receive)
    }

    #[cfg(unix)]
    fn bench_result(
        commands: &async_mpsc::UnboundedSender<Command>,
        receive: &mpsc::Receiver<Event>,
        action: bench::Action,
        test_app: Option<TestApp>,
    ) -> (bool, String, Option<Vec<u8>>) {
        commands.send(Command::Bench { action, test_app }).unwrap();
        let mut log = None;
        loop {
            match receive.recv_timeout(Duration::from_secs(60)).unwrap() {
                Event::LogFetched { data, .. } | Event::Collected(data) => log = Some(data),
                Event::BenchFinished { ok, message } => return (ok, message, log),
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
    }

    /// The launcher's step-by-step tools (iDrive-only restart, shim trial,
    /// keep on/off) pass on their final OK line alone; their lines reach the
    /// details either way.
    #[cfg(unix)]
    #[test]
    fn launcher_tools_need_their_ok_line() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("nbt-hmi-restart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases = [
            (
                bench::Action::RestartHmiOnly,
                "--restart-hmi",
                "HMI_RESTART OK HmiMain3D pid 7 after 900 ms",
                0,
                "stayed connected",
            ),
            (
                bench::Action::RestartHmiOnly,
                "--restart-hmi",
                "HMI_RESTART FAILED HmiMain3D did not stop",
                1,
                "did not complete",
            ),
            (
                bench::Action::TryShim,
                "--try-shim",
                "SHIM_TRIAL OK iDrive pid 7 runs with the shim",
                0,
                "ran 20 s",
            ),
            (
                bench::Action::TryShim,
                "--try-shim",
                "SHIM_TRIAL iDrive pid 7 loaded the shim",
                0,
                "did not pass",
            ),
            (
                bench::Action::Shim(true),
                "--shim on",
                "SHIM FAILED no shim installed: run Update",
                1,
                "refused",
            ),
            (
                bench::Action::Shim(false),
                "--shim off",
                "SHIM OFF iDrive starts without the shim",
                0,
                "Shim off",
            ),
        ];
        for (index, (action, args, last, code, expect)) in cases.into_iter().enumerate() {
            let launcher = dir.join(format!("launcher-{index}"));
            std::fs::write(
                &launcher,
                format!(
                    "#!/bin/sh\n[ \"$*\" = \"{args}\" ] || exit 9\necho 'STEP one'\necho '{last}'\nexit {code}\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
            let port = serve_target(
                0,
                None,
                Some(ShellTarget {
                    root: dir.join("root"),
                    plugins: dir.join("Plugins"),
                    launcher: Some(launcher),
                    coding: None,
                }),
                Algorithm::Ed25519,
            );
            let (commands, receive) = connect_trusted(port);
            let ok_expected =
                expect != "did not complete" && expect != "did not pass" && expect != "refused";
            commands
                .send(Command::Bench {
                    action,
                    test_app: None,
                })
                .unwrap();
            let mut details = Vec::new();
            let (ok, message) = loop {
                match receive.recv_timeout(Duration::from_secs(60)).unwrap() {
                    Event::Detail(line) => details.push(line),
                    Event::BenchFinished { ok, message } => break (ok, message),
                    Event::Finished(message) => panic!("{message}"),
                    _ => {}
                }
            };
            assert_eq!(ok, ok_expected, "{args}: {message}");
            assert!(message.contains(expect), "{message}");
            assert!(details.iter().any(|line| line == "STEP one"), "{details:?}");
            assert!(details.iter().any(|line| line == last), "{details:?}");
            commands.send(Command::Disconnect).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Code for apps and Restore coding against a stand-in for iDrive's coding
    /// shell that keeps its values in a file, as `dumpc`, `setc` and `store`
    /// do on the head unit (coding.rs). With coding writes off (as built),
    /// neither tool reads, saves or writes anything; the rest runs the write
    /// path kept for when a car proves it.
    #[cfg(unix)]
    #[test]
    fn coding_is_read_switched_on_and_restored() {
        use std::os::unix::fs::PermissionsExt;
        let writes = coding::test_writes::hold(false);
        let dir = std::env::temp_dir().join(format!("nbt-coding-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let values = dir.join("values");
        let shell = dir.join("sysetshellevo");
        std::fs::write(
            &shell,
            format!(
                r##"#!/bin/sh
values={values}
: > "$values.marks"
while read -r command rest; do
  echo "$command" >> "$values.log"
  printf '\nsyset:>'
  case "$command" in
    dumpc) value=$(sed -n "s/^$rest=//p" "$values")
      if [ -n "$value" ]; then echo "setc $rest=$value"; else echo "#ERROR:ERRCLN_FAILED_DUMPCB $rest"; fi ;;
    setc) echo "$rest" >> "$values.marks"; echo "#SET RESULT: SUCCESS" ;;
    store) while IFS== read -r name value; do
        grep -v "^$name=" "$values" > "$values.new"; echo "$name=$value" >> "$values.new"; mv "$values.new" "$values"
      done < "$values.marks"; : > "$values.marks"; echo "#SET RESULT: SUCCESS" ;;
    getlast) echo "#LAST STORED CHANGE_ID=1" ;;
    exit) exit 0 ;;
    *) echo "Unknown command, type Help for info" ;;
  esac
done
"##,
                values = values.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let backup = dir.join("root.coding").join("backup");
        let set = |text: &str| std::fs::write(&values, text).unwrap();
        let sorted = || {
            let mut lines: Vec<String> = std::fs::read_to_string(&values)
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect();
            lines.sort();
            lines.join(" ")
        };
        let target = ShellTarget {
            root: dir.join("root"),
            plugins: dir.join("Plugins"),
            launcher: None,
            coding: Some(shell.clone()),
        };
        // Connects and returns the coding status read after Connect.
        let connect = || {
            let port = serve_target(0, None, Some(target.clone()), Algorithm::Ed25519);
            let (send, receive) = mpsc::channel();
            let commands = start(settings(port, "test-secret"), send);
            let status = loop {
                match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                    Event::Coding(found) => break found,
                    Event::Finished(message) => panic!("{message}"),
                    _ => {}
                }
            };
            (commands, receive, status)
        };
        // Runs a tool; returns its outcome, the statuses sent and whether a
        // restart was asked.
        let run = |commands: &async_mpsc::UnboundedSender<Command>,
                   receive: &mpsc::Receiver<Event>,
                   action: bench::Action| {
            commands
                .send(Command::Bench {
                    action,
                    test_app: None,
                })
                .unwrap();
            let (mut statuses, mut restart) = (Vec::new(), false);
            loop {
                match receive.recv_timeout(Duration::from_secs(60)).unwrap() {
                    Event::Coding(status) => statuses.push(status),
                    Event::RestartNeeded => restart = true,
                    Event::BenchFinished { ok, message } => {
                        return (ok, message, statuses, restart);
                    }
                    Event::Finished(message) => panic!("{message}"),
                    _ => {}
                }
            }
        };

        // Writes off: a Supra reads as not coded, nothing is offered, and
        // neither tool touches the coding or the backup.
        set("REMOTE_HMI=NICHT_AKTIV\nA4A=NICHT_AKTIV\nA4A_REMOTE_APPS=NICHT_AKTIV\nA4A_XL=AKTIV\n");
        let (commands, receive, status) = connect();
        assert_eq!(
            status,
            coding::Status {
                known: true,
                coded: false,
                codable: false,
                restorable: false,
                changed: false
            }
        );
        let before = sorted();
        for action in [bench::Action::CodeForApps, bench::Action::RestoreCoding] {
            let restore = action == bench::Action::RestoreCoding;
            let (ok, message, statuses, restart) = run(&commands, &receive, action);
            assert!(!ok && !restart && statuses.is_empty(), "{message}");
            assert_eq!(message, coding::writes_off(restore));
            assert_eq!(sorted(), before, "no write while coding writes are off");
            assert!(!backup.parent().unwrap().exists(), "no backup either");
        }
        commands.send(Command::Disconnect).unwrap();
        // A head unit the installer coded before: still nothing to press, and a
        // note to check the coding.
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::write(&backup, "setc REMOTE_HMI=NICHT_AKTIV\n").unwrap();
        let port = serve_target(0, None, Some(target.clone()), Algorithm::Ed25519);
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        let mut notes = Vec::new();
        let status = loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::Coding(found) => break found,
                Event::Note(note) => notes.push(note),
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        };
        assert!(status.changed && !status.codable && !status.restorable);
        loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::Note(note) if note.contains("not coded for apps") => {
                    assert!(note.contains(coding::GUIDANCE), "{note}");
                    break;
                }
                Event::Note(note) => notes.push(note),
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert!(notes.iter().any(|note| note == coding::CHECK), "{notes:?}");
        let (ok, message, _, _) = run(&commands, &receive, bench::Action::RestoreCoding);
        assert!(!ok && message == coding::writes_off(true), "{message}");
        assert_eq!(sorted(), before);
        assert!(backup.exists(), "the backup stays for the owner's check");
        // The owner checked the coding: Coding checked, with writes still off,
        // deletes the installer's backup folder and nothing else, the coding
        // shell only reads, and the coding is read again without the note.
        let keep = [
            dir.join("root").join("keep"),
            dir.join("Plugins").join("keep"),
            dir.join("keep"),
        ];
        for file in &keep {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "keep").unwrap();
        }
        let shell_log = dir.join("values.log");
        std::fs::write(&shell_log, "").unwrap();
        let (ok, message, statuses, restart) =
            run(&commands, &receive, bench::Action::CodingChecked);
        assert!(ok && !restart, "{message}");
        assert_eq!(message, bench::done(&bench::Action::CodingChecked, 0));
        assert_eq!(
            statuses.last(),
            Some(&coding::Status {
                known: true,
                coded: false,
                codable: false,
                restorable: false,
                changed: false
            })
        );
        assert!(!backup.parent().unwrap().exists());
        assert_eq!(sorted(), before, "the coding did not change");
        for file in &keep {
            assert_eq!(std::fs::read_to_string(file).unwrap(), "keep", "{file:?}");
        }
        let shell_commands = std::fs::read_to_string(&shell_log).unwrap();
        assert!(
            !shell_commands.is_empty()
                && shell_commands
                    .lines()
                    .all(|line| line == "dumpc" || line == "exit"),
            "{shell_commands}"
        );
        // Code for apps and Restore coding stay refused.
        for action in [bench::Action::CodeForApps, bench::Action::RestoreCoding] {
            let restore = action == bench::Action::RestoreCoding;
            let (ok, message, _, _) = run(&commands, &receive, action);
            assert!(!ok && message == coding::writes_off(restore), "{message}");
        }
        // Nothing left to remove: still done.
        let (ok, message, _, _) = run(&commands, &receive, bench::Action::CodingChecked);
        assert!(ok, "{message}");
        assert_eq!(sorted(), before);
        commands.send(Command::Disconnect).unwrap();
        // The next Connect, from this computer or a phone: no note.
        let port = serve_target(0, None, Some(target.clone()), Algorithm::Ed25519);
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        let mut notes = Vec::new();
        loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::Coding(status) => assert!(!status.changed),
                Event::Note(note) if note.contains("not coded for apps") => break,
                Event::Note(note) => notes.push(note),
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert!(!notes.iter().any(|note| note == coding::CHECK), "{notes:?}");
        commands.send(Command::Disconnect).unwrap();
        for file in &keep {
            std::fs::remove_file(file).unwrap();
        }

        // The write path, for when a car proves it.
        writes.set(true);
        // A Supra: all three off.
        let (commands, receive, status) = connect();
        assert_eq!(
            status,
            coding::Status {
                known: true,
                coded: false,
                codable: true,
                restorable: false,
                changed: false
            }
        );
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::write(&backup, "setc REMOTE_HMI=NICHT_AKTIV\n").unwrap();
        let before = sorted();
        let (ok, _, _, restart) = run(&commands, &receive, bench::Action::CodeForApps);
        assert!(!ok && !restart);
        assert_eq!(sorted(), before, "no write with an incomplete backup");
        std::fs::remove_file(&backup).unwrap();
        let (ok, message, statuses, restart) = run(&commands, &receive, bench::Action::CodeForApps);
        assert!(ok && restart, "{message}");
        assert!(message.starts_with("Coded for apps"), "{message}");
        assert_eq!(
            statuses.last(),
            Some(&coding::Status {
                known: true,
                coded: true,
                codable: false,
                restorable: true,
                changed: true
            })
        );
        assert_eq!(
            sorted(),
            "A4A=AKTIV A4A_REMOTE_APPS=AKTIV A4A_XL=AKTIV REMOTE_HMI=AKTIV"
        );
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "setc REMOTE_HMI=NICHT_AKTIV\nsetc A4A=NICHT_AKTIV\nsetc A4A_REMOTE_APPS=NICHT_AKTIV\n"
        );
        // Coded already: nothing written, no restart.
        let (ok, message, _, restart) = run(&commands, &receive, bench::Action::CodeForApps);
        assert!(
            ok && !restart && message.starts_with("Already coded"),
            "{message}"
        );
        // A dealer puts the factory values back: coding again keeps the first backup.
        set("REMOTE_HMI=NICHT_AKTIV\nA4A=NICHT_AKTIV\nA4A_REMOTE_APPS=NICHT_AKTIV\nA4A_XL=AKTIV\n");
        let (ok, message, _, _) = run(&commands, &receive, bench::Action::CodeForApps);
        assert!(ok, "{message}");
        assert!(
            std::fs::read_to_string(&backup)
                .unwrap()
                .contains("REMOTE_HMI=NICHT_AKTIV")
        );
        // Restore puts the values found back and deletes the backup.
        let (ok, message, statuses, restart) =
            run(&commands, &receive, bench::Action::RestoreCoding);
        assert!(
            ok && restart && message.starts_with("Coding restored"),
            "{message}"
        );
        assert_eq!(
            sorted(),
            "A4A=NICHT_AKTIV A4A_REMOTE_APPS=NICHT_AKTIV A4A_XL=AKTIV REMOTE_HMI=NICHT_AKTIV"
        );
        assert!(!backup.parent().unwrap().exists());
        assert_eq!(
            statuses.last(),
            Some(&coding::Status {
                known: true,
                coded: false,
                codable: true,
                restorable: false,
                changed: false
            })
        );
        let (ok, message, _, _) = run(&commands, &receive, bench::Action::RestoreCoding);
        assert!(
            !ok && message.starts_with("There is no saved coding"),
            "{message}"
        );
        commands.send(Command::Disconnect).unwrap();

        // A BMW with A4A on: only the two others change, and only they come back.
        set("REMOTE_HMI=NICHT_AKTIV\nA4A=AKTIV\nA4A_REMOTE_APPS=nicht_aktiv\n");
        let (commands, receive, status) = connect();
        assert!(status.codable && !status.coded);
        let (ok, message, _, _) = run(&commands, &receive, bench::Action::CodeForApps);
        assert!(ok, "{message}");
        assert_eq!(sorted(), "A4A=AKTIV A4A_REMOTE_APPS=aktiv REMOTE_HMI=AKTIV");
        let (ok, message, _, _) = run(&commands, &receive, bench::Action::RestoreCoding);
        assert!(ok, "{message}");
        assert_eq!(
            sorted(),
            "A4A=AKTIV A4A_REMOTE_APPS=nicht_aktiv REMOTE_HMI=NICHT_AKTIV"
        );
        commands.send(Command::Disconnect).unwrap();

        // A value the installer does not know is never written.
        set("REMOTE_HMI=0x01\nA4A=NICHT_AKTIV\nA4A_REMOTE_APPS=NICHT_AKTIV\n");
        let (commands, receive, status) = connect();
        assert!(status.known && !status.codable && !status.coded);
        let (ok, message, _, restart) = run(&commands, &receive, bench::Action::CodeForApps);
        assert!(
            !ok && !restart && message.contains("does not change"),
            "{message}"
        );
        assert!(!backup.exists());
        assert_eq!(
            sorted(),
            "A4A=NICHT_AKTIV A4A_REMOTE_APPS=NICHT_AKTIV REMOTE_HMI=0x01"
        );
        commands.send(Command::Disconnect).unwrap();

        // No coding shell: the coding is unknown and nothing is offered.
        let port = serve_target(
            0,
            None,
            Some(ShellTarget {
                coding: None,
                ..target.clone()
            }),
            Algorithm::Ed25519,
        );
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::Coding(status) => {
                    assert_eq!(status, coding::Status::default());
                    break;
                }
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        let (ok, message, _, _) = run(&commands, &receive, bench::Action::CodeForApps);
        assert!(
            !ok && message.contains("not on this head unit"),
            "{message}"
        );
        commands.send(Command::Disconnect).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An sshd as old as the NBT-EVO's: AAD's OpenSSH command needs
    /// `HostKeyAlgorithms=+ssh-rsa -m hmac-sha1`, so the server predates
    /// rsa-sha2 and hmac-sha2 (OpenSSH < 5.9) and has no curve25519/ECDH key
    /// exchange. Group exchange is the only overlap with a modern client, and
    /// such a server answers it with the 2048-bit group 14. OpenSSH accepts
    /// groups from 2048 bits; russh's default minimum is 3072, which failed
    /// the handshake ("SSH connection or host verification failed").
    #[cfg(unix)]
    #[test]
    fn connects_to_a_legacy_sshd() {
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                // An unoptimised RSA key generation takes 1 to 15 s or more:
                // before the port is sent, so the client's waits never include it.
                let key =
                    PrivateKey::random(&mut rand::rng(), Algorithm::Rsa { hash: None }).unwrap();
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                send.send(listener.local_addr().unwrap().port()).unwrap();
                let config = server::Config {
                    keys: vec![key],
                    preferred: Preferred {
                        kex: Cow::Owned(vec![
                            russh::kex::DH_GEX_SHA256,
                            russh::kex::DH_GEX_SHA1,
                            russh::kex::DH_G14_SHA1,
                            russh::kex::DH_G1_SHA1,
                        ]),
                        key: Cow::Owned(vec![Algorithm::Rsa { hash: None }]),
                        mac: Cow::Owned(vec![mac::HMAC_SHA1]),
                        cipher: Cow::Owned(vec![russh::cipher::AES_128_CTR]),
                        ..Preferred::default()
                    },
                    auth_rejection_time: Duration::ZERO,
                    auth_rejection_time_initial: Some(Duration::ZERO),
                    ..Default::default()
                };
                let _ = tokio::time::timeout(
                    Duration::from_secs(30),
                    TestServer {
                        response: 0,
                        role: ServerRole::Omap,
                        upload: None,
                        install_path: None,
                        native: None,
                        shell: None,
                        legacy_gex: true,
                        remounted: false,
                        screen_off: false,
                        pairing: None,
                    }
                    .run_on_socket(Arc::new(config), &listener),
                )
                .await;
            });
        });
        let port = receive.recv_timeout(Duration::from_secs(120)).unwrap();
        let (commands, _receive) = connect_trusted(port);
        commands.send(Command::Disconnect).unwrap();
    }

    /// The iDrive restart takes SSH down: no answer means it is under way, and
    /// the installer disconnects. A refusal is reported and the link stays.
    #[cfg(unix)]
    #[test]
    fn restart_disconnects_unless_refused() {
        let port = serve_target(0, None, None, Algorithm::Ed25519);
        let (commands, receive) = connect_trusted(port);
        let started = std::time::Instant::now();
        let (ok, message, _) =
            bench_result(&commands, &receive, bench::Action::RestartIdrive, None);
        assert!(ok, "{message}");
        // Not the 20 s every car restart used to wait out.
        assert!(
            started.elapsed() < Duration::from_secs(RESTART_ANSWER_SECONDS + 3),
            "{:?}",
            started.elapsed()
        );
        loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::Finished(message) => {
                    assert!(
                        message.starts_with("Disconnected while iDrive restarts"),
                        "{message}"
                    );
                    break;
                }
                _ => {}
            }
        }

        // The channel closed with no exit status (the EntryNav2): under way as well.
        let port = serve_target(8, None, None, Algorithm::Ed25519);
        let (commands, receive) = connect_trusted(port);
        let (ok, message, _) =
            bench_result(&commands, &receive, bench::Action::RestartIdrive, None);
        assert!(ok, "{message}");

        // The test machine has no OnOffDSICommander: the shell refuses at once.
        // The restart touches neither folder.
        let unused = std::env::temp_dir().join("nbt-restart-unused");
        let port = serve_target(
            0,
            None,
            Some(ShellTarget {
                root: unused.join("root"),
                plugins: unused.join("Plugins"),
                launcher: None,
                coding: None,
            }),
            Algorithm::Ed25519,
        );
        let (commands, receive) = connect_trusted(port);
        let (ok, message, _) =
            bench_result(&commands, &receive, bench::Action::RestartIdrive, None);
        assert!(!ok && message.contains("reported an error"), "{message}");
        let (ok, _, _) = bench_result(&commands, &receive, bench::Action::RestartIdrive, None);
        assert!(!ok);
        commands.send(Command::Disconnect).unwrap();
    }

    #[test]
    fn a_restart_that_was_never_sent_is_not_under_way() {
        for error in [
            "timed out opening an SSH channel",
            "could not send the command: x",
            "timed out sending the command",
        ] {
            assert!(not_sent(error), "{error}");
        }
        for error in [
            "no end after 5 s (0 of 0 bytes sent)",
            "no answer to the command request; x",
            "the channel closed before the command started; x",
        ] {
            assert!(!not_sent(error), "{error}");
        }
    }

    /// Older notes recorded a DSA (ssh-dss) host key; keep accepting it.
    #[cfg(unix)]
    #[test]
    fn connects_to_a_dsa_host_key() {
        let port = serve_target(0, None, None, Algorithm::Dsa);
        let (commands, _receive) = connect_trusted(port);
        commands.send(Command::Disconnect).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn test_tools_run_their_commands_over_ssh() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!(
            "nbt-bench-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = base.join("root");
        let plugins = base.join("Plugins");
        for part in [
            "",
            "apps",
            "data",
            "state",
            "state/manager",
            "trust",
            "trust/apps",
            "trust/keys",
            "manager",
        ] {
            std::fs::create_dir_all(root.join(part)).unwrap();
            std::fs::set_permissions(root.join(part), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        std::fs::create_dir_all(plugins.join("NbtManager")).unwrap();
        std::fs::write(plugins.join("NbtManager/libNbtManager.so"), b"plugin").unwrap();
        std::fs::create_dir_all(plugins.join("Other")).unwrap();
        let launcher = std::env::var_os("NBT_TEST_LAUNCHER_HOST").map(PathBuf::from);
        let port = serve_target(
            0,
            None,
            Some(ShellTarget {
                root: root.clone(),
                plugins: plugins.clone(),
                launcher: launcher.clone(),
                coding: None,
            }),
            Algorithm::Ed25519,
        );
        let (commands, receive) = connect_trusted(port);
        let manager = root.join("manager");
        let run = |action| bench_result(&commands, &receive, action, None);

        let (ok, message, _) = run(bench::Action::FetchLog);
        assert!(!ok && message.contains("no debug log"), "{message}");
        assert!(run(bench::Action::LogOn).0);
        let mode = std::fs::metadata(manager.join("debug.log"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::write(manager.join("debug.log.1"), b"older\n").unwrap();
        std::fs::write(manager.join("debug.log"), b"newer\n").unwrap();
        let (ok, message, log) = run(bench::Action::FetchLog);
        assert!(ok, "{message}");
        assert_eq!(log.unwrap(), b"older\nnewer\n");
        // Collect everything: this host lacks the head unit's tools (sloginfo,
        // pidin, audioconn); their sections say so and the others still run.
        let (ok, message, report) = run(bench::Action::CollectAll);
        assert!(ok, "{message}");
        let report = String::from_utf8_lossy(&report.unwrap()).into_owned();
        for section in crate::collect::sections(&unit::EVO) {
            assert!(
                report.contains(&format!("===== {} =====", section.name)),
                "{report}"
            );
        }
        assert!(report.contains("===== debug log =====\n$ cat "), "{report}");
        assert!(report.contains("debug.log 2>/dev/null; exit 0\nolder\nnewer\n----- exit 0 -----"));
        let audio = report
            .split("===== audio connections =====")
            .nth(1)
            .unwrap();
        assert!(
            !audio
                .split("=====")
                .next()
                .unwrap()
                .contains("----- exit 0 -----")
        );
        assert!(
            message.contains(&format!("Collected {} bytes", report.len())),
            "{message}"
        );
        assert!(manager.join("debug.log").exists() && manager.join("debug.log.1").exists());
        assert!(run(bench::Action::LogOff).0);
        assert!(!manager.join("debug.log").exists() && !manager.join("debug.log.1").exists());
        // This host has no sloginfo: the failure is reported and nothing is saved.
        let (ok, message, log) = run(bench::Action::FetchSystemLog);
        assert!(!ok && message.contains("reported an error"), "{message}");
        assert!(log.is_none());

        let config = "NBTCTL1\nrelease=1\n".to_owned();
        assert!(run(bench::Action::WriteConfig(config.clone())).0);
        assert_eq!(
            std::fs::read_to_string(manager.join("controller.conf")).unwrap(),
            config
        );
        let mode = std::fs::metadata(manager.join("controller.conf"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let (ok, message, _) = run(bench::Action::WriteConfig("x=1\n".into()));
        assert!(!ok && message.contains("NBTCTL1"), "{message}");
        assert_eq!(
            std::fs::read_to_string(manager.join("controller.conf")).unwrap(),
            config
        );
        assert!(run(bench::Action::RemoveConfig).0);
        assert!(!manager.join("controller.conf").exists());

        let (ok, message, _) = run(bench::Action::ProvisionTestApp);
        assert!(
            !ok && message.contains("no embedded test application"),
            "{message}"
        );
        // With launcher-host and a package (set by the kit build), provision for real.
        if let (Some(_), Some(package), Some(key)) = (
            &launcher,
            std::env::var_os("NBT_TEST_PROVISION_PACKAGE"),
            std::env::var_os("NBT_TEST_PROVISION_KEY"),
        ) {
            let package: &'static [u8] =
                Box::leak(std::fs::read(package).unwrap().into_boxed_slice());
            let key: &'static [u8] = Box::leak(std::fs::read(key).unwrap().into_boxed_slice());
            let app = TestApp {
                package,
                key,
                compatibility: std::env::var("NBT_TEST_PROVISION_COMPAT").unwrap(),
                sha256: crate::release::hash_hex(package),
            };
            let (ok, message, _) = bench_result(
                &commands,
                &receive,
                bench::Action::ProvisionTestApp,
                Some(app.clone()),
            );
            assert!(ok, "{message}");
            assert!(
                root.join("apps/test/bin/app").exists()
                    && root.join("trust/apps/test.conf").exists()
            );
            let (ok, message, _) = bench_result(
                &commands,
                &receive,
                bench::Action::ProvisionTestApp,
                Some(app),
            );
            assert!(!ok && message.contains("already installed"), "{message}");
        }

        // Read-only until the removal's own remount, as in the car.
        std::fs::set_permissions(&plugins, std::fs::Permissions::from_mode(0o555)).unwrap();
        let (ok, message, _) = run(bench::Action::RemoveAll);
        assert!(ok, "{message}");
        assert!(
            !root.exists()
                && !plugins.join("NbtManager").exists()
                && plugins.join("Other").exists()
        );
        assert_eq!(
            std::fs::metadata(&plugins).unwrap().permissions().mode() & 0o777,
            0o555
        );
        set_mode(&plugins, 0o755);
        let (ok, message, _) = run(bench::Action::LogOn);
        assert!(!ok && message.contains("not installed"), "{message}");
        commands.send(Command::Disconnect).unwrap();
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn probe_parser_classifies_omap_jacinto_other_and_rejects_invalid() {
        let out = |stdout: &[u8], exit: Option<u32>, truncated: bool| Output {
            exit,
            signal: None,
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
            truncated,
        };
        assert_eq!(
            parse_probe(&out(b"QNX\nhu-omap\ndirect\n", Some(0), false)),
            Probe::HmiDirect {
                node: "hu-omap".into()
            }
        );
        assert_eq!(
            parse_probe(&out(b"QNX\r\nhu-jacinto\r\nhu-omap\r\n", Some(0), false)),
            Probe::ViaOmap {
                node: "hu-jacinto".into()
            }
        );
        assert_eq!(
            parse_probe(&out(b"QNX\nhu-jacinto\nother\n", Some(0), false)),
            Probe::OtherQnx {
                node: "hu-jacinto".into()
            }
        );
        assert_eq!(
            parse_probe(&out(b"Linux\nhu-omap\ndirect\n", Some(0), false)),
            Probe::Unsupported
        );
        assert_eq!(
            parse_probe(&out(b"QNX\nhu-omap\ndirect\n", Some(1), false)),
            Probe::Unsupported
        );
        assert_eq!(
            parse_probe(&out(b"QNX\nhu-omap\ndirect\n", Some(0), true)),
            Probe::Unsupported
        );
        assert_eq!(
            parse_probe(&out(b"QNX\nhu omap\ndirect\n", Some(0), false)),
            Probe::Unsupported
        );
        assert_eq!(
            parse_probe(&out(b"QNX\n\ndirect\n", Some(0), false)),
            Probe::Unsupported
        );
        assert_eq!(
            parse_probe(&out(b"QNX\nhu-omap\ndirect\nextra\n", Some(0), false)),
            Probe::Unsupported
        );
    }

    #[test]
    fn multi_host_discovery_prefers_hu_omap_over_hu_jacinto() {
        let jacinto_port = serve_role(
            6,
            ServerRole::Jacinto {
                omap_reachable: true,
            },
            None,
            None,
            Algorithm::Ed25519,
        );
        let omap_port = serve(6);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let (send, receive) = mpsc::channel();
            let (_cmd_send, mut cmd_recv) = async_mpsc::unbounded_channel();
            let (host, link, probe) = connect_candidates(
                vec![
                    ("127.0.0.1".into(), jacinto_port, None),
                    ("127.0.0.1".into(), omap_port, None),
                ],
                &ConnectOptions {
                    user: "root",
                    password: "test-secret",
                    config: ssh_config(),
                    events: &send,
                    base: 0,
                    count: 3,
                    discovered: true,
                },
                &mut cmd_recv,
            )
            .await
            .unwrap();
            assert_eq!(host, "127.0.0.1");
            assert!(!link.on_omap);
            assert_eq!(
                probe,
                Probe::HmiDirect {
                    node: "hu-omap".into()
                }
            );
            let events: Vec<_> = receive.try_iter().collect();
            assert!(events.iter().any(|event| matches!(
                event,
                Event::Detail(text) if text.contains("is hu-jacinto (not the HMI processor)")
            )));
            assert!(events.iter().any(|event| matches!(
                event,
                Event::Note(text) if text == "Using 127.0.0.1 (hu-omap)."
            )));
            let sha = crate::release::hash_hex(b"test-release");
            install(
                &link,
                &unit::EVO,
                b"test-launcher",
                b"test-release",
                b"key",
                &sha,
                "demo-1",
                &send,
            )
            .await
            .unwrap();
            disconnect_quietly(link).await;
        });
    }

    #[test]
    fn multi_host_discovery_falls_back_to_hu_jacinto_omap_hop() {
        let other_port = serve_role(
            6,
            ServerRole::OtherQnx("kombi"),
            None,
            None,
            Algorithm::Ed25519,
        );
        let jacinto_port = serve_role(
            6,
            ServerRole::Jacinto {
                omap_reachable: true,
            },
            None,
            None,
            Algorithm::Ed25519,
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let (send, _receive) = mpsc::channel();
            let (_cmd_send, mut cmd_recv) = async_mpsc::unbounded_channel();
            let (_host, mut link, probe) = connect_candidates(
                vec![
                    ("127.0.0.1".into(), other_port, None),
                    ("127.0.0.1".into(), jacinto_port, None),
                ],
                &ConnectOptions {
                    user: "root",
                    password: "test-secret",
                    config: ssh_config(),
                    events: &send,
                    base: 0,
                    count: 3,
                    discovered: true,
                },
                &mut cmd_recv,
            )
            .await
            .unwrap();
            assert_eq!(
                probe,
                Probe::ViaOmap {
                    node: "hu-jacinto".into()
                }
            );
            link.on_omap = true;
            assert_eq!(
                probe_target(&link, &send).await,
                Probe::HmiDirect {
                    node: "hu-omap".into()
                }
            );
            let sha = crate::release::hash_hex(b"test-release");
            install(
                &link,
                &unit::EVO,
                b"test-launcher",
                b"test-release",
                b"key",
                &sha,
                "demo-1",
                &send,
            )
            .await
            .unwrap();
            disconnect_quietly(link).await;
        });
    }

    #[cfg(unix)]
    #[test]
    fn direct_connection_to_hu_jacinto_hops_to_hu_omap_for_install_and_tools() {
        use std::os::unix::fs::PermissionsExt;
        // 1. Install on hu-jacinto hops through `on -f hu-omap`.
        let port = serve_role(
            6,
            ServerRole::Jacinto {
                omap_reachable: true,
            },
            None,
            None,
            Algorithm::Ed25519,
        );
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        let mut saw_hop_note = false;
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::Note(text)
                    if text.contains("Connected to hu-jacinto")
                        && text.contains("running commands on hu-omap.") =>
                {
                    saw_hop_note = true;
                }
                Event::Target(ok) => {
                    assert!(ok);
                    break;
                }
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert!(saw_hop_note);
        commands
            .send(Command::Install {
                unit: &unit::EVO,
                launcher: b"test-launcher",
                release: b"test-release",
                key: b"key",
                sha256: crate::release::hash_hex(b"test-release"),
                compatibility: "demo-1".into(),
            })
            .unwrap();
        loop {
            match next(&receive) {
                Event::Message(_) | Event::Progress { .. } => {}
                Event::RestartNeeded => {}
                Event::InstallFinished(success) => {
                    assert!(success);
                    break;
                }
                _ => panic!("unexpected event during hopped install"),
            }
        }
        commands.send(Command::Disconnect).unwrap();
        assert!(matches!(next(&receive), Event::Finished(_)));

        // 2. CollectAll, LogOn, and Coding tools also hop cleanly via `on -f hu-omap`.
        let dir = std::env::temp_dir().join(format!(
            "nbt-jacinto-tools-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("root");
        let plugins = dir.join("Plugins");
        std::fs::create_dir_all(root.join("manager")).unwrap();
        std::fs::create_dir_all(root.join("state/manager")).unwrap();
        std::fs::create_dir_all(root.join("apps")).unwrap();
        std::fs::create_dir_all(&plugins).unwrap();
        let values = dir.join("values");
        std::fs::write(
            &values,
            "REMOTE_HMI=NICHT_AKTIV\nA4A=NICHT_AKTIV\nA4A_REMOTE_APPS=NICHT_AKTIV\n",
        )
        .unwrap();
        let shell = dir.join("sysetshellevo");
        std::fs::write(
            &shell,
            format!(
                r##"#!/bin/sh
values={values}
: > "$values.marks"
while read -r command rest; do
  printf '\nsyset:>'
  case "$command" in
    dumpc) value=$(sed -n "s/^$rest=//p" "$values")
      if [ -n "$value" ]; then echo "setc $rest=$value"; else echo "#ERROR:ERRCLN_FAILED_DUMPCB $rest"; fi ;;
    setc) echo "$rest" >> "$values.marks"; echo "#SET RESULT: SUCCESS" ;;
    store) while IFS== read -r name value; do
        grep -v "^$name=" "$values" > "$values.new"; echo "$name=$value" >> "$values.new"; mv "$values.new" "$values"
      done < "$values.marks"; : > "$values.marks"; echo "#SET RESULT: SUCCESS" ;;
    exit) exit 0 ;;
  esac
done
"##,
                values = values.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let port = serve_role(
            0,
            ServerRole::Jacinto {
                omap_reachable: true,
            },
            None,
            Some(ShellTarget {
                root: root.clone(),
                plugins,
                launcher: None,
                coding: Some(shell),
            }),
            Algorithm::Ed25519,
        );
        let (commands, receive) = connect_trusted(port);
        assert!(bench_result(&commands, &receive, bench::Action::LogOn, None).0);
        let (ok, message, report) =
            bench_result(&commands, &receive, bench::Action::CollectAll, None);
        assert!(ok, "{message}");
        let report = String::from_utf8_lossy(&report.unwrap()).into_owned();
        assert!(report.contains("===== debug log ====="), "{report}");
        // The coding write path (off as built, coding.rs) reaches hu-omap too.
        let writes = coding::test_writes::hold(true);
        let (ok, message, _) = bench_result(&commands, &receive, bench::Action::CodeForApps, None);
        drop(writes);
        assert!(ok, "{message}");
        assert!(
            std::fs::read_to_string(&values)
                .unwrap()
                .contains("REMOTE_HMI=AKTIV")
        );
        // Coding checked (writes off) removes that backup there too.
        let writes = coding::test_writes::hold(false);
        assert!(root.with_extension("coding").join("backup").exists());
        let (ok, message, _) =
            bench_result(&commands, &receive, bench::Action::CodingChecked, None);
        drop(writes);
        assert!(ok, "{message}");
        assert!(!root.with_extension("coding").exists());
        commands.send(Command::Disconnect).unwrap();
        assert!(matches!(next(&receive), Event::Finished(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hu_jacinto_without_reachable_omap_fails_closed() {
        let port = serve_role(
            6,
            ServerRole::Jacinto {
                omap_reachable: false,
            },
            None,
            None,
            Algorithm::Ed25519,
        );
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        let mut saw_note = false;
        loop {
            match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
                Event::Note(text)
                    if text.contains("hu-jacinto")
                        && text.contains("hu-omap) is not reachable over Qnet") =>
                {
                    saw_note = true;
                }
                Event::Target(ok) => {
                    assert!(!ok);
                    break;
                }
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        }
        assert!(saw_note);
        commands.send(Command::Disconnect).unwrap();
        assert!(matches!(next(&receive), Event::Finished(_)));
    }

    #[cfg(unix)]
    #[test]
    fn third_party_plugins_are_detected_and_removed_over_ssh() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!(
            "nbt-third-party-ssh-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let plugins = base.join("Plugins");
        let var_plugins = root.with_extension("var-plugins");
        let opt_aa = root.with_extension("opt-aa");
        let var_aa = root.with_extension("var-aa");
        let var_nbtapp = root.with_extension("var-nbtapp");
        for path in [
            &root,
            &plugins.join("NbtManager"),
            &plugins.join("NbtAad"),
            &var_plugins.join("Other"),
            &opt_aa,
            &var_aa,
            &var_nbtapp,
        ] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(
            plugins.join("NbtAad/NbtAad.manifest"),
            "<plugin><pluginAppConnector><id>210</id></pluginAppConnector></plugin>",
        )
        .unwrap();
        std::fs::write(
            plugins.join("NbtAad/NbtAad.xml"),
            "<pluginApps><pluginApp entryButtonFocusID=\"32752\"/></pluginApps>",
        )
        .unwrap();
        std::fs::write(
            var_plugins.join("Other/Other.manifest"),
            "<plugin><pluginAppConnector><id>220</id></pluginAppConnector></plugin>",
        )
        .unwrap();
        std::fs::write(
            var_plugins.join("Other/Other.xml"),
            "<pluginApps><pluginApp entryButtonFocusID=\"32755\"/></pluginApps>",
        )
        .unwrap();
        // Start read-only like /opt/hmi/ID5/data/ro/Plugins after boot.
        set_mode(&plugins, 0o555);

        let port = serve_target(
            0,
            None,
            Some(ShellTarget {
                root: root.clone(),
                plugins: plugins.clone(),
                launcher: None,
                coding: None,
            }),
            Algorithm::Ed25519,
        );
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        let status = loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::ThirdParty(found) => break found,
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        };
        assert!(status.known);
        assert_eq!(status.items.len(), 3);
        let aad = status
            .items
            .iter()
            .find(|item| item.id == "plugin:ro:NbtAad")
            .unwrap();
        assert!(aad.runtime_conflict && aad.needs_remount && aad.needs_restart);
        assert_eq!(aad.paths.len(), 3);
        let other = status
            .items
            .iter()
            .find(|item| item.id == "plugin:var:Other")
            .unwrap();
        assert!(other.id_conflict && !other.needs_remount && other.needs_restart);
        let nbtapp = status
            .items
            .iter()
            .find(|item| item.id == "companion:nbtapp")
            .unwrap();
        assert!(nbtapp.stop_agent && !nbtapp.needs_remount && !nbtapp.needs_restart);

        // Removing companion:nbtapp does not need a restart or remount.
        commands
            .send(Command::Bench {
                action: bench::Action::RemoveThirdParty("companion:nbtapp".into()),
                test_app: None,
            })
            .unwrap();
        let mut restart = false;
        let mut latest = None;
        let ok = loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::ThirdParty(found) => latest = Some(found),
                Event::RestartNeeded => restart = true,
                Event::BenchFinished { ok, .. } => break ok,
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        };
        assert!(ok && !restart);
        assert!(!var_nbtapp.exists());
        assert_eq!(latest.unwrap().items.len(), 2);

        // Removing plugin:ro:NbtAad remounts writable, deletes AAD + companions,
        // keeps NbtManager untouched, remounts read-only, and asks for restart.
        commands
            .send(Command::Bench {
                action: bench::Action::RemoveThirdParty("plugin:ro:NbtAad".into()),
                test_app: None,
            })
            .unwrap();
        let mut restart = false;
        let mut latest = None;
        let ok = loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::ThirdParty(found) => latest = Some(found),
                Event::RestartNeeded => restart = true,
                Event::BenchFinished { ok, .. } => break ok,
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        };
        assert!(ok && restart);
        assert!(!plugins.join("NbtAad").exists());
        assert!(!opt_aa.exists() && !var_aa.exists());
        assert!(plugins.join("NbtManager").exists());
        assert_eq!(
            std::fs::metadata(&plugins).unwrap().permissions().mode() & 0o777,
            0o555
        );
        assert_eq!(latest.unwrap().items.len(), 1);

        set_mode(&plugins, 0o755);
        commands.send(Command::Disconnect).unwrap();
        assert!(matches!(next(&receive), Event::Finished(_)));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn clean_third_party_removes_nbtapps_and_plugins_in_one_pass_over_ssh() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!(
            "nbt-clean-third-party-ssh-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let plugins = base.join("Plugins");
        let var_plugins = root.with_extension("var-plugins");
        let opt_aa = root.with_extension("opt-aa");
        let var_aa = root.with_extension("var-aa");
        let var_nbtapp = root.with_extension("var-nbtapp");
        for path in [
            &root,
            &plugins.join("NbtManager"),
            &plugins.join("NbtAad"),
            &var_plugins.join("NbtApp"),
            &var_plugins.join("MenuTweaks"),
            &opt_aa,
            &var_aa,
            &var_nbtapp.join("agent"),
        ] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(var_nbtapp.join("agent/nbtagent"), b"agent").unwrap();
        std::fs::write(
            plugins.join("NbtAad/NbtAad.manifest"),
            "<plugin><pluginAppConnector><id>210</id></pluginAppConnector></plugin>",
        )
        .unwrap();
        std::fs::write(
            var_plugins.join("NbtApp/NbtApp.manifest"),
            "<plugin><pluginAppConnector><id>211</id></pluginAppConnector></plugin>",
        )
        .unwrap();
        std::fs::write(
            var_plugins.join("MenuTweaks/MenuTweaks.manifest"),
            "<plugin><pluginAppConnector><id>299</id></pluginAppConnector></plugin>",
        )
        .unwrap();
        set_mode(&plugins, 0o555);

        let port = serve_target(
            0,
            None,
            Some(ShellTarget {
                root: root.clone(),
                plugins: plugins.clone(),
                launcher: None,
                coding: None,
            }),
            Algorithm::Ed25519,
        );
        let (send, receive) = mpsc::channel();
        let commands = start(settings(port, "test-secret"), send);
        let status = loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::ThirdParty(found) => break found,
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        };
        let ids: Vec<String> = third_party::cleanup_candidates(&status)
            .into_iter()
            .map(|item| item.id.clone())
            .collect();
        assert_eq!(
            ids,
            vec![
                "plugin:ro:NbtAad",
                "plugin:var:MenuTweaks",
                "plugin:var:NbtApp",
            ]
        );

        commands
            .send(Command::Bench {
                action: bench::Action::CleanThirdParty(ids),
                test_app: None,
            })
            .unwrap();
        let mut restart = false;
        let mut latest = None;
        let ok = loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::ThirdParty(found) => latest = Some(found),
                Event::RestartNeeded => restart = true,
                Event::BenchFinished { ok, .. } => break ok,
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        };
        assert!(ok && restart);
        assert!(!plugins.join("NbtAad").exists());
        assert!(!var_plugins.join("NbtApp").exists());
        assert!(!var_plugins.join("MenuTweaks").exists());
        assert!(!opt_aa.exists() && !var_aa.exists() && !var_nbtapp.exists());
        assert!(plugins.join("NbtManager").exists());
        assert_eq!(
            std::fs::metadata(&plugins).unwrap().permissions().mode() & 0o777,
            0o555
        );
        assert!(latest.unwrap().items.is_empty());

        set_mode(&plugins, 0o755);
        commands.send(Command::Disconnect).unwrap();
        assert!(matches!(next(&receive), Event::Finished(_)));
        let _ = std::fs::remove_dir_all(&base);
    }
}
