// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn core_version_matches_package_version() {
    let version = core_version();
    assert!(!version.is_empty());
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
}

#[test]
fn connection_fields_are_checked_as_on_the_computer() {
    let ok = settings(default_connection()).unwrap();
    assert_eq!(ok.host, "169.254.199.119");
    assert_eq!(ok.gateway, None);
    let typed = Connection {
        gateway: Some(" 192.168.16.105 ".into()),
        ..default_connection()
    };
    assert_eq!(
        settings(typed).unwrap().gateway,
        Some(Ipv4Addr::new(192, 168, 16, 105))
    );
    for bad in [
        Connection {
            host: "head unit".into(),
            ..default_connection()
        },
        Connection {
            port: 0,
            ..default_connection()
        },
        Connection {
            password: String::new(),
            ..default_connection()
        },
        Connection {
            gateway: Some("255.255.255.255".into()),
            ..default_connection()
        },
        Connection {
            gateway: Some("gateway".into()),
            ..default_connection()
        },
    ] {
        assert!(settings(bad).is_err());
    }
}

#[test]
fn prefixes_become_netmasks() {
    let converted = networks(Networks {
        car: Some(7),
        car_addresses: vec![
            Address {
                ip: "192.168.16.120".into(),
                prefix: 24,
            },
            Address {
                ip: "10.0.0.1".into(),
                prefix: 0,
            },
        ],
        internet: None,
    })
    .unwrap();
    assert_eq!(
        converted.car_addresses.unwrap(),
        [
            (
                Ipv4Addr::new(192, 168, 16, 120),
                Ipv4Addr::new(255, 255, 255, 0)
            ),
            (Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::UNSPECIFIED),
        ]
    );
    assert!(
        networks(Networks {
            car: None,
            car_addresses: vec![Address {
                ip: "1.2.3.4".into(),
                prefix: 33
            }],
            internet: None
        })
        .is_err()
    );
    // Nothing configured: the computer's own interfaces and routes.
    assert!(
        networks(Networks {
            car: None,
            car_addresses: vec![],
            internet: None
        })
        .unwrap()
        .car_addresses
        .is_none()
    );
}

#[test]
fn a_refused_activation_answer_reaches_the_session() {
    let pending = Mutex::new(None);
    let (respond, mut answer) = oneshot::channel();
    let event = convert(
        ssh::Event::ConfirmActivation {
            host: "h:22".into(),
            hint: None,
            respond,
        },
        &pending,
    );
    assert!(matches!(event, InstallerEvent::ConfirmActivation { .. }));
    pending.lock().unwrap().take().unwrap().send(false).unwrap();
    assert_eq!(answer.try_recv(), Ok(false));
}
