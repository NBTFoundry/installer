// SPDX-License-Identifier: MPL-2.0
//! One manual request for normal energy mode on an otherwise running NBT EVO.
//! No SSH, diagnostic session switch, flash operations, reset or automatic retry.
//! Never send identity data or raw responses to installer events or errors.

use super::{
    ADDR_HU, Client, DIAG_PORT, ENERGY_OFF, READ_ADS, READ_ENERGY, READ_EXTMODE, READ_SWHW,
    READ_VIN, TESTER,
};
use crate::discovery::{self, Gateway};
use std::time::{Duration, Instant};
use tokio::{
    sync::Mutex,
    time::{sleep, timeout},
};

#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, &'static str>;
const EXPIRED: &str = "Check expired. Run the read-only check again.";
const IDENTITY: &str = "Could not confirm the same gateway, vehicle and NBT EVO software.";
const LINK: &str = "Unexpected or missing diagnostic reply. Check the cable and close other tools.";
const UNKNOWN: &str = "Request attempted. Normal mode is unconfirmed. Do not retry or reset. Keep power stable and obtain qualified diagnostics.";
const BUSY: &str =
    "Installer busy or an earlier write is unverified. Do not interrupt programming.";

// Process-local only. Other tools and previous runs require operator confirmation.
pub(super) struct Activity {
    pub(super) unverified: bool,
    attempted: bool,
}
pub(super) static ACTIVITY: Mutex<Activity> = Mutex::const_new(Activity {
    unverified: false,
    attempted: false,
});

impl Activity {
    fn available(&self) -> Result<()> {
        if self.unverified {
            return Err(BUSY);
        }
        if self.attempted {
            return Err("Rescue already attempted. Do not repeat the request.");
        }
        Ok(())
    }
}

#[derive(PartialEq)]
struct Identity {
    gateway: Gateway,
    index: [u8; 3],
    cafd: [u8; 7],
}

/// Opaque, single-use check. Deliberately neither Clone nor Debug.
pub struct Checked {
    identity: Identity,
    at: Instant,
}

impl Checked {
    pub fn fresh(&self) -> bool {
        self.at.elapsed() < Duration::from_secs(120)
    }

    pub fn matches(&self, suffix: &str) -> bool {
        suffix.len() == 7 && self.identity.gateway.vin[10..].eq_ignore_ascii_case(suffix)
    }
}

fn vin_valid(vin: &[u8]) -> bool {
    vin.len() == 17
        && vin
            .iter()
            .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P' | b'R'..=b'Z'))
        && vin[10..].iter().any(|b| *b != vin[10])
}

fn unique_gateway(mut answers: Vec<Gateway>) -> Result<Gateway> {
    let g = answers
        .pop()
        .ok_or("No wired gateway replied. Check ENET and ignition.")?;
    let [a, b, c, d] = g.ip.octets();
    if [a, b] != [169, 254]
        || matches!([c, d], [0, 0] | [255, 255])
        || !vin_valid(g.vin.as_bytes())
        || answers.iter().any(|other| *other != g)
    {
        return Err("Ambiguous gateway identity. Connect only one car by wired ENET.");
    }
    Ok(g)
}

// F101 ends with a counted array of eight-byte records after a variable header.
fn evo_cafd(data: &[u8]) -> Result<[u8; 7]> {
    let [1, _, hi, lo, tail @ ..] = data else {
        return Err(IDENTITY);
    };
    let count = u16::from_be_bytes([*hi, *lo]) as usize;
    let start = tail.len().checked_sub(count * 8).ok_or(IDENTITY)?;
    let mut records = tail[start..].chunks_exact(8).filter(|row| row[0] == 5);
    let row = records.next().ok_or(IDENTITY)?;
    if records.next().is_some() || row[1..5] != [0, 0, 0x1e, 0xf6] || row[5..] == [0xff; 3] {
        return Err(IDENTITY);
    }
    row[1..].try_into().map_err(|_| IDENTITY)
}

// Unlike the flash client, require the exact source, destination and response
// type. Pending replies share one deadline. No logging, retries or reconnects.
async fn exchange(client: &mut Client, request: &[u8]) -> Result<Vec<u8>> {
    timeout(Duration::from_secs(6), async {
        client.send(ADDR_HU, request).await.map_err(|_| LINK)?;
        loop {
            let (kind, payload) = client.read_frame().await.map_err(|_| LINK)?;
            if kind == 2 {
                continue;
            }
            if kind != 1 || !payload.starts_with(&[ADDR_HU, TESTER]) {
                return Err(LINK);
            }
            let reply = &payload[2..];
            if reply == [0x7f, request[0], 0x78] {
                continue;
            }
            return Ok(reply.to_vec());
        }
    })
    .await
    .map_err(|_| LINK)?
}

async fn read(client: &mut Client, did: &[u8]) -> Result<Vec<u8>> {
    let reply = exchange(client, did).await?;
    let data = reply.strip_prefix(&[0x62, did[1], did[2]]).ok_or(LINK)?;
    Ok(data.to_vec())
}

async fn same_vin(client: &mut Client, expected: &[u8]) -> Result<()> {
    let reply = exchange(client, READ_VIN).await?;
    if reply == [0x7f, 0x22, 0x31] {
        // Only use the NBT version record for an explicitly unsupported F190.
        let record = read(client, &[0x22, 0xd0, 0x0b]).await?;
        let mut field = record.as_slice();
        if let Some(rest) = field.strip_prefix(b"VIN") {
            field = rest.trim_ascii_start();
            while matches!(field.first(), Some(b':' | b'=' | b' ' | b'-')) {
                field = &field[1..];
            }
        }
        if field.starts_with(expected) && !field.get(17).is_some_and(u8::is_ascii_alphanumeric) {
            return Ok(());
        }
    } else if reply.strip_prefix(&[0x62, 0xf1, 0x90]) == Some(expected) {
        return Ok(());
    }
    Err(IDENTITY)
}

async fn modes(client: &mut Client, energy: u8) -> Result<()> {
    if read(client, READ_ADS).await? != [1, 0x81] || read(client, READ_EXTMODE).await? != [0] {
        return Err(
            "Default session and extended mode off required. Leave programming uninterrupted.",
        );
    }
    match read(client, READ_ENERGY).await?.as_slice() {
        [v] if *v == energy => Ok(()),
        [0] => Err("Energy mode is already normal. No rescue needed."),
        _ => Err("Expected energy mode not confirmed. Stop and check the head unit."),
    }
}

async fn snapshot(client: &mut Client, gateway: Gateway, energy: u8) -> Result<Identity> {
    modes(client, energy).await?;
    let index: [u8; 3] = read(client, &[0x22, 0xf1, 0x50])
        .await?
        .try_into()
        .map_err(|_| IDENTITY)?;
    if index == [0; 3] || index == [0xff; 3] {
        return Err(IDENTITY);
    }
    same_vin(client, gateway.vin.as_bytes()).await?;
    let cafd = evo_cafd(&read(client, READ_SWHW).await?)?;
    modes(client, energy).await?;
    Ok(Identity {
        gateway,
        index,
        cafd,
    })
}

async fn connect() -> Result<(Client, Gateway)> {
    let gateway = unique_gateway(
        discovery::wired_answers()
            .map_err(|_| "Connect a single wired ENET interface with a link-local address.")?,
    )?;
    let client = Client::connect(gateway.ip, DIAG_PORT)
        .await
        .map_err(|_| LINK)?;
    Ok((client, gateway))
}

/// Read only. Run on a dedicated worker as gateway discovery blocks.
pub async fn check() -> Result<Checked> {
    let guard = ACTIVITY.try_lock().map_err(|_| BUSY)?;
    guard.available()?;
    let (mut client, gateway) = connect().await?;
    let identity = snapshot(&mut client, gateway, 3).await?;
    Ok(Checked {
        identity,
        at: Instant::now(),
    })
}

/// Only called after explicit safety confirmations and a masked suffix entry.
pub async fn rescue(checked: Checked, suffix: &str) -> Result<()> {
    let mut guard = ACTIVITY.try_lock().map_err(|_| BUSY)?;
    guard.available()?;
    if !checked.fresh() {
        return Err(EXPIRED);
    }
    if !checked.matches(suffix) {
        return Err(IDENTITY);
    }
    let (mut client, gateway) = connect().await?;
    apply(&mut client, gateway, checked, &mut guard).await
}

async fn apply(
    client: &mut Client,
    gateway: Gateway,
    checked: Checked,
    guard: &mut Activity,
) -> Result<()> {
    guard.available()?;
    if gateway != checked.identity.gateway
        || snapshot(client, gateway, 3).await? != checked.identity
    {
        return Err(IDENTITY);
    }
    if !checked.fresh() {
        return Err(EXPIRED);
    }
    // From here even a timeout or malformed acknowledgement consumes this attempt.
    guard.attempted = true;
    if exchange(client, ENERGY_OFF).await.map_err(|_| UNKNOWN)? != [0x71, 1, 0x0f, 0x0c] {
        return Err(UNKNOWN);
    }
    for _ in 0..2 {
        sleep(Duration::from_secs(1)).await;
        if snapshot(client, checked.identity.gateway.clone(), 0)
            .await
            .map_err(|_| UNKNOWN)?
            != checked.identity
        {
            return Err(UNKNOWN);
        }
    }
    Ok(())
}
