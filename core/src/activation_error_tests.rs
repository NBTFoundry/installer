// SPDX-License-Identifier: MPL-2.0
use super::*;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;

/// A relay whose service reads the three opening frames, sends `messages`
/// and closes.
async fn relay_with_service(messages: &'static [&'static [u8]]) -> Result<bool, Error> {
    let car_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = car_listener.local_addr().unwrap();
    let server_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server_listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = server_listener.accept().await.unwrap();
        let mut ws = accept_async(socket).await.unwrap();
        for _ in 0..3 {
            ws.next().await.unwrap().unwrap();
        }
        for message in messages {
            ws.send(Message::Binary(message.to_vec().into()))
                .await
                .unwrap();
        }
        let _ = ws.close(None).await;
    });
    let result = timeout(
        Duration::from_secs(2),
        relay(gateway, &format!("ws://{address}"), |_| {}),
    )
    .await
    .unwrap();
    server.await.unwrap();
    // The car's side stays open (the listener's backlog) until the relay ends.
    drop(car_listener);
    result
}

#[tokio::test]
async fn unknown_message_then_close_names_its_shape_without_its_body() {
    // A synthetic unknown message, not an inferred service protocol.
    let error = relay_with_service(&[b"\x85PRIVATE_CANARY"])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("closed the connection"), "{error}");
    assert!(error.contains("tag 133, 15 bytes"), "{error}");
    assert!(!error.contains("PRIVATE_CANARY"));
}

#[tokio::test]
async fn unknown_message_is_skipped_before_the_result() {
    // As seen from the service in 2026-11: a tag 0x84 before the result.
    assert!(
        relay_with_service(&[b"\x84\0\0\0\x01z", b"\x83\x01"])
            .await
            .unwrap()
    );
}
