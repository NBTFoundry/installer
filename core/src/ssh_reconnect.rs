// SPDX-License-Identifier: MPL-2.0
//! Check the actual SSH endpoint after an approved enable-SSH operation.
use super::{
    Command, Event, Found, SEARCH_AFTER_ACTIVATION, Settings, connect_tcp, find_elsewhere,
};
use std::{net::Ipv4Addr, sync::mpsc, time::Duration, time::Instant};

const EVO_RESTART_PATIENCE: Duration = Duration::from_secs(120);
use tokio::sync::mpsc::UnboundedReceiver;

pub(super) async fn after_activation(
    activation: Result<bool, String>,
    settings: &mut Settings,
    events: &mpsc::Sender<Event>,
    commands: &mut UnboundedReceiver<Command>,
    gateway: Ipv4Addr,
    direct: bool,
) -> Result<Found, &'static str> {
    let confirmed = match activation {
        Ok(true) => true,
        Ok(false) => return Err("The activation service reported failure; SSH is not enabled."),
        Err(error) => {
            let _ = events.send(Event::Note(format!(
                "Activation did not complete: {error}. Checking whether SSH became reachable…"
            )));
            false
        }
    };
    if confirmed {
        let _ = events.send(Event::Message("SSH enabled; connecting…"));
    }
    let attempts = if direct {
        if confirmed { 10 } else { 1 }
    } else {
        0
    };
    for i in 0..attempts {
        tokio::select! {
            attempt = connect_tcp(&settings.host, settings.port) => if let Some(stream) = attempt {
                return Ok(Found::Direct(stream));
            },
            _ = commands.recv() => return Err("Connection cancelled."),
        }
        if i + 1 < attempts {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
                _ = commands.recv() => return Err("Connection cancelled."),
            }
        }
    }
    let patience = if direct || !confirmed {
        Duration::ZERO
    } else {
        SEARCH_AFTER_ACTIVATION
    };
    let found = tokio::select! {
        (found, _) = find_elsewhere(settings, events, vec![gateway], patience) => found,
        _ = commands.recv() => return Err("Connection cancelled."),
    };
    if found.is_empty() {
        if !direct && confirmed {
            let _ = events.send(Event::Note(format!(
                "Nothing on the car's network accepted SSH within {} seconds. Diagnostic \
                 Wi-Fi adapters such as MHD's relay only the gateway's diagnostic port, \
                 never the head unit: use the ENET cable instead. With an adapter that \
                 does share the car's network, type the head unit's address on it under \
                 Connection settings and press Connect.",
                SEARCH_AFTER_ACTIVATION.as_secs()
            )));
        }
        return Err(if confirmed {
            "Activation reported success, but SSH did not become reachable."
        } else {
            "Activation did not complete and SSH did not become reachable."
        });
    }
    Ok(Found::Discovered(found))
}

/// Waits for the NBT EVO to restart after the offline starter.cfg flash: the
/// write only takes effect after the reboot, which takes about a minute. Only
/// called from the `evo_offline_unlock`-gated offer in `ssh.rs`.
#[cfg_attr(not(feature = "evo_offline_unlock"), allow(dead_code))]
pub(super) async fn after_evo_unlock(
    settings: &Settings,
    events: &mpsc::Sender<Event>,
    commands: &mut UnboundedReceiver<Command>,
    gateway: Ipv4Addr,
    direct: bool,
) -> Result<Found, &'static str> {
    let _ = events.send(Event::Message("Waiting for the head unit to restart…"));
    if direct {
        let deadline = Instant::now() + EVO_RESTART_PATIENCE;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let attempt = tokio::select! {
                result = tokio::time::timeout(
                    remaining.min(Duration::from_secs(5)),
                    connect_tcp(&settings.host, settings.port),
                ) => result,
                _ = commands.recv() => return Err("Connection cancelled."),
            };
            if let Ok(Some(stream)) = attempt {
                return Ok(Found::Direct(stream));
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(2)) => {},
                _ = commands.recv() => return Err("Connection cancelled."),
            }
        }
    }
    let patience = if direct {
        Duration::ZERO
    } else {
        EVO_RESTART_PATIENCE
    };
    let found = tokio::select! {
        (found, _) = find_elsewhere(settings, events, vec![gateway], patience) => found,
        _ = commands.recv() => return Err("Connection cancelled."),
    };
    if found.is_empty() {
        return Err(
            "SSH did not become reachable after the offline unlock; wait a minute and press Connect.",
        );
    }
    Ok(Found::Discovered(found))
}

/// Connects at the address where the NBT diagnostic race just opened
/// SSH (`settings.host`). The address answered on port 6801, so no network
/// search is needed; retry briefly while sshd comes up.
pub(super) async fn after_original_enable(
    settings: &Settings,
    events: &mpsc::Sender<Event>,
    commands: &mut UnboundedReceiver<Command>,
) -> Result<Found, &'static str> {
    for i in 0..10 {
        tokio::select! {
            attempt = connect_tcp(&settings.host, settings.port) => if let Some(stream) = attempt {
                return Ok(Found::Direct(stream));
            },
            _ = commands.recv() => return Err("Connection cancelled."),
        }
        if i + 1 < 10 {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
                _ = commands.recv() => return Err("Connection cancelled."),
            }
        }
    }
    let _ = events.send(Event::Note(format!(
        "SSH was enabled on the NBT at {}, but port {} did not open.",
        settings.host, settings.port
    )));
    Err("SSH was enabled on the NBT, but its SSH port did not open.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use zeroize::Zeroizing;

    #[tokio::test]
    async fn protocol_error_after_enabling_ssh_still_connects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut settings = Settings {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            user: "root".into(),
            password: Zeroizing::new(String::new()),
            gateway: None,
            unit: &crate::unit::EVO,
        };
        let (events, notes) = mpsc::channel();
        let (_send, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let connected = after_activation(
            Err("Invalid activation response".into()),
            &mut settings,
            &events,
            &mut commands,
            Ipv4Addr::LOCALHOST,
            true,
        )
        .await;
        assert!(connected.is_ok(), "SSH is already accepting: {connected:?}");
        assert!(matches!(connected.unwrap(), Found::Direct(_)));
        let notes: Vec<_> = notes.try_iter().collect();
        assert!(notes.iter().any(|event| matches!(event, Event::Note(text) if text.contains("Invalid activation response"))));
        assert!(
            !notes
                .iter()
                .any(|event| matches!(event, Event::Message("SSH enabled; connecting…")))
        );
        assert!(listener.accept().await.is_ok());
    }

    #[tokio::test]
    async fn explicit_refusal_does_not_attempt_ssh() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut settings = Settings {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            user: "root".into(),
            password: Zeroizing::new(String::new()),
            gateway: None,
            unit: &crate::unit::EVO,
        };
        let (events, _notes) = mpsc::channel();
        let (_send, mut commands) = tokio::sync::mpsc::unbounded_channel();
        assert!(
            after_activation(
                Ok(false),
                &mut settings,
                &events,
                &mut commands,
                Ipv4Addr::LOCALHOST,
                true
            )
            .await
            .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(20), listener.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn failed_activation_check_can_be_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut settings = Settings {
            host: "127.0.0.1".into(),
            port,
            user: "root".into(),
            password: Zeroizing::new(String::new()),
            gateway: None,
            unit: &crate::unit::EVO,
        };
        let (events, _notes) = mpsc::channel();
        let (send, mut commands) = tokio::sync::mpsc::unbounded_channel();
        send.send(Command::Disconnect).unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            after_activation(
                Err("Invalid activation response".into()),
                &mut settings,
                &events,
                &mut commands,
                Ipv4Addr::LOCALHOST,
                true,
            ),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err("Connection cancelled.")));
    }

    #[tokio::test]
    async fn failed_activation_on_indirect_network_stops_immediately() {
        let mut settings = Settings {
            host: "169.254.199.119".into(),
            port: 22,
            user: "root".into(),
            password: Zeroizing::new(String::new()),
            gateway: None,
            unit: &crate::unit::EVO,
        };
        let (events, _notes) = mpsc::channel();
        let (_send, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            after_activation(
                Err("name lookup failed: No address associated with hostname".into()),
                &mut settings,
                &events,
                &mut commands,
                Ipv4Addr::LOCALHOST,
                false,
            ),
        )
        .await
        .expect("must not wait 60s when activation never succeeded");
        assert!(matches!(
            result,
            Err("Activation did not complete and SSH did not become reachable.")
        ));
    }

    #[tokio::test]
    async fn original_enable_connects_at_the_address_that_answered() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let settings = Settings {
            host: "127.0.0.1".into(),
            port,
            user: "root".into(),
            password: Zeroizing::new(String::new()),
            gateway: None,
            unit: &crate::unit::ORIGINAL_NBT,
        };
        let (events, _notes) = mpsc::channel();
        let (_send, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let connected = after_original_enable(&settings, &events, &mut commands)
            .await
            .expect("SSH listener accepts");
        assert!(matches!(connected, Found::Direct(_)));
        assert!(listener.accept().await.is_ok());
    }
}
