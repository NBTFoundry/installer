// SPDX-License-Identifier: MPL-2.0
use super::*;
use std::net::Ipv4Addr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn gateway() -> Gateway {
    Gateway {
        ip: Ipv4Addr::new(169, 254, 1, 1),
        address: 0x10,
        mac: "A0".repeat(6),
        vin: format!("{}{}", "X".repeat(10), "ABCDEFG"),
    }
}

fn checked() -> Checked {
    Checked {
        identity: Identity {
            gateway: gateway(),
            index: [1, 2, 3],
            cafd: [0, 0, 0x1e, 0xf6, 1, 2, 3],
        },
        at: Instant::now(),
    }
}

#[test]
fn reject_conflicting_gateways_or_malformed_identity() {
    let g = gateway();
    assert!(unique_gateway(vec![g.clone(), g.clone()]).is_ok());
    assert!(unique_gateway(vec![]).is_err());
    for other in [
        Gateway {
            ip: Ipv4Addr::LOCALHOST,
            ..g.clone()
        },
        Gateway {
            vin: "X".repeat(17),
            ..g.clone()
        },
        Gateway {
            vin: "I".repeat(17),
            ..g.clone()
        },
    ] {
        assert!(unique_gateway(vec![other]).is_err());
    }
    let mut other = g.clone();
    other.mac = "B0".repeat(6);
    assert!(unique_gateway(vec![other, g]).is_err());
}

#[test]
fn only_one_supported_revision() {
    let mut data = vec![1, 0, 0, 1, 0, 5, 0, 0, 0x1e, 0xf6, 1, 2, 3];
    assert_eq!(evo_cafd(&data).unwrap(), checked().identity.cafd);
    data[9] = 0;
    assert!(evo_cafd(&data).is_err());
    data[9] = 0xf6;
    data[3] = 2;
    assert!(evo_cafd(&data).is_err());
    data.extend_from_within(5..);
    assert!(evo_cafd(&data).is_err());
}

#[tokio::test]
async fn confirmation_gates_before_discovery() {
    assert!(checked().matches("abcdefg"));
    let mut old = checked();
    old.at -= Duration::from_secs(121);
    assert_eq!(rescue(old, "abcdefg").await, Err(EXPIRED));
    assert_eq!(rescue(checked(), "wrong").await, Err(IDENTITY));
    assert_eq!(rescue(checked(), "abcdefh").await, Err(IDENTITY));
    let guard = ACTIVITY.lock().await;
    assert_eq!(rescue(checked(), "abcdefg").await, Err(BUSY));
    drop(guard);
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum Case {
    Normal,
    BadSession,
    Extended,
    Transport,
    WrongSource,
    WrongDestination,
    WrongDid,
    Refused,
    DifferentVin,
    DifferentRevision,
    DifferentIndex,
    Drift,
    BadAck,
    LostAck,
    Reverted,
    Swapped,
    Fallback,
}

// The server validates every request and records the energy samples after
// the sole permitted change. Identity data is synthetic and never printed.
async fn exercise(case: Case, ticket: Checked, blocked: bool) -> (Result<()>, usize, usize) {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let mut client = Client::connect(Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port())
        .await
        .unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (mut writes, mut before, mut after) = (0, 0, 0);
        loop {
            let Ok(length) = socket.read_u32().await else {
                break;
            };
            assert_eq!(socket.read_u16().await.unwrap(), 1);
            let mut payload = vec![0; length as usize];
            socket.read_exact(&mut payload).await.unwrap();
            assert_eq!(&payload[..2], &[TESTER, ADDR_HU]);
            let request = &payload[2..];
            let mut reply = match request {
                READ_ADS if case == Case::BadSession => vec![0x62, 0xf1, 0x86, 1],
                READ_ADS => vec![0x62, 0xf1, 0x86, 1, 0x81],
                READ_EXTMODE => vec![0x62, 0x10, 0x0e, u8::from(case == Case::Extended)],
                READ_ENERGY => {
                    let energy = if writes == 0 {
                        before += 1;
                        match case {
                            Case::Transport => 2,
                            Case::Drift if before == 2 => 0,
                            _ => 3,
                        }
                    } else {
                        after += 1;
                        if case == Case::Reverted && after > 2 {
                            3
                        } else {
                            0
                        }
                    };
                    vec![0x62, 0x10, 0x0a, energy]
                }
                [0x22, 0xf1, 0x50] => vec![
                    0x62,
                    0xf1,
                    0x50,
                    1,
                    2,
                    if case == Case::DifferentIndex { 4 } else { 3 },
                ],
                READ_VIN if case == Case::Fallback => vec![0x7f, 0x22, 0x31],
                READ_VIN if case == Case::Refused => vec![0x7f, 0x22, 0x22],
                READ_VIN | [0x22, 0xd0, 0x0b] => {
                    let mut v = vec![0x62, request[1], request[2]];
                    if case == Case::Fallback {
                        v.extend_from_slice(b"VIN: ");
                    }
                    v.extend_from_slice(gateway().vin.as_bytes());
                    if case == Case::DifferentVin || (case == Case::Swapped && writes > 0) {
                        v[3] = b'Z';
                    }
                    v
                }
                READ_SWHW => vec![
                    0x62,
                    0xf1,
                    1,
                    1,
                    0,
                    0,
                    1,
                    5,
                    0,
                    0,
                    0x1e,
                    0xf6,
                    1,
                    2,
                    if case == Case::DifferentRevision {
                        4
                    } else {
                        3
                    },
                ],
                ENERGY_OFF => {
                    writes += 1;
                    assert_eq!(before, 2);
                    if case == Case::LostAck {
                        break;
                    }
                    let mut ack = vec![0x71, 1, 0x0f, 0x0c];
                    if case == Case::BadAck {
                        ack.push(0);
                    }
                    ack
                }
                _ => panic!("unexpected diagnostic request"),
            };
            if case == Case::WrongDid {
                reply[1] = 0;
            }
            let mut frame = super::super::hsfz_frame(ADDR_HU, &reply);
            frame.swap(6, 7);
            if case == Case::WrongSource {
                frame[6] = 0;
            }
            if case == Case::WrongDestination {
                frame[7] = 0;
            }
            socket.write_all(&frame).await.unwrap();
        }
        (writes, after)
    });
    let mut activity = Activity {
        unverified: blocked,
        attempted: false,
    };
    let result = apply(&mut client, gateway(), ticket, &mut activity).await;
    if activity.attempted {
        assert!(
            apply(&mut client, gateway(), checked(), &mut activity)
                .await
                .is_err()
        );
    }
    drop(client);
    let (writes, after) = server.await.unwrap();
    assert_eq!(activity.attempted, writes == 1);
    (result, writes, after)
}

#[tokio::test]
async fn fail_closed_before_changing_anything() {
    for case in [
        Case::BadSession,
        Case::Extended,
        Case::Transport,
        Case::WrongSource,
        Case::WrongDestination,
        Case::WrongDid,
        Case::Refused,
        Case::DifferentVin,
        Case::DifferentRevision,
        Case::DifferentIndex,
        Case::Drift,
    ] {
        let (result, writes, _) = exercise(case, checked(), false).await;
        assert!(result.is_err() && writes == 0, "{case:?}");
    }
    let mut changed = checked();
    changed.identity.gateway.mac = "B0".repeat(6);
    assert_eq!(
        exercise(Case::Normal, changed, false).await,
        (Err(IDENTITY), 0, 0)
    );
    assert_eq!(
        exercise(Case::Normal, checked(), true).await,
        (Err(BUSY), 0, 0)
    );
}

#[tokio::test]
async fn never_retry_uncertain_changes() {
    for case in [Case::LostAck, Case::BadAck, Case::Reverted, Case::Swapped] {
        let (result, writes, _) = exercise(case, checked(), false).await;
        assert_eq!((result, writes), (Err(UNKNOWN), 1), "{case:?}");
    }
}

#[tokio::test]
async fn one_change_and_two_complete_verifications() {
    for case in [Case::Normal, Case::Fallback] {
        assert_eq!(exercise(case, checked(), false).await, (Ok(()), 1, 4));
    }
}
