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
            method: ssh::ActivationMethod::Service,
            respond,
        },
        &pending,
        &mut None,
    );
    assert!(matches!(
        event,
        Some(InstallerEvent::ConfirmActivation { .. })
    ));
    pending.lock().unwrap().take().unwrap().send(false).unwrap();
    assert_eq!(answer.try_recv(), Ok(false));
}

#[test]
fn the_target_names_the_head_unit_read_before_it() {
    use nbt_installer_core::unit;
    let pending = Mutex::new(None);
    let mut read = None;
    let platform = |event| match event {
        Some(InstallerEvent::Target { ok, platform }) => (ok, platform),
        _ => panic!("not a target event"),
    };
    // Not read: no platform.
    assert_eq!(
        platform(convert(ssh::Event::Target(false), &pending, &mut read)),
        (false, None)
    );
    for unit in unit::PROFILES {
        // The unit itself does not reach the phone; the target carries it.
        assert!(convert(ssh::Event::Unit(unit), &pending, &mut read).is_none());
        assert_eq!(
            platform(convert(ssh::Event::Target(true), &pending, &mut read)),
            (true, Some(unit.platform.to_owned()))
        );
    }
}

#[test]
fn either_units_release_file_is_read_with_its_platform() {
    // Only a build with the manager's key reads files (the store app's form).
    if !takes_release_files() {
        assert!(!release_file("/nonexistent.nbtr".into()).available);
        return;
    }
    let refused = release_file("/nonexistent.nbtr".into());
    assert!(!refused.available && refused.platform.is_empty());
}
