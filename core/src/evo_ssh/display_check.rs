// SPDX-License-Identifier: MPL-2.0
//! Standalone read-only ENET check. No SSH connection, gateway discovery,
//! identity reads, diagnostic session change or attempt to correct the state.
use super::{ADDR_HU, Client, DIAG_PORT, READ_ADS, READ_ENERGY, READ_EXTMODE, TESTER};
use std::{net::Ipv4Addr, time::Duration};
use tokio::time::{sleep, timeout};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Normal,
    FlashEnergy,
    NonDefault,
    Other,
    Changed,
    Unconfirmed,
}

#[derive(PartialEq)]
struct Sample {
    session: [u8; 2],
    energy: u8,
    extended: u8,
}

fn classify(first: &Sample, second: &Sample) -> Status {
    if first != second {
        return Status::Changed;
    }
    match (first.session, first.energy, first.extended) {
        (_, 3, 0 | 1) => Status::FlashEnergy,
        ([1, 0x81], 0, 0) => Status::Normal,
        ([1, 0x81], _, _) => Status::Other,
        _ => Status::NonDefault,
    }
}

// Validate both diagnostic addresses and the echoed identifier. Response
// pending never extends the deadline or causes another request to be sent.
async fn sample(client: &mut Client) -> Option<Sample> {
    let mut values = [0; 4];
    for (request, range) in [(READ_ADS, 0..2), (READ_ENERGY, 2..3), (READ_EXTMODE, 3..4)] {
        client.send(ADDR_HU, request).await.ok()?;
        loop {
            let (kind, payload) = client.read_frame().await.ok()?;
            if kind == 2 {
                continue;
            }
            if kind != 1 {
                return None;
            }
            let reply = payload.strip_prefix(&[ADDR_HU, TESTER])?;
            if reply == [0x7f, 0x22, 0x78] {
                continue;
            }
            let data = reply.strip_prefix(&[0x62, request[1], request[2]])?;
            if data.len() != range.len() {
                return None;
            }
            values[range].copy_from_slice(data);
            break;
        }
    }
    let [session, detail, energy, extended] = values;
    if extended > 1 {
        return None;
    }
    Some(Sample {
        session: [session, detail],
        energy,
        extended,
    })
}

async fn check_at(ip: Ipv4Addr, port: u16) -> Option<Status> {
    let mut client = Client::connect(ip, port).await.ok()?;
    let first = sample(&mut client).await?;
    sleep(Duration::from_secs(2)).await;
    let second = sample(&mut client).await?;
    Some(classify(&first, &second))
}

/// Use the supplied gateway only. A failed check returns no raw vehicle data.
pub async fn check(ip: Ipv4Addr) -> Status {
    timeout(Duration::from_secs(25), check_at(ip, DIAG_PORT))
        .await
        .ok()
        .flatten()
        .unwrap_or(Status::Unconfirmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn both_complete_samples_must_agree() {
        let sample = |session, energy, extended| Sample {
            session,
            energy,
            extended,
        };
        let normal = sample([1, 0x81], 0, 0);
        assert_eq!(classify(&normal, &normal), Status::Normal);
        for (other, status) in [
            (sample([1, 0x81], 3, 0), Status::FlashEnergy),
            (sample([1, 0x81], 3, 1), Status::FlashEnergy),
            (sample([3, 0x85], 0, 0), Status::NonDefault),
            (sample([1, 0x81], 0, 1), Status::Other),
            (sample([1, 0x81], 2, 0), Status::Other),
        ] {
            assert_eq!(classify(&normal, &other), Status::Changed);
            assert_eq!(classify(&other, &other), status);
        }
    }

    async fn simulate(bad: Option<Vec<u8>>) -> Option<Status> {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            for _ in 0..2 {
                for (did, data) in [
                    ([0xf1, 0x86], &[1, 0x81][..]),
                    ([0x10, 0x0a], &[3][..]),
                    ([0x10, 0x0e], &[0][..]),
                ] {
                    let mut request = [0; 11];
                    stream.read_exact(&mut request).await.unwrap();
                    assert_eq!(
                        request,
                        [0, 0, 0, 5, 0, 1, TESTER, ADDR_HU, 0x22, did[0], did[1]]
                    );
                    if let Some(frame) = &bad {
                        stream.write_all(frame).await.unwrap();
                        return;
                    }
                    let mut reply = vec![0x62, did[0], did[1]];
                    reply.extend_from_slice(data);
                    stream
                        .write_all(&super::super::tests::hsfz_reply(&reply))
                        .await
                        .unwrap();
                }
            }
            // Even after consistent flash energy there must be no seventh request.
            assert_eq!(stream.read(&mut [0; 1]).await.unwrap(), 0);
        });
        let result = check_at(Ipv4Addr::LOCALHOST, port).await;
        server.await.unwrap();
        result
    }

    #[tokio::test]
    async fn only_six_reads_and_no_recovery_request() {
        assert_eq!(simulate(None).await, Some(Status::FlashEnergy));
    }

    #[tokio::test]
    async fn rejects_malformed_or_misdirected_session_replies() {
        use super::super::tests::hsfz_reply;
        let mut wrong_source = hsfz_reply(&[0x62, 0xf1, 0x86, 1, 0x81]);
        wrong_source[6] = 0;
        for bad in [
            wrong_source,
            hsfz_reply(&[0x62, 0xf1, 0x86, 1]),
            hsfz_reply(&[0x62, 0xf1, 0x86, 1, 0x81, 0]),
            hsfz_reply(&[0x62, 0x10, 0x0a, 1, 0x81]),
            hsfz_reply(&[0x7f, 0x22, 0x22]),
        ] {
            assert_eq!(simulate(Some(bad)).await, None);
        }
    }
}
