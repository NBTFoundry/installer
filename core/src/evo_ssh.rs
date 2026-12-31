// SPDX-License-Identifier: MPL-2.0
//! Offline SSH unlock for the NBT EVO (007.xxx firmware).
//!
//! This is the fallback for when the online activation service cannot be
//! reached. It uses the head unit's own flash bootloader instead:
//!
//! - enter the bootloader (`10 03`, `31 01 0F0C 03`, `31 01 1003 01`,
//!   `10 02`),
//! - authenticate with BMW's 1024-bit L3 RSA key (`27 11`/`27 12`),
//! - write a no-signature WOODOO file-copy container with SWDL
//!   (`31 01 FF00`, `34`, `36`, `37`, `31 01 0202`),
//! - restart the head unit.
//!
//! The container is our inetd-only `starter.cfg`: `OPT_DEBUG` stays `STOP`,
//! while `devc-pty` (91) and `inetd` (92) move into the normal `ONOFF` run
//! package. After the restart stock `/etc/inetd.conf` starts sshd on 22 and
//! telnetd on 23 as root, with the head unit's root password. `qconn`,
//! `qnxcommd`, `srm` and the debug package stay off.
//!
//! This is a persistent flash write. It supports the NBT EVO 007.xxx family
//! (`007_001_016`, `030`, `039`, `049`, `051`); do not use it on 001_05x.
//!
//! Safety: the path fails closed. Before anything is erased, `flash_at` reads
//! the head unit's software build over the diagnostic link and refuses unless
//! it positively identifies a supported 007.xxx family (`identify_family`). A
//! write is reported successful only after `checkMemory` confirms the image;
//! if it does not, the transfer is retried while the bootloader session is
//! still open, and a write that cannot be verified is reported as a failure
//! that leaves the unit needing power and a retry — never as success.
//!
//! The desktop installer does not offer this path automatically: the only
//! identifier that names the 007-vs-001 family lives in
//! `/opt/sys/etc/nbt_version.txt`, reachable over SSH (i.e. only *after* this
//! unlock), so a pre-write diagnostic read cannot be relied on to tell a
//! supported 007.xxx unit from a 001_05x one on real hardware. The offer in
//! `ssh.rs` is therefore compiled out unless the `evo_offline_unlock` feature
//! is enabled; the guard here still runs for any direct caller and for tests.

use crate::{net, ssh::Event};
use num_bigint::BigUint;
use sha2::{Digest as _, Sha256};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, mpsc},
    time::Duration,
};
#[cfg(test)]
use tests::{OwnedReadHalf, OwnedWriteHalf};
#[cfg(not(test))]
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Mutex,
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};

pub const DIAG_PORT: u16 = 6801;
const TARGET: &str = "/fs/sda0/opt/sys/etc/starter.cfg";
const INETD_SHA256: &str = "bc00ac0153513ac098cdee0cc15655328af0d64e770576a0bc27cb8d2ffc888b";

const INETD_CONTAINER: &[u8] = include_bytes!("../assets/evo/inetd_starter.container");

const TESTER: u8 = 0xf4;
const ADDR_HU: u8 = 0x63;
const ADDR_FUNC: u8 = 0xdf;
const MAX_HSFZ_PAYLOAD: usize = 16 * 1024 * 1024;
const MAX_BLOCKSIZE: usize = 65521;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(6);
const RECV_TOTAL_MAX: Duration = Duration::from_secs(120);
const TP_PERIOD: Duration = Duration::from_secs(1);

const SID_ROUTINE: u8 = 0x31;
const RID_ERASE: u16 = 0xff00;
const RID_CHECKMEM: u16 = 0x0202;
const ERASE_METHOD_IE: u8 = 0x02;
const CHECK_METHOD_ICV: u8 = 0x12;
const ERASE_ACTIVATION: u8 = 0x06;
const ALFI: u8 = 0x44;
const SID_RD: u8 = 0x34;
const SID_TD: u8 = 0x36;
const SID_TX: u8 = 0x37;
const SID_SECACCESS: u8 = 0x27;
const SA_REQSEED: u8 = 0x11;
const SA_SENDKEY: u8 = 0x12;
const SID_WDBI: u8 = 0x2e;
const DID_FINGERPRINT: u16 = 0xf15a;

const EXT_SESSION: &[u8] = &[0x10, 0x03];
const PROG_SESSION: &[u8] = &[0x10, 0x02];
const HARD_RESET: &[u8] = &[0x11, 0x01];
const ENERGY_ON: &[u8] = &[0x31, 0x01, 0x0f, 0x0c, 0x03];
const ENERGY_OFF: &[u8] = &[0x31, 0x01, 0x0f, 0x0c, 0x00];
const DTC_OFF: &[u8] = &[0x85, 0x02];
const DTC_ON: &[u8] = &[0x85, 0x01];
// ISO 14229 disableRxAndTx. Do not use 28 01 01: it only disables TX.
const COMM_QUIET: &[u8] = &[0x28, 0x03, 0x01];
const COMM_NORMAL: &[u8] = &[0x28, 0x00, 0x01];
const EXT_SET_01: &[u8] = &[0x31, 0x01, 0x10, 0x03, 0x01];
const EXT_SET_OFF: &[u8] = &[0x31, 0x01, 0x10, 0x03, 0x00];
const ACT_APP_MODE: &[u8] = &[0x31, 0x01, 0x10, 0x0f];
const READ_ENERGY: &[u8] = &[0x22, 0x10, 0x0a];
const READ_EXTMODE: &[u8] = &[0x22, 0x10, 0x0e];
const READ_FTIMING: &[u8] = &[0x22, 0x25, 0x04];
const READ_RASS: &[u8] = &[0x22, 0xf1, 0x00];
const READ_ADS: &[u8] = &[0x22, 0xf1, 0x86];
const READ_VIN: &[u8] = &[0x22, 0xf1, 0x90];
// Software and hardware parts (the self test's `headunit` check reads the same
// DID). On the NBT EVO its answer lists the SVK package versions as ASCII
// `DDD_DDD_DDD` tokens (`007_030_001`, `001_056_001`, …): the leading group is
// the firmware family the flash container must match.
const READ_SWHW: &[u8] = &[0x22, 0xf1, 0x01];
const CHECK_PROG_DEPS: &[u8] = &[0x31, 0x01, 0xff, 0x01];

// BMW BTLD 00001FFD L3 key (RSA-1024, e = 3), the same public material
// Xayanix/nbt-evo-ssh-unlocker uses. Its public modulus is in NBTCarHU.
const L3_N_HEX: &str = "a7377db232dc7d2075623164169f63f483757727b62a3a55d302aef645995ff227de0736bdb43bbc7135a9d015a8824c4b44e7eb71453bf11f65b9f7befc89413f21e6061dbd4811cdd6284f2bcf1ebdd9651d0582990bdc68c940bbf912280f0f9a8072744c6d47ebcdb0d6d404381fb6372c891392f134bb454610a117abbb";
const L3_D_HEX: &str = "6f7a53cc21e8536af8ec20ed646a42a3024e4f6fcec6d18e8cac74a42e663ff6c53eaf79d3cd7d284b791be00e7056dd87834547a0d8d2a0bf9926a529fdb0d51627f63d4eb279e1faa034f18db8378355c67afc978f7a1df64aad89710426301f144b6bf29c0c5c8ae1d5bc87b134910bc9f2621fa01dc7ee5b2163971909bb";
const L3_E: u32 = 3;
const L3_MODLEN: usize = 128;
#[cfg(test)]
const L3_N_SHA256: &str = "9b0bf6376db090278ff7ff84acb63b191ba9da183226531b8e8b8fd241c714af";

fn note(events: &mpsc::Sender<Event>, text: impl Into<String>) {
    let _ = events.send(Event::Note(text.into()));
}

fn detail(events: &mpsc::Sender<Event>, text: impl Into<String>) {
    let _ = events.send(Event::Detail(text.into()));
}

fn invalid(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.into())
}

fn is_neg(response: &[u8]) -> bool {
    response.first() == Some(&0x7f)
}

fn nrc(response: &[u8]) -> u8 {
    response.get(2).copied().unwrap_or(0)
}

fn nrc_name(code: u8) -> &'static str {
    match code {
        0x11 => "serviceNotSupported",
        0x12 => "subFunctionNotSupported",
        0x13 => "incorrectMessageLengthOrInvalidFormat",
        0x21 => "busyRepeatRequest",
        0x22 => "conditionsNotCorrect",
        0x24 => "requestSequenceError",
        0x31 => "requestOutOfRange",
        0x33 => "securityAccessDenied",
        0x35 => "invalidKey",
        0x36 => "exceedNumberOfAttempts",
        0x37 => "requiredTimeDelayNotExpired",
        0x73 => "wrongBlockSequenceCounter",
        0x78 => "responsePending",
        0x7e => "subFuncNotSupportedInActiveSession",
        0x7f => "serviceNotSupportedInActiveSession",
        _ => "?",
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn container_target(image: &[u8]) -> Option<String> {
    let marker = b"TargetPath=";
    let start = image.windows(marker.len()).position(|w| w == marker)? + marker.len();
    let rest = &image[start..];
    let end = rest
        .iter()
        .position(|byte| *byte == b';' || *byte == 0)
        .unwrap_or(rest.len());
    let target_path = std::str::from_utf8(&rest[..end]).ok()?;
    let rest = &rest[end..];
    let name_marker = b"Name=";
    let name_start = rest
        .windows(name_marker.len())
        .position(|w| w == name_marker)?
        + name_marker.len();
    let rest = &rest[name_start..];
    let name_end = rest
        .iter()
        .position(|byte| *byte == b';')
        .unwrap_or(rest.len());
    let name = std::str::from_utf8(&rest[..name_end]).ok()?;
    Some(format!("{target_path}{name}"))
}

fn package_block<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let marker = format!("<Name>{name}</Name>");
    let at = xml.find(&marker)?;
    let start = xml[..at].rfind("<Package>")?;
    let end = xml[at..].find("</Package>")? + at + "</Package>".len();
    Some(&xml[start..end])
}

fn starter_xml(image: &[u8]) -> Option<&str> {
    let start = image.windows(5).position(|w| w == b"<?xml")?;
    std::str::from_utf8(&image[start..]).ok()
}

fn validate_container(image: &[u8], expected_sha256: &str) -> Result<(), String> {
    if sha256_hex(image) != expected_sha256 {
        return Err("embedded starter.cfg container checksum mismatch; refusing to write".into());
    }
    if container_target(image).as_deref() != Some(TARGET) {
        return Err(
            "starter.cfg container does not target the live starter.cfg; refusing to write".into(),
        );
    }
    let xml = starter_xml(image).ok_or("starter.cfg container has no XML payload")?;
    let debug =
        package_block(xml, "OPT_DEBUG").ok_or("starter.cfg container has no OPT_DEBUG package")?;
    let onoff = package_block(xml, "ONOFF").ok_or("starter.cfg container has no ONOFF package")?;
    if !debug.contains("<RequestState>STOP</RequestState>")
        || !onoff.contains("<RequestState>RUN</RequestState>")
    {
        return Err(
            "starter.cfg container has unexpected package states; refusing to write".into(),
        );
    }
    let has = |block: &str, process: &str| {
        block.contains(&format!("<HostsProcess>{process}</HostsProcess>"))
    };
    if has(debug, "91") || has(debug, "92") || !has(onoff, "91") || !has(onoff, "92") {
        return Err(
            "starter.cfg container is not the inetd-only variant; refusing to write".into(),
        );
    }
    Ok(())
}

fn hsfz_frame(target: u8, uds: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(8 + uds.len());
    frame.extend_from_slice(&((uds.len() + 2) as u32).to_be_bytes());
    frame.extend_from_slice(&1u16.to_be_bytes());
    frame.push(TESTER);
    frame.push(target);
    frame.extend_from_slice(uds);
    frame
}

fn md5_input(seed: &[u8], user_id: &[u8], controller: &[u8]) -> Vec<u8> {
    let mut block = Vec::with_capacity(user_id.len() + controller.len() + seed.len());
    block.extend_from_slice(user_id);
    block.extend_from_slice(controller);
    block.extend_from_slice(seed);
    block
}

fn l3_n() -> BigUint {
    BigUint::parse_bytes(L3_N_HEX.as_bytes(), 16).expect("valid L3 modulus")
}

fn l3_d() -> BigUint {
    BigUint::parse_bytes(L3_D_HEX.as_bytes(), 16).expect("valid L3 exponent")
}

fn sign_block(block: &[u8]) -> Result<Vec<u8>, String> {
    let digest = md5::compute(block);
    let d = BigUint::from_bytes_le(&digest.0);
    let s = d.modpow(&l3_d(), &l3_n());
    let mut signature = s.to_bytes_le();
    if signature.len() > L3_MODLEN {
        return Err("L3 signature does not fit in 128 bytes".into());
    }
    signature.resize(L3_MODLEN, 0);
    let check = BigUint::from_bytes_le(&signature).modpow(&BigUint::from(L3_E), &l3_n());
    if check != d || (d.bits() + 31) / 32 != 4 {
        return Err("L3 SendKey self-verify failed".into());
    }
    Ok(signature)
}

fn sendkey_wire(signature: &[u8]) -> Result<Vec<u8>, String> {
    if signature.len() != L3_MODLEN {
        return Err("expected a 128-byte L3 signature".into());
    }
    let mut out = Vec::with_capacity(4 + L3_MODLEN);
    out.extend_from_slice(&0x20u32.to_be_bytes());
    for word in signature.chunks(4) {
        out.extend(word.iter().rev());
    }
    Ok(out)
}

fn parse_block_length(response: &[u8]) -> usize {
    if response.first() != Some(&0x74) || response.len() < 3 {
        return 0x400;
    }
    let nbytes = ((response[1] >> 4) & 0x0f) as usize;
    if nbytes == 0 || response.len() < 2 + nbytes {
        return 0x400;
    }
    let mut max_block = 0usize;
    for byte in &response[2..2 + nbytes] {
        max_block = (max_block << 8) | usize::from(*byte);
    }
    if max_block > 2 {
        (max_block - 2).clamp(1, MAX_BLOCKSIZE)
    } else {
        0x400
    }
}

fn request_download(address: u32, size: usize) -> Vec<u8> {
    let mut out = vec![SID_RD, 0x00, ALFI];
    out.extend_from_slice(&address.to_be_bytes());
    out.extend_from_slice(&(size as u32).to_be_bytes());
    out
}

fn erase_memory(lbn: u32) -> Vec<u8> {
    let mut out = vec![
        SID_ROUTINE,
        0x01,
        (RID_ERASE >> 8) as u8,
        RID_ERASE as u8,
        ERASE_METHOD_IE,
        ALFI,
    ];
    out.extend_from_slice(&lbn.to_be_bytes());
    out.push(ERASE_ACTIVATION);
    out
}

fn check_memory(lbn: u32) -> Vec<u8> {
    let mut out = vec![
        SID_ROUTINE,
        0x01,
        (RID_CHECKMEM >> 8) as u8,
        RID_CHECKMEM as u8,
        CHECK_METHOD_ICV,
        ALFI,
    ];
    out.extend_from_slice(&lbn.to_be_bytes());
    out.extend_from_slice(&[0x00, 0x00]);
    out
}

fn fingerprint(value: &[u8]) -> Vec<u8> {
    let mut out = vec![
        SID_WDBI,
        (DID_FINGERPRINT >> 8) as u8,
        DID_FINGERPRINT as u8,
    ];
    out.extend_from_slice(value);
    out
}

struct Connection {
    reader: OwnedReadHalf,
    writer: Arc<Mutex<OwnedWriteHalf>>,
}

struct Client {
    host: Ipv4Addr,
    port: u16,
    connection: Option<Connection>,
    tp: Option<JoinHandle<()>>,
}

impl Client {
    async fn connect(host: Ipv4Addr, port: u16) -> Result<Self, String> {
        #[cfg(test)]
        if let Some(connection) = tests::connection_for_task() {
            return Ok(Self {
                host,
                port,
                connection: Some(connection),
                tp: None,
            });
        }
        let target = SocketAddr::from((host, port));
        let stream = timeout(CONNECT_TIMEOUT, net::car_tcp(target))
            .await
            .map_err(|_| format!("no answer at {target}"))?
            .map_err(|error| format!("{target}: {error}"))?;
        let _ = stream.set_nodelay(true);
        let (reader, writer) = stream.into_split();
        #[cfg(test)]
        let (reader, writer): (OwnedReadHalf, OwnedWriteHalf) =
            (Box::new(reader), Box::new(writer));
        Ok(Self {
            host,
            port,
            connection: Some(Connection {
                reader,
                writer: Arc::new(Mutex::new(writer)),
            }),
            tp: None,
        })
    }

    async fn reopen(&mut self) -> Result<(), String> {
        self.stop_tp();
        self.connection = None;
        let fresh = Self::connect(self.host, self.port).await?;
        self.connection = fresh.connection;
        Ok(())
    }

    fn stop_tp(&mut self) {
        if let Some(task) = self.tp.take() {
            task.abort();
        }
    }

    fn writer(&self) -> Result<Arc<Mutex<OwnedWriteHalf>>, String> {
        self.connection
            .as_ref()
            .map(|connection| Arc::clone(&connection.writer))
            .ok_or_else(|| "not connected to the head unit".to_owned())
    }

    fn reader_mut(&mut self) -> Result<&mut OwnedReadHalf, String> {
        self.connection
            .as_mut()
            .map(|connection| &mut connection.reader)
            .ok_or_else(|| "not connected to the head unit".to_owned())
    }

    async fn send(&self, target: u8, uds: &[u8]) -> std::io::Result<()> {
        let frame = hsfz_frame(target, uds);
        let writer = self.writer().map_err(|message| invalid(message))?;
        timeout(WRITE_TIMEOUT, async {
            let mut guard = writer.lock().await;
            guard.write_all(&frame).await
        })
        .await
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "sending to the head unit timed out",
            )
        })?
    }

    async fn read_frame(&mut self) -> std::io::Result<(u16, Vec<u8>)> {
        let reader = self.reader_mut().map_err(|message| invalid(message))?;
        let mut header = [0u8; 6];
        reader.read_exact(&mut header).await?;
        let length = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        if !(2..=MAX_HSFZ_PAYLOAD).contains(&length) {
            return Err(invalid("invalid HSFZ frame length"));
        }
        let mut payload = vec![0u8; length];
        reader.read_exact(&mut payload).await?;
        let control = u16::from_be_bytes(header[4..6].try_into().unwrap());
        Ok((control, payload))
    }

    async fn recv_response(&mut self) -> std::io::Result<Vec<u8>> {
        let start = Instant::now();
        let hard = start + RECV_TOTAL_MAX;
        let mut window = start + Duration::from_secs(2);
        loop {
            let now = Instant::now();
            let cap = window.min(hard);
            if now >= cap {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no HSFZ response (P2 window expired)",
                ));
            }
            let (control, payload) = match timeout(cap - now, self.read_frame()).await {
                Ok(Ok(frame)) => frame,
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "no HSFZ response (socket timeout)",
                    ));
                }
            };
            if payload.len() < 2 {
                return Err(invalid("malformed HSFZ frame"));
            }
            let uds = &payload[2..];
            if control == 0x0002 || uds.is_empty() || uds[0] == 0x7e {
                continue;
            }
            if uds.len() >= 3 && uds[0] == 0x7f && uds[2] == 0x78 {
                window = (Instant::now() + Duration::from_millis(6500)).min(hard);
                continue;
            }
            return Ok(uds.to_vec());
        }
    }

    async fn request(&mut self, target: u8, uds: &[u8]) -> std::io::Result<Vec<u8>> {
        self.send(target, uds).await?;
        self.recv_response().await
    }

    fn start_tp(&mut self) {
        if self.tp.is_some() {
            return;
        }
        let Ok(writer) = self.writer() else {
            return;
        };
        let frame = hsfz_frame(ADDR_FUNC, &[0x3e, 0x80]);
        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(TP_PERIOD);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            loop {
                interval.tick().await;
                let mut guard = writer.lock().await;
                if guard.write_all(&frame).await.is_err() {
                    break;
                }
            }
        });
        self.tp = Some(task);
    }

    async fn shutdown(&mut self) {
        self.stop_tp();
        self.connection = None;
    }

    async fn close(&mut self) {
        self.stop_tp();
        if let Some(connection) = self.connection.take() {
            let mut writer = connection.writer.lock().await;
            let _ = writer.shutdown().await;
        }
    }
}

async fn tx(
    client: &mut Client,
    uds: &[u8],
    label: &str,
    expect_positive: bool,
    events: &mpsc::Sender<Event>,
) -> (Option<Vec<u8>>, bool) {
    match client.request(ADDR_HU, uds).await {
        Ok(response) => {
            if is_neg(&response) {
                let code = nrc(&response);
                detail(
                    events,
                    format!(
                        "Offline unlock: {label} -> NRC 0x{code:02X} {}",
                        nrc_name(code)
                    ),
                );
                (Some(response), !expect_positive)
            } else {
                let preview = &response[..response.len().min(12)];
                detail(
                    events,
                    format!("Offline unlock: {label} -> {}", hex(preview)),
                );
                (Some(response), true)
            }
        }
        Err(error) => {
            detail(events, format!("Offline unlock: {label} -> ERR {error}"));
            (None, false)
        }
    }
}

fn positive(response: &Option<Vec<u8>>) -> bool {
    response.as_ref().is_some_and(|response| !is_neg(response))
}

fn value(response: &Option<Vec<u8>>) -> Option<u8> {
    response
        .as_ref()
        .filter(|response| response.first() == Some(&0x62))
        .and_then(|response| response.last().copied())
}

fn state(response: &Option<Vec<u8>>) -> Option<u8> {
    response
        .as_ref()
        .filter(|response| response.first() == Some(&0x62) && response.len() >= 4)
        .map(|response| response[3])
}

async fn enter_progmode(
    client: &mut Client,
    reset_timeout: Duration,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    detail(
        events,
        "Offline unlock: entering extended session and flash timing",
    );
    tx(client, EXT_SESSION, "10 03 ExtendedSession", true, events).await;
    tx(client, READ_FTIMING, "22 2504 FlashTiming", true, events).await;

    if !positive(
        &tx(
            client,
            ENERGY_ON,
            "31 01 0F0C 03 ActivateFlash",
            true,
            events,
        )
        .await
        .0,
    ) {
        return Err("the head unit refused the flash mode (31 01 0F0C 03)".into());
    }
    let energy = tx(client, READ_ENERGY, "22 100A EnergyMode", true, events)
        .await
        .0;
    if matches!(value(&energy), None | Some(0x00)) {
        return Err("the head unit did not enter flash mode".into());
    }

    tx(client, DTC_OFF, "85 02 ControlDTCSetting off", true, events).await;
    tx(
        client,
        COMM_QUIET,
        "28 03 01 CommControl quiet",
        true,
        events,
    )
    .await;
    tx(client, READ_RASS, "22 F100 sub-state", true, events).await;

    let ext = tx(client, EXT_SET_01, "31 01 1003 01 SetExtMode", true, events)
        .await
        .0;
    if !positive(&ext) {
        return Err("the head unit refused the extended mode (31 01 1003 01)".into());
    }
    tx(client, READ_EXTMODE, "22 100E ExtendedMode", true, events).await;

    tx(client, EXT_SESSION, "10 03", true, events).await;
    tx(client, READ_FTIMING, "22 2504 FlashTiming", true, events).await;
    let prog = tx(
        client,
        PROG_SESSION,
        "10 02 ProgrammingSession",
        true,
        events,
    )
    .await
    .0;
    if prog
        .as_ref()
        .is_some_and(|response| is_neg(response) && nrc(response) == 0x22)
    {
        return Err(
            "the head unit refused the programming session (10 02: conditions not correct)".into(),
        );
    }
    note(events, "Head unit is restarting into its flash bootloader…");
    detail(
        events,
        format!(
            "Offline unlock: waiting up to {}s for the bootloader",
            reset_timeout.as_secs()
        ),
    );
    client.shutdown().await;

    let start = Instant::now();
    let mut last = None;
    while start.elapsed() < reset_timeout {
        sleep(Duration::from_secs(1)).await;
        if client.reopen().await.is_err() {
            continue;
        }
        let response = tx(client, READ_ADS, "22 F186 state", true, events).await.0;
        if let Some(current) = state(&response) {
            last = Some(current);
            detail(
                events,
                format!("Offline unlock: head unit answered in session 0x{current:02X}"),
            );
            if current == 0x02 {
                note(events, "Flash bootloader reached.");
                return Ok(());
            }
        }
    }
    match last {
        Some(current) => Err(format!(
            "the head unit did not enter its flash bootloader (last session 0x{current:02X})"
        )),
        None => Err(format!(
            "the head unit did not answer after entering the flash bootloader within {}s",
            reset_timeout.as_secs()
        )),
    }
}

async fn l3_auth(
    client: &mut Client,
    controller: &[u8],
    tester_id: &[u8],
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    detail(events, "Offline unlock: L3 SecurityAccess");
    let mut seed_request = vec![SID_SECACCESS, SA_REQSEED];
    seed_request.extend_from_slice(tester_id);
    let (seed_response, ok) = tx(client, &seed_request, "27 11 RequestSeed", true, events).await;
    if !ok {
        return Err("the bootloader refused the seed request (27 11)".into());
    }
    let Some(seed_response) = seed_response.filter(|response| response.first() == Some(&0x67))
    else {
        return Err("the bootloader did not return a seed (27 11)".into());
    };
    if seed_response.len() <= 2 {
        return Err("the bootloader returned an empty seed".into());
    }
    let seed = &seed_response[2..];
    let block = md5_input(seed, tester_id, controller);
    let signature = sign_block(&block)?;
    let mut send_key = vec![SID_SECACCESS, SA_SENDKEY];
    send_key.extend_from_slice(&sendkey_wire(&signature)?);
    let (key_response, key_ok) = tx(client, &send_key, "27 12 SendKey", true, events).await;
    if !key_ok
        || !key_response
            .as_ref()
            .is_some_and(|response| response.first() == Some(&0x67))
    {
        return Err("the bootloader rejected the L3 key (27 12)".into());
    }
    detail(events, "Offline unlock: L3 authentication granted");
    Ok(())
}

/// What to do with a negative response to a TransferData (`36`) request, per
/// ISO 14229.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferNrc {
    /// Treat the block as accepted and move on. The whole-image `checkMemory`
    /// (ICV) remains the authority on whether the write is good.
    Advance,
    /// Retransmit the same block.
    Resend,
    /// The block was not written: stop and let the caller retry or report.
    Fail,
}

/// Decide a TransferData negative response. `attempt` is 0 for the first send
/// of this block, >0 for a retransmit.
///
/// 0x73 (wrongBlockSequenceCounter) does NOT confirm that the block was
/// written. On the first send it is a genuine sequence error, so the block is
/// not counted as written. On a retransmit it most likely means the bootloader
/// already accepted the earlier copy of this block and expects the next one, so
/// we advance — but only because `checkMemory` verifies the whole image before
/// the write is ever called a success.
fn transfer_data_nrc(code: u8, attempt: usize) -> TransferNrc {
    match code {
        0x73 if attempt > 0 => TransferNrc::Advance,
        0x73 => TransferNrc::Fail,
        0x21 | 0x7f => TransferNrc::Resend,
        _ => TransferNrc::Fail,
    }
}

async fn transfer_block(
    client: &mut Client,
    sequence: u8,
    chunk: &[u8],
    events: &mpsc::Sender<Event>,
) -> (bool, Option<String>) {
    let mut frame = vec![SID_TD, sequence];
    frame.extend_from_slice(chunk);
    let mut last = String::from("?");
    for attempt in 0..6 {
        if let Err(error) = client.send(ADDR_HU, &frame).await {
            last = format!("send error: {error}");
            sleep(Duration::from_millis(400)).await;
            continue;
        }
        let mut reads = 0;
        loop {
            reads += 1;
            if reads > 32 {
                last = "too many unexpected answers".into();
                break;
            }
            match client.recv_response().await {
                Ok(response) if response.first() == Some(&0x76) && response.len() >= 2 => {
                    if response[1] == sequence {
                        return (true, (attempt > 0).then(|| "resent".to_string()));
                    }
                    detail(
                        events,
                        format!("Offline unlock: stale transfer ack 76 {:02X}", response[1]),
                    );
                }
                Ok(response) if is_neg(&response) => {
                    let code = nrc(&response);
                    match transfer_data_nrc(code, attempt) {
                        TransferNrc::Advance => {
                            return (true, Some(format!("NRC 0x{code:02X} on resend",)));
                        }
                        TransferNrc::Resend => {
                            last = format!("NRC 0x{code:02X} (resend)");
                            sleep(Duration::from_millis(200)).await;
                            break;
                        }
                        TransferNrc::Fail => {
                            return (false, Some(format!("NRC 0x{code:02X} {}", nrc_name(code))));
                        }
                    }
                }
                Ok(response) => {
                    detail(
                        events,
                        format!(
                            "Offline unlock: unexpected transfer answer {}",
                            hex(&response[..response.len().min(8)])
                        ),
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                    last = "timeout (P2 window)".into();
                    sleep(Duration::from_millis(300)).await;
                    break;
                }
                Err(error) => {
                    last = format!("{error}");
                    sleep(Duration::from_millis(400)).await;
                    break;
                }
            }
        }
    }
    (false, Some(last))
}

async fn apply_flash(
    client: &mut Client,
    image: &[u8],
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    enter_progmode(client, Duration::from_secs(50), events).await?;
    l3_auth(client, &[0, 0, 0x1f, 0xfd], &[0, 0, 0, 0], events).await?;
    client.start_tp();

    detail(
        events,
        format!("Offline unlock: writing {} bytes", image.len()),
    );
    tx(
        client,
        &fingerprint(&[0u8; 13]),
        "2E F15A fingerprint",
        false,
        events,
    )
    .await;
    let (erase, erase_ok) = tx(
        client,
        &erase_memory(0),
        "31 FF00 eraseMemory(IE)",
        true,
        events,
    )
    .await;
    if !erase_ok || !positive(&erase) {
        return Err("the bootloader refused to erase memory (31 FF00); nothing was written".into());
    }
    // starter.cfg is now erased. From here the unit MUST end with a complete,
    // checkMemory-verified image: a half-written starter.cfg is the state that
    // can stop the head unit booting. If the first pass does not verify, retry
    // the transfer while the bootloader session is still open before giving up.
    match write_and_verify(client, image, events).await {
        Ok(()) => {}
        Err(first) => {
            detail(
                events,
                format!("Offline unlock: the write did not verify ({first}); retrying"),
            );
            note(
                events,
                "The starter.cfg write did not verify. Retrying now — keep the car powered and \
                 the cable connected; do not switch the head unit off.",
            );
            if let Err(second) = write_and_verify(client, image, events).await {
                return Err(format!(
                    "the starter.cfg write could not be verified after a retry ({second}). \
                     starter.cfg on the head unit is erased or only partly written, so the unit \
                     may not boot until it is rewritten. Do not reset the head unit. \
                     Keep the car powered and the cable \
                     connected and press Connect to run the unlock again; do not switch the head \
                     unit off until a retry reports success."
                ));
            }
        }
    }
    tx(
        client,
        CHECK_PROG_DEPS,
        "31 01 FF01 checkProgDeps",
        false,
        events,
    )
    .await;
    Ok(())
}

/// Downloads `image` to the erased block and confirms it with `checkMemory`
/// (ICV). Returns `Ok` only when `checkMemory` positively confirms the image;
/// a refused download, a block that does not transfer, a refused
/// `transferExit`, or a `checkMemory` that does not confirm is an error so the
/// caller can retry or report an unverified write. It does not erase: the
/// caller erases once, then may call this more than once on the same block.
async fn write_and_verify(
    client: &mut Client,
    image: &[u8],
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    let (download, download_ok) = tx(
        client,
        &request_download(0, image.len()),
        "34 requestDownload",
        true,
        events,
    )
    .await;
    if !download_ok || !positive(&download) {
        return Err("the bootloader refused the download request (34)".into());
    }
    let block_size = download.as_deref().map(parse_block_length).unwrap_or(0x400);
    let blocks = image.len().div_ceil(block_size);
    detail(
        events,
        format!("Offline unlock: {blocks} blocks of up to {block_size} bytes"),
    );

    let mut sequence = 1u8;
    let start = Instant::now();
    let mut recovered = 0usize;
    for (index, chunk) in image.chunks(block_size).enumerate() {
        let (ok, note) = transfer_block(client, sequence, chunk, events).await;
        if !ok {
            return Err(format!(
                "writing starter.cfg stopped at block {}/{}: {}",
                index + 1,
                blocks,
                note.unwrap_or_default()
            ));
        }
        if note.is_some() {
            recovered += 1;
        }
        if index % 50 == 0 || index + 1 == blocks {
            detail(
                events,
                format!(
                    "Offline unlock: block {}/{} ok ({:.0}s, {} recovered)",
                    index + 1,
                    blocks,
                    start.elapsed().as_secs_f64(),
                    recovered
                ),
            );
        }
        sequence = sequence.wrapping_add(1);
    }

    let (exit, exit_ok) = tx(client, &[SID_TX], "37 transferExit", true, events).await;
    if !exit_ok || !positive(&exit) {
        return Err("the bootloader did not accept transferExit (37)".into());
    }
    let (check, check_ok) = tx(
        client,
        &check_memory(0),
        "31 01 0202 checkMemory(ICV)",
        true,
        events,
    )
    .await;
    if !check_ok || !positive(&check) {
        return Err(
            "checkMemory did not confirm the written image (31 01 0202); the write is unverified"
                .into(),
        );
    }
    Ok(())
}

// A default diagnostic session can coexist with flash energy mode and a black
// display. Only count consecutive, complete samples from separate polls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppMode {
    Normal,
    FlashEnergy,
}

fn default_session(session: &[u8]) -> bool {
    session == [0x62, 0xf1, 0x86, 0x01, 0x81]
}

fn app_mode(energy: &[u8], extended: &[u8]) -> Option<AppMode> {
    match (energy, extended) {
        ([0x62, 0x10, 0x0a, 0], [0x62, 0x10, 0x0e, 0]) => Some(AppMode::Normal),
        ([0x62, 0x10, 0x0a, 3], [0x62, 0x10, 0x0e, 0 | 1]) => Some(AppMode::FlashEnergy),
        _ => None,
    }
}

async fn poll_app_mode(client: &mut Client, events: &mpsc::Sender<Event>) -> Option<AppMode> {
    client.reopen().await.ok()?;
    let session = tx(client, READ_ADS, "22 F186 state", true, events)
        .await
        .0?;
    if !default_session(&session) {
        return None;
    }
    let energy = tx(client, READ_ENERGY, "22 100A EnergyMode", true, events)
        .await
        .0?;
    let extended = tx(client, READ_EXTMODE, "22 100E ExtendedMode", true, events)
        .await
        .0?;
    app_mode(&energy, &extended)
}

async fn wait_for_app(client: &mut Client, events: &mpsc::Sender<Event>) -> Option<AppMode> {
    client.shutdown().await;
    // Match the SSH restart window. Early 03 replies may predate the reboot.
    // Only the final consecutive pair, both taken in the last ten seconds,
    // can establish persistent flash energy. A missed poll breaks the pair.
    let deadline = Instant::now() + Duration::from_secs(120);
    let late = deadline - Duration::from_secs(10);
    let mut previous = None;
    let mut persistent_flash = false;
    loop {
        sleep(Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now()))).await;
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        // A pending poll cannot invalidate a completed pair at the deadline.
        // The socket timer can also expire on the very same tick.
        let current = match tokio::time::timeout_at(deadline, poll_app_mode(client, events)).await {
            Ok(None) if Instant::now() >= deadline => break,
            Ok(sample) => sample,
            Err(_) => break,
        };
        if current == Some(AppMode::Normal) && previous == current {
            return current;
        }
        persistent_flash = current == Some(AppMode::FlashEnergy) && previous == current;
        previous = match current {
            Some(AppMode::FlashEnergy) if now < late => None,
            other => other,
        };
    }
    persistent_flash.then_some(AppMode::FlashEnergy)
}

async fn teardown(client: &mut Client, events: &mpsc::Sender<Event>) -> Option<AppMode> {
    detail(
        events,
        "Offline unlock: restoring the head unit to its normal app",
    );
    if client.reopen().await.is_ok() {
        tx(client, ACT_APP_MODE, "31 01 100F ActAppMode", true, events).await;
    }
    let mut clean = false;
    for _ in 0..6 {
        if client.reopen().await.is_err() {
            sleep(Duration::from_secs(2)).await;
            continue;
        }
        tx(client, EXT_SESSION, "10 03 ExtendedSession", true, events).await;
        tx(client, ENERGY_OFF, "31 01 0F0C 00 EnergyOff", true, events).await;
        let energy = tx(client, READ_ENERGY, "22 100A EnergyMode", true, events)
            .await
            .0;
        tx(
            client,
            EXT_SET_OFF,
            "31 01 1003 00 ExtModeOff",
            true,
            events,
        )
        .await;
        let extended = tx(client, READ_EXTMODE, "22 100E ExtendedMode", true, events)
            .await
            .0;
        clean = app_mode(
            energy.as_deref().unwrap_or_default(),
            extended.as_deref().unwrap_or_default(),
        ) == Some(AppMode::Normal);
        let current = state(&tx(client, READ_ADS, "22 F186 state", true, events).await.0);
        // Preserve the existing stop condition for state-changing requests.
        // Even if the session is back, check uncertain mode reads after reset.
        if (value(&energy) == Some(0) && value(&extended) == Some(0)) || current == Some(0x01) {
            break;
        }
        sleep(Duration::from_secs(2)).await;
    }
    tx(client, COMM_NORMAL, "28 00 01 CommNormal", true, events).await;
    tx(client, DTC_ON, "85 01 DTC on", true, events).await;
    if clean {
        tx(client, HARD_RESET, "11 01 reset -> clean app", true, events).await;
        return Some(AppMode::Normal);
    }
    detail(
        events,
        "Offline unlock: flash mode did not read back clean; forcing a reset",
    );
    tx(
        client,
        HARD_RESET,
        "11 01 reset (force exit flash mode)",
        true,
        events,
    )
    .await;
    wait_for_app(client, events).await
}

/// What the embedded container was made for, as read before any write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    /// A supported NBT EVO 007.xxx build (the container's family).
    Supported,
    /// A build that was read but is not 007.xxx (e.g. a 001_05x unit): the
    /// container must not be written.
    Unsupported,
    /// No build identifier could be read over the diagnostic link.
    Unknown,
}

/// Finds the SVK package-version tokens (`DDD_DDD_DDD`) in a parts listing and
/// classifies the head unit. A 007-family token means supported; any other
/// package version with no 007 token means unsupported; no token at all is
/// unknown. Fails closed: anything the scan does not positively recognise as
/// 007 is never treated as supported.
fn classify_parts(text: &str) -> (Family, Option<String>) {
    let bytes = text.as_bytes();
    let mut supported: Option<String> = None;
    let mut other: Option<String> = None;
    let is_version = |slice: &[u8]| -> bool {
        // DDD_DDD_DDD: three groups of three digits joined by '_'.
        slice.len() == 11
            && slice[3] == b'_'
            && slice[7] == b'_'
            && slice.iter().enumerate().all(|(i, b)| {
                if i == 3 || i == 7 {
                    *b == b'_'
                } else {
                    b.is_ascii_digit()
                }
            })
    };
    let mut i = 0;
    while i + 11 <= bytes.len() {
        let window = &bytes[i..i + 11];
        // A token must stand alone, not be the middle of a longer digit run.
        let left_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
        let right_ok = i + 11 == bytes.len() || !bytes[i + 11].is_ascii_digit();
        if left_ok && right_ok && is_version(window) {
            let token = String::from_utf8_lossy(window).into_owned();
            if token.starts_with("007_") {
                supported.get_or_insert(token);
            } else {
                other.get_or_insert(token);
            }
            i += 11;
        } else {
            i += 1;
        }
    }
    if let Some(token) = supported {
        (Family::Supported, Some(token))
    } else if let Some(token) = other {
        (Family::Unsupported, Some(token))
    } else {
        (Family::Unknown, None)
    }
}

/// Reads the head unit's software build over the diagnostic link (before
/// anything is erased) and decides whether the 007.xxx container may be
/// written. Fails closed: a missing or negative answer, or one with no
/// recognised 007 package version, is never `Supported`.
async fn identify_family(
    client: &mut Client,
    events: &mpsc::Sender<Event>,
) -> (Family, Option<String>) {
    let response = match client.request(ADDR_HU, READ_SWHW).await {
        Ok(response) if response.first() == Some(&0x62) && response.len() > 3 => response,
        _ => return (Family::Unknown, None),
    };
    let text: String = response[3..]
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                ' '
            }
        })
        .collect();
    let (family, build) = classify_parts(&text);
    if let Some(build) = &build {
        detail(events, format!("Offline unlock: head unit build {build}"));
    }
    (family, build)
}

async fn read_vin(client: &mut Client, events: &mpsc::Sender<Event>) -> Option<String> {
    let response = client.request(ADDR_HU, READ_VIN).await.ok()?;
    if is_neg(&response) || response.len() < 4 {
        return None;
    }
    let vin = String::from_utf8_lossy(&response[3..])
        .trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .to_string();
    if vin.is_empty() {
        return None;
    }
    detail(events, format!("Offline unlock: VIN {vin}"));
    Some(vin)
}

/// Enables stock SSH/telnet on an NBT EVO 007.xxx unit by writing the inetd
/// `starter.cfg` container with the L3 flash bootloader, then restarting it.
/// The write is persistent; the unit takes about a minute to come back.
pub async fn enable_ssh(ip: Ipv4Addr, events: &mpsc::Sender<Event>) -> Result<(), String> {
    validate_container(INETD_CONTAINER, INETD_SHA256)?;
    flash_at(ip, DIAG_PORT, INETD_CONTAINER, "SSH", events).await
}

async fn flash_at(
    ip: Ipv4Addr,
    port: u16,
    image: &[u8],
    what: &str,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    let mut client = Client::connect(ip, port)
        .await
        .map_err(|error| format!("could not reach the vehicle gateway at {ip}:{port}: {error}"))?;
    let _ = read_vin(&mut client, events).await;
    // Fail closed before touching flash: only write when the head unit
    // positively identifies a supported 007.xxx build.
    match identify_family(&mut client, events).await {
        (Family::Supported, build) => {
            note(
                events,
                format!(
                    "Head unit identified as NBT EVO build {} (007.xxx); the offline unlock supports it.",
                    build.as_deref().unwrap_or("(unknown)")
                ),
            );
        }
        (Family::Unsupported, build) => {
            client.close().await;
            return Err(format!(
                "the head unit reports build {}, which the offline unlock does not support (it is \
                 built for the NBT EVO 007.xxx family only). Nothing was erased or written.",
                build.as_deref().unwrap_or("(unknown)")
            ));
        }
        (Family::Unknown, _) => {
            client.close().await;
            return Err(
                "could not read the head unit's software build over the diagnostic link, so the \
                 offline unlock cannot confirm this is a supported NBT EVO 007.xxx unit. Nothing \
                 was erased or written."
                    .into(),
            );
        }
    }
    let result = apply_flash(&mut client, image, events).await;
    client.stop_tp();
    match result {
        Ok(()) => {
            // Verified write: bring the unit back to its app (this resets it).
            let mode = teardown(&mut client, events).await;
            client.close().await;
            match mode {
                Some(AppMode::Normal) => {
                    note(
                        events,
                        format!(
                            "Offline unlock: {what} written to {TARGET}; the head unit is restarting."
                        ),
                    );
                    Ok(())
                }
                Some(AppMode::FlashEnergy) => Err(format!(
                    "{what} was written, but the head unit still reports flash energy mode (03). \
                     The display may stay black. Do not repeat the offline unlock or reset the unit. \
                     Keep power stable and seek diagnostic assistance."
                )),
                None => Err(format!(
                    "{what} was written. Wait two minutes, then press Connect."
                )),
            }
        }
        Err(error) => {
            // The write failed or could not be verified, so starter.cfg may be
            // erased or only partly written. Do NOT reset the unit here: a
            // reset would boot that half-written config, which is the state
            // that can stop it starting. Leave it powered in its bootloader so
            // a retry can rewrite it, and only drop our socket.
            detail(
                events,
                "Offline unlock: leaving the head unit in its flash bootloader (no reset) after an \
                 unverified write",
            );
            client.close().await;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_is_the_expected_l3_live_direct_file() {
        assert_eq!(sha256_hex(INETD_CONTAINER), INETD_SHA256);
        assert_eq!(container_target(INETD_CONTAINER).as_deref(), Some(TARGET));
        let xml = starter_xml(INETD_CONTAINER).expect("inetd starter XML");
        let debug = package_block(xml, "OPT_DEBUG").expect("OPT_DEBUG");
        assert!(debug.contains("<RequestState>STOP</RequestState>"));
        assert!(!debug.contains("<HostsProcess>91</HostsProcess>"));
        assert!(!debug.contains("<HostsProcess>92</HostsProcess>"));
        let onoff = package_block(xml, "ONOFF").expect("ONOFF");
        assert!(onoff.contains("<RequestState>RUN</RequestState>"));
        assert!(onoff.contains("<HostsProcess>91</HostsProcess>"));
        assert!(onoff.contains("<HostsProcess>92</HostsProcess>"));
    }

    #[test]
    fn corrupted_or_wrong_layout_containers_are_refused() {
        assert!(validate_container(INETD_CONTAINER, INETD_SHA256).is_ok());
        let mut corrupted = INETD_CONTAINER.to_vec();
        corrupted[100] ^= 1;
        assert!(validate_container(&corrupted, INETD_SHA256).is_err());
        // Another layout is refused whatever its checksum: here inetd is not in the boot package.
        let process = b"<HostsProcess>92<";
        let mut other = INETD_CONTAINER.to_vec();
        let at = other
            .windows(process.len())
            .position(|w| w == process)
            .expect("inetd in ONOFF");
        other[at + process.len() - 2] = b'3';
        assert!(validate_container(&other, &sha256_hex(&other)).is_err());
    }

    #[test]
    fn l3_signature_self_verifies_for_4_and_8_byte_seeds() {
        let modulus = l3_n().to_bytes_be();
        let mut padded = vec![0u8; L3_MODLEN];
        padded[L3_MODLEN - modulus.len()..].copy_from_slice(&modulus);
        assert_eq!(sha256_hex(&padded), L3_N_SHA256);
        for length in [4usize, 8] {
            let seed: Vec<u8> = (0x10u8..0x10 + length as u8).collect();
            let block = md5_input(&seed, &[0, 0, 0, 0], &[0, 0, 0x1f, 0xfd]);
            let signature = sign_block(&block).expect("sign");
            let wire = sendkey_wire(&signature).expect("wire");
            let frame = [vec![SID_SECACCESS, SA_SENDKEY], wire].concat();
            assert_eq!(frame.len(), 134);
            assert!(frame.starts_with(&[0x27, 0x12, 0, 0, 0, 0x20]));
        }
    }

    #[test]
    fn hsfz_frames_and_block_length_are_bounded() {
        let frame = hsfz_frame(ADDR_HU, &[0x10, 0x03]);
        assert_eq!(&frame[..6], &[0, 0, 0, 4, 0, 1]);
        assert_eq!(&frame[6..], &[TESTER, ADDR_HU, 0x10, 0x03]);
        assert_eq!(
            parse_block_length(&[0x74, 0x40, 0x00, 0x00, 0x10, 0x00]),
            4094
        );
        assert_eq!(parse_block_length(&[0x74, 0x10, 0x00]), 0x400);
        assert_eq!(parse_block_length(&[0x74]), 0x400);
    }

    #[test]
    fn mode_checks_require_matching_complete_replies() {
        assert!(!default_session(&[0x62, 0xf1, 0x86, 1]));
        assert!(default_session(&[0x62, 0xf1, 0x86, 1, 0x81]));
        assert!(!default_session(&[0x62, 0xf1, 0x86, 3, 0x85]));
        assert!(!default_session(&[0x62, 0x10, 0x0a, 1]));
        let off = [0x62, 0x10, 0x0e, 0];
        let normal = [0x62, 0x10, 0x0a, 0];
        assert_eq!(app_mode(&normal, &off), Some(AppMode::Normal));
        assert_eq!(app_mode(&off, &normal), None);
        assert_eq!(app_mode(&normal, &[0x62, 0x10, 0x0e, 1]), None);
        for invalid in [
            &[][..],
            &[0x7f, 0x22, 0x22],
            &[0x62, 0x10, 0x0a],
            &[0x62, 0x10, 0x0a, 2],
            &[0x62, 0x10, 0x0a, 3, 0],
        ] {
            assert_eq!(app_mode(invalid, &off), None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn default_session_with_flash_energy_does_not_confirm_recovery() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            refuse_energy_off: true,
            ..MockState::default()
        }));
        let (result, notes) = run_flash(Arc::clone(&state)).await;
        let error = result.expect_err("default session alone is insufficient");
        assert!(error.contains("flash energy mode (03)"), "{error}");
        assert!(!has_note(&notes, "SSH written"));
        let state = state.lock().unwrap();
        assert_eq!(state.resets, 1);
        assert_eq!(state.downloads, 1);
        assert!(state.mode_reads_after_reset >= 2);
        assert!(state.reset_at.unwrap().elapsed() >= Duration::from_secs(120));
    }

    #[tokio::test(start_paused = true)]
    async fn deadline_inside_poll_keeps_the_last_flash_pair() {
        for restart in [Restart::DeadlineDuringPoll, Restart::SimultaneousTimeout] {
            let state = Arc::new(std::sync::Mutex::new(MockState {
                refuse_energy_off: true,
                restart,
                ..MockState::default()
            }));
            let (result, _) = run_flash(Arc::clone(&state)).await;
            assert!(result.unwrap_err().contains("flash energy mode (03)"));
            let state = state.lock().unwrap();
            assert!(state.last_poll_incomplete);
            assert_eq!(state.resets, 1);
            assert_eq!(state.reset_at.unwrap().elapsed(), Duration::from_secs(120));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn transient_flash_energy_requires_two_later_normal_samples() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            refuse_energy_off: true,
            restart: Restart::Transient,
            ..MockState::default()
        }));
        let (result, _) = run_flash(Arc::clone(&state)).await;
        assert!(result.is_ok(), "{result:?}");
        let state = state.lock().unwrap();
        assert_eq!(state.resets, 1);
        assert_eq!(state.mode_reads_after_reset, 5);
        assert!(state.reset_at.unwrap().elapsed() < Duration::from_secs(120));
    }

    #[tokio::test(start_paused = true)]
    async fn healthy_unit_silent_for_23_seconds_after_reset() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            refuse_energy_off: true,
            restart: Restart::Slow,
            ..MockState::default()
        }));
        let (result, _) = run_flash(Arc::clone(&state)).await;
        assert!(result.is_ok(), "{result:?}");
        let state = state.lock().unwrap();
        assert_eq!(state.mode_reads_after_reset, 2);
        assert!(state.reset_at.unwrap().elapsed() >= Duration::from_secs(27));
    }

    #[tokio::test(start_paused = true)]
    async fn normal_energy_without_default_session_is_inconclusive() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            refuse_energy_off: true,
            restart: Restart::NonDefault,
            ..MockState::default()
        }));
        let (result, _) = run_flash(Arc::clone(&state)).await;
        assert_eq!(
            result.unwrap_err(),
            "SSH was written. Wait two minutes, then press Connect."
        );
        let state = state.lock().unwrap();
        assert_eq!(state.resets, 1);
        assert_eq!(state.mode_reads_after_reset, 0);
        assert!(state.reset_at.unwrap().elapsed() >= Duration::from_secs(120));
    }

    #[tokio::test(start_paused = true)]
    async fn persistent_flash_is_reported_with_extended_mode_on() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            refuse_energy_off: true,
            restart: Restart::Extended,
            ..MockState::default()
        }));
        let (result, _) = run_flash(Arc::clone(&state)).await;
        assert!(result.unwrap_err().contains("flash energy mode (03)"));
        assert!(state.lock().unwrap().reset_at.unwrap().elapsed() >= Duration::from_secs(120));
    }

    #[derive(PartialEq)]
    enum Restart {
        DeadlineDuringPoll,
        SimultaneousTimeout,
        Immediate,
        Slow,
        NonDefault,
        Extended,
        Transient,
    }

    struct MockState {
        refuse_energy_off: bool,
        restart: Restart,
        reset_at: Option<Instant>,
        last_poll_incomplete: bool,
        resets: usize,
        mode_reads_after_reset: usize,
        energy: u8,
        extended: u8,
        session: u8,
        seed: [u8; 8],
        received: Vec<u8>,
        /// Payload returned for `22 F1 01` (software/hardware parts). Empty =
        /// a too-short answer, so the family cannot be read.
        swhw: Vec<u8>,
        /// Set when `31 FF00 eraseMemory` was requested.
        erase_requested: bool,
        /// How many `34 requestDownload` requests arrived (one per write pass).
        downloads: usize,
        /// How many `checkMemory` requests arrived.
        checks: usize,
        /// Answer the first this-many `checkMemory` requests negatively.
        check_fail_first: usize,
        /// Fail this block sequence number with a hard NRC, this many times.
        fail_block: Option<u8>,
        fail_block_remaining: usize,
    }

    impl Default for MockState {
        fn default() -> Self {
            Self {
                refuse_energy_off: false,
                restart: Restart::Immediate,
                reset_at: None,
                last_poll_incomplete: false,
                resets: 0,
                mode_reads_after_reset: 0,
                energy: 0,
                extended: 0,
                session: 0x01,
                seed: [0; 8],
                received: Vec::new(),
                swhw: b"SVK 007_030_001 NBTevo_X20511I".to_vec(),
                erase_requested: false,
                downloads: 0,
                checks: 0,
                check_fail_first: 0,
                fail_block: None,
                fail_block_remaining: 0,
            }
        }
    }

    fn hsfz_reply(uds: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(8 + uds.len());
        frame.extend_from_slice(&((uds.len() + 2) as u32).to_be_bytes());
        frame.extend_from_slice(&1u16.to_be_bytes());
        frame.push(ADDR_HU);
        frame.push(TESTER);
        frame.extend_from_slice(uds);
        frame
    }

    fn mock_response(uds: &[u8], state: &std::sync::Mutex<MockState>) -> Option<Vec<u8>> {
        let mut state = state.lock().unwrap();
        let reply = match uds {
            [0x10, 0x03] => vec![0x50, 0x03],
            [0x10, 0x02] => {
                state.session = 0x02;
                vec![0x50, 0x02]
            }
            [0x22, 0x25, 0x04] => vec![0x62, 0x25, 0x04, 0x00],
            [0x31, 0x01, 0x0f, 0x0c, 0x03] => {
                state.energy = 1;
                vec![0x71, 0x01, 0x0f, 0x0c, 0x03]
            }
            [0x31, 0x01, 0x0f, 0x0c, 0x00] => {
                if state.refuse_energy_off {
                    state.energy = 3;
                    if state.restart == Restart::Transient {
                        // Exercise the early exit where the session is already back.
                        state.session = 1;
                    }
                    return Some(vec![0x7f, 0x31, 0x22]);
                }
                state.energy = 0;
                vec![0x71, 0x01, 0x0f, 0x0c, 0x00]
            }
            [0x22, 0xf1, 0x86] if state.resets > 0 => {
                if state.reset_at.unwrap().elapsed() >= Duration::from_secs(118)
                    && matches!(
                        state.restart,
                        Restart::DeadlineDuringPoll | Restart::SimultaneousTimeout
                    )
                {
                    state.last_poll_incomplete = true;
                    // Response pending extends the socket timeout past the overall
                    // deadline. Silence makes both timers expire together.
                    return (state.restart == Restart::DeadlineDuringPoll)
                        .then(|| vec![0x7f, 0x22, 0x78]);
                }
                if state.restart == Restart::Slow
                    && state
                        .reset_at
                        .is_some_and(|at| at.elapsed() < Duration::from_secs(23))
                {
                    return None;
                }
                let detail = if state.session == 1 { 0x81 } else { 0x85 };
                vec![0x62, 0xf1, 0x86, state.session, detail]
            }
            [0x22, 0x10, 0x0a] => {
                if state.resets > 0 {
                    state.mode_reads_after_reset += 1;
                    if state.restart == Restart::Transient && state.mode_reads_after_reset > 3 {
                        state.energy = 0;
                    }
                }
                vec![0x62, 0x10, 0x0a, state.energy]
            }
            [0x85, 0x02] => vec![0xc5, 0x02],
            [0x28, 0x03, 0x01] => vec![0x68, 0x03, 0x01],
            [0x22, 0xf1, 0x00] => vec![0x62, 0xf1, 0x00, 0x00],
            [0x31, 0x01, 0x10, 0x03, 0x01] => {
                state.extended = 1;
                vec![0x71, 0x01, 0x10, 0x03, 0x01]
            }
            [0x31, 0x01, 0x10, 0x03, 0x00] => {
                state.extended = 0;
                vec![0x71, 0x01, 0x10, 0x03, 0x00]
            }
            [0x22, 0x10, 0x0e] => vec![0x62, 0x10, 0x0e, state.extended],
            [0x31, 0x01, 0x10, 0x0f] => vec![0x71, 0x01, 0x10, 0x0f],
            [0x22, 0xf1, 0x86] => vec![0x62, 0xf1, 0x86, state.session],
            [0x22, 0xf1, 0x90] => {
                let mut reply = vec![0x62, 0xf1, 0x90];
                reply.extend_from_slice(b"WBAJM1102JB208722");
                reply
            }
            [0x22, 0xf1, 0x01] => {
                let mut reply = vec![0x62, 0xf1, 0x01];
                reply.extend_from_slice(&state.swhw);
                reply
            }
            [0x27, 0x11, ..] => {
                state.seed = *b"SEED1234";
                let mut reply = vec![0x67, 0x11];
                reply.extend_from_slice(&state.seed);
                reply
            }
            [0x27, 0x12, ..] if uds.len() == 134 && &uds[2..6] == &[0, 0, 0, 0x20] => {
                let mut signature = Vec::with_capacity(L3_MODLEN);
                for word in uds[6..].chunks(4) {
                    signature.extend(word.iter().rev());
                }
                let value =
                    BigUint::from_bytes_le(&signature).modpow(&BigUint::from(L3_E), &l3_n());
                let mut digest = value.to_bytes_le();
                digest.resize(16, 0);
                let expected =
                    md5::compute(md5_input(&state.seed, &[0, 0, 0, 0], &[0, 0, 0x1f, 0xfd]));
                if digest == expected.0 {
                    vec![0x67, 0x12]
                } else {
                    vec![0x7f, 0x27, 0x35]
                }
            }
            [0x2e, 0xf1, 0x5a, ..] => vec![0x6e, 0xf1, 0x5a],
            [0x31, 0x01, 0xff, 0x00, ..] => {
                state.erase_requested = true;
                vec![0x71, 0x01, 0xff, 0x00]
            }
            [0x34, ..] => {
                // A new write pass: count it and start the received image over.
                state.downloads += 1;
                state.received.clear();
                vec![0x74, 0x20, 0x10, 0x00]
            }
            [0x36, sequence, rest @ ..] if !rest.is_empty() => {
                if state.fail_block == Some(*sequence) && state.fail_block_remaining > 0 {
                    state.fail_block_remaining -= 1;
                    // requestOutOfRange: a hard failure, not a resend.
                    vec![0x7f, 0x36, 0x31]
                } else {
                    state.received.extend_from_slice(rest);
                    vec![0x76, *sequence]
                }
            }
            [0x37] => vec![0x77],
            [0x31, 0x01, 0x02, 0x02, ..] => {
                state.checks += 1;
                if state.checks <= state.check_fail_first {
                    // conditionsNotCorrect: checkMemory did not confirm.
                    vec![0x7f, 0x31, 0x22]
                } else {
                    vec![0x71, 0x01, 0x02, 0x02]
                }
            }
            [0x31, 0x01, 0xff, 0x01] => vec![0x71, 0x01, 0xff, 0x01],
            [0x28, 0x00, 0x01] => vec![0x68, 0x00, 0x01],
            [0x85, 0x01] => vec![0xc5, 0x01],
            [0x11, 0x01] => {
                state.resets += 1;
                state.reset_at = Some(Instant::now());
                state.session = 0x01;
                match state.restart {
                    Restart::NonDefault => {
                        state.session = 3;
                        state.energy = 0;
                    }
                    Restart::Slow => state.energy = 0,
                    Restart::Extended => state.extended = 1,
                    _ => {}
                }
                vec![0x51, 0x01]
            }
            _ => return None,
        };
        Some(reply)
    }

    // Keep the real frame codec, reconnects and timeouts, but put both ends
    // on the Tokio runtime. Paused time cannot reliably drive OS TCP sockets.
    pub(super) type OwnedReadHalf = Box<dyn tokio::io::AsyncRead + Unpin + Send + Sync>;
    pub(super) type OwnedWriteHalf = Box<dyn tokio::io::AsyncWrite + Unpin + Send + Sync>;
    type SharedState = Arc<std::sync::Mutex<MockState>>;
    tokio::task_local! {
        static MOCK: SharedState;
    }

    pub(super) fn connection_for_task() -> Option<Connection> {
        MOCK.try_with(mock_connection).ok()
    }

    fn mock_connection(state: &SharedState) -> Connection {
        let (client, mut server) = tokio::io::duplex(8192);
        let state = Arc::clone(state);
        tokio::spawn(async move {
            let mut header = [0u8; 6];
            while server.read_exact(&mut header).await.is_ok() {
                let length = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
                assert!((2..=MAX_HSFZ_PAYLOAD).contains(&length));
                let mut payload = vec![0u8; length];
                if server.read_exact(&mut payload).await.is_err() {
                    break;
                }
                let uds = &payload[2..];
                if uds.first() == Some(&0x3e) {
                    continue;
                }
                if let Some(reply) = mock_response(uds, &state)
                    && server.write_all(&hsfz_reply(&reply)).await.is_err()
                {
                    break;
                }
            }
        });
        let (reader, writer) = tokio::io::split(client);
        Connection {
            reader: Box::new(reader),
            writer: Arc::new(Mutex::new(Box::new(writer))),
        }
    }

    async fn run_flash(state: SharedState) -> (Result<(), String>, Vec<Event>) {
        let (events, notes) = mpsc::channel();
        let result = MOCK
            .scope(
                state,
                flash_at(Ipv4Addr::LOCALHOST, 0, INETD_CONTAINER, "SSH", &events),
            )
            .await;
        (result, notes.try_iter().collect())
    }

    fn has_note(notes: &[Event], needle: &str) -> bool {
        notes
            .iter()
            .any(|event| matches!(event, Event::Note(text) if text.contains(needle)))
    }

    #[tokio::test]
    async fn mock_flash_writes_the_container_authenticates_and_restores_the_app() {
        let state = Arc::new(std::sync::Mutex::new(MockState::default()));
        let (result, notes) = run_flash(Arc::clone(&state)).await;
        assert!(result.is_ok(), "{result:?}");
        let state = state.lock().unwrap();
        assert_eq!(state.received, INETD_CONTAINER);
        assert_eq!(state.downloads, 1, "one write pass on the happy path");
        assert_eq!(state.session, 0x01);
        assert_eq!(state.energy, 0);
        assert_eq!(state.extended, 0);
        assert!(has_note(&notes, "SSH written"));
    }

    // A: wrong firmware family -> refused before anything is erased.
    #[tokio::test]
    async fn wrong_firmware_family_is_refused_before_any_erase() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            swhw: b"SVK 001_056_001 E16382A".to_vec(),
            ..MockState::default()
        }));
        let (result, _notes) = run_flash(Arc::clone(&state)).await;
        let error = result.expect_err("a 001_05x unit must be refused");
        assert!(error.contains("does not support"), "{error}");
        assert!(error.contains("001_056_001"), "{error}");
        let state = state.lock().unwrap();
        assert!(!state.erase_requested, "nothing may be erased");
        assert_eq!(state.downloads, 0);
        assert!(state.received.is_empty());
    }

    // A: identification cannot be read -> refused before anything is erased.
    #[tokio::test]
    async fn unreadable_identification_is_refused() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            swhw: Vec::new(),
            ..MockState::default()
        }));
        let (result, _notes) = run_flash(Arc::clone(&state)).await;
        let error = result.expect_err("an unreadable build must be refused");
        assert!(error.contains("could not read"), "{error}");
        let state = state.lock().unwrap();
        assert!(!state.erase_requested, "nothing may be erased");
        assert_eq!(state.downloads, 0);
    }

    // B/D: checkMemory not confirming is an error, the transfer is retried
    // while the session is open, and a retry that verifies ends in success.
    #[tokio::test]
    async fn checkmemory_negative_is_retried_then_succeeds() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            check_fail_first: 1,
            ..MockState::default()
        }));
        let (result, _notes) = run_flash(Arc::clone(&state)).await;
        assert!(result.is_ok(), "{result:?}");
        let state = state.lock().unwrap();
        assert_eq!(state.downloads, 2, "the transfer is retried");
        assert!(state.checks >= 2);
        assert_eq!(state.received, INETD_CONTAINER);
    }

    // B: checkMemory that never confirms is reported as a failure, never
    // as success, with truthful state and a keep-powered instruction.
    #[tokio::test]
    async fn checkmemory_never_confirms_is_an_error_not_success() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            check_fail_first: 99,
            ..MockState::default()
        }));
        let (result, notes) = run_flash(Arc::clone(&state)).await;
        let error = result.expect_err("an unverified write must not be a success");
        assert!(
            error.contains("could not be verified after a retry"),
            "{error}"
        );
        assert!(error.contains("Do not reset the head unit"), "{error}");
        assert!(error.contains("Keep the car powered"), "{error}");
        assert!(!has_note(&notes, "SSH written"));
        let state = state.lock().unwrap();
        assert_eq!(state.downloads, 2);
        assert_eq!(state.resets, 0);
        assert_eq!(state.mode_reads_after_reset, 0);
    }

    // C: a block failing after the erase -> truthful message (never "intact"),
    // and the transfer is retried.
    #[tokio::test]
    async fn block_failure_after_erase_is_truthful_and_retried() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            // Fail block 2 on every pass: both the first write and the retry
            // stop there.
            fail_block: Some(2),
            fail_block_remaining: usize::MAX,
            ..MockState::default()
        }));
        let (result, _notes) = run_flash(Arc::clone(&state)).await;
        let error = result.expect_err("a block that will not write must fail");
        assert!(
            !error.contains("intact"),
            "must not claim the config is intact: {error}"
        );
        assert!(error.contains("erased or only partly written"), "{error}");
        assert!(error.contains("Keep the car powered"), "{error}");
        assert_eq!(state.lock().unwrap().downloads, 2, "the write is retried");
    }

    // C: a block that fails once but writes on the retry ends in success.
    #[tokio::test]
    async fn block_failure_on_first_pass_recovers_on_retry() {
        let state = Arc::new(std::sync::Mutex::new(MockState {
            fail_block: Some(2),
            fail_block_remaining: 1,
            ..MockState::default()
        }));
        let (result, _notes) = run_flash(Arc::clone(&state)).await;
        assert!(result.is_ok(), "{result:?}");
        let state = state.lock().unwrap();
        assert_eq!(state.downloads, 2);
        assert_eq!(state.received, INETD_CONTAINER);
    }

    // D: NRC 0x73 (wrongBlockSequenceCounter) is not a confirmation. A
    // first-send 0x73 does not count the block as written; only a resend
    // (attempt > 0) advances, and even then checkMemory stays the authority.
    #[test]
    fn nrc_0x73_counts_as_written_only_on_a_resend() {
        assert_eq!(transfer_data_nrc(0x73, 0), TransferNrc::Fail);
        assert_eq!(transfer_data_nrc(0x73, 1), TransferNrc::Advance);
        assert_eq!(transfer_data_nrc(0x21, 0), TransferNrc::Resend);
        assert_eq!(transfer_data_nrc(0x7f, 0), TransferNrc::Resend);
        assert_eq!(transfer_data_nrc(0x31, 0), TransferNrc::Fail);
    }

    #[test]
    fn classify_parts_fails_closed() {
        assert_eq!(classify_parts("SVK 007_030_001").0, Family::Supported);
        assert_eq!(
            classify_parts("junk 001_056_001 more").0,
            Family::Unsupported
        );
        assert_eq!(classify_parts("no version here").0, Family::Unknown);
        assert_eq!(classify_parts("").0, Family::Unknown);
        // A longer digit run must not be mistaken for a package version.
        assert_eq!(classify_parts("1234567890123").0, Family::Unknown);
        // A 007 token anywhere wins over other families in the same listing.
        assert_eq!(
            classify_parts("001_056_001 007_049_001").0,
            Family::Supported
        );
    }
}
