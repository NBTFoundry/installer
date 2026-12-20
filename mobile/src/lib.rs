// SPDX-License-Identifier: MPL-2.0
//! The installer for the phone app: the Windows installer's SSH session,
//! gateway search, activation relay and embedded release (`nbt-installer-core`)
//! behind a small UniFFI interface. Kotlin (Swift later) starts a [`Session`]
//! and receives [`InstallerEvent`]s through a [`Listener`].
//!
//! The phone never approves anything on the car's behalf: enabling SSH needs
//! the user's answer to `ConfirmActivation`, as in the Windows installer, and
//! nothing here installs without the user pressing Install or Update.

use nbt_installer_core::{bench, bundle, net, release, ssh};
use std::{
    net::Ipv4Addr,
    path::Path,
    sync::{Arc, Mutex, mpsc},
};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use zeroize::Zeroizing;

uniffi::setup_scaffolding!();
mod actions;
mod events;
pub use actions::*;
use events::convert;
pub use events::{InstallerEvent, Listener};

/// The installer core's version (its Cargo package version).
#[uniffi::export]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").into()
}

/// A manager release: the one built into this app, or one it downloaded.
#[derive(uniffi::Record)]
pub struct Release {
    pub available: bool,
    pub version: String,
    pub sequence: u64,
    /// One line for the log: verified, missing or failed.
    pub message: String,
    pub test_app: bool,
    /// The head unit it is for (`qnx6.5-armv7le`, `qnx6.5-x86`); empty when
    /// there is none. Install and Update refuse it on another unit.
    pub platform: String,
}

#[uniffi::export]
pub fn bundled_release() -> Release {
    let (bundle, message) = bundle::load();
    Release {
        available: bundle.is_some(),
        version: bundle
            .as_ref()
            .map(|b| b.version.clone())
            .unwrap_or_default(),
        sequence: bundle.as_ref().map(|b| b.sequence).unwrap_or(0),
        platform: bundle
            .as_ref()
            .map(|b| b.unit.platform.to_owned())
            .unwrap_or_default(),
        message,
        test_app: bundle::test_app().is_some(),
    }
}

/// Whether [`release_file`] can accept anything: the manager's public key is
/// built in. The store app embeds the key and no release.
#[uniffi::export]
pub fn takes_release_files() -> bool {
    bundle::takes_files()
}

/// The release formats [`release_file`] reads (`NBTRLS<n>`), so the app downloads
/// only a release this build can send.
#[uniffi::export]
pub fn release_formats() -> Vec<String> {
    release::FORMATS.iter().map(|f| (*f).to_owned()).collect()
}

/// A manager release the app downloaded, in a file of its own storage: usable
/// when it verifies with the built-in key and is not older than a built-in
/// release. Nothing is copied; a new release needs no new build of the app.
/// Either unit's release is taken; `platform` says which.
#[uniffi::export]
pub fn release_file(path: String) -> Release {
    let bundle = bundle::snapshot(Some(Path::new(&path)));
    Release {
        platform: bundle
            .as_ref()
            .map(|b| b.metadata.unit.platform.to_owned())
            .unwrap_or_default(),
        available: bundle.is_some(),
        version: bundle
            .as_ref()
            .map(|b| b.metadata.version.clone())
            .unwrap_or_default(),
        sequence: bundle.as_ref().map(|b| b.metadata.sequence).unwrap_or(0),
        message: match &bundle {
            Some(b) => format!(
                "Verified downloaded release: {} for the {} (sequence {}, compatibility {}).",
                b.metadata.version,
                b.metadata.unit.name,
                b.metadata.sequence,
                b.metadata.compatibility
            ),
            None => "The downloaded manager release was refused.".into(),
        },
        test_app: bundle::test_app().is_some(),
    }
}

/// Where and how to log in. The defaults are the NBT-EVO's published ones.
#[derive(uniffi::Record)]
pub struct Connection {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// The vehicle gateway's address; `None` searches for it.
    pub gateway: Option<String>,
}

#[uniffi::export]
pub fn default_connection() -> Connection {
    Connection {
        host: nbt_installer_core::DEFAULT_HOST.into(),
        port: nbt_installer_core::DEFAULT_PORT,
        user: nbt_installer_core::DEFAULT_USER.into(),
        password: nbt_installer_core::DEFAULT_PASSWORD.into(),
        gateway: None,
    }
}

/// The documented controller settings, to prefill the editor.
#[uniffi::export]
pub fn controller_config_example() -> String {
    bench::CONFIG_EXAMPLE.into()
}

/// One IPv4 address of the car's network and its prefix length.
#[derive(uniffi::Record)]
pub struct Address {
    pub ip: String,
    pub prefix: u8,
}

/// Android network handles (`Network.getNetworkHandle()`): the Wi-Fi ENET
/// adapter's Wi-Fi or the USB Ethernet cable for the car, mobile data for the
/// activation service. No car network with addresses: the phone shares its
/// Ethernet with the cable (tethering), reached through the routing table.
#[derive(uniffi::Record)]
pub struct Networks {
    pub car: Option<u64>,
    pub car_addresses: Vec<Address>,
    pub internet: Option<u64>,
}

/// `reason`, not `message`: Kotlin's exceptions already have a `message`.
#[derive(Debug, uniffi::Error)]
pub enum InstallerError {
    Invalid { reason: String },
}

impl std::fmt::Display for InstallerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid { reason } => f.write_str(reason),
        }
    }
}

impl std::error::Error for InstallerError {}

fn invalid(message: &str) -> InstallerError {
    InstallerError::Invalid {
        reason: message.into(),
    }
}

/// The same checks as the Windows installer's Connect.
fn settings(connection: Connection) -> Result<ssh::Settings, InstallerError> {
    let host = connection.host.trim().to_ascii_lowercase();
    let user = connection.user.trim().to_owned();
    if !ssh::valid_host(&host)
        || connection.port == 0
        || user.is_empty()
        || user.len() > 128
        || user.chars().any(char::is_control)
        || connection.password.is_empty()
        || connection.password.len() > 1024
    {
        return Err(invalid(
            "Enter a valid address, port, user name and password.",
        ));
    }
    let gateway = match connection.gateway.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(text) => Some(
            text.parse::<Ipv4Addr>()
                .ok()
                .filter(|ip| !ip.is_unspecified() && !ip.is_broadcast() && !ip.is_multicast() && !ip.is_loopback())
                .ok_or_else(|| invalid("Enter the gateway address as four numbers, such as 192.168.16.105, or leave it empty."))?,
        ),
    };
    Ok(ssh::Settings {
        host,
        port: connection.port,
        user,
        password: Zeroizing::new(connection.password),
        gateway,
        unit: &nbt_installer_core::unit::EVO,
    })
}

fn networks(networks: Networks) -> Result<net::Networks, InstallerError> {
    let mut addresses = Vec::new();
    for address in networks.car_addresses {
        let ip = address
            .ip
            .parse::<Ipv4Addr>()
            .map_err(|_| invalid("Invalid network address."))?;
        if address.prefix > 32 {
            return Err(invalid("Invalid network prefix."));
        }
        let mask = u32::MAX
            .checked_shl(32 - u32::from(address.prefix))
            .unwrap_or(0);
        addresses.push((ip, Ipv4Addr::from_bits(mask)));
    }
    Ok(net::Networks {
        car: networks.car,
        car_addresses: (networks.car.is_some() || !addresses.is_empty()).then_some(addresses),
        internet: networks.internet,
    })
}

#[derive(uniffi::Object)]
pub struct Session {
    commands: UnboundedSender<ssh::Command>,
    confirmation: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
}

#[uniffi::export]
impl Session {
    /// Connects in the background; events follow until `Finished`.
    #[uniffi::constructor]
    pub fn connect(
        connection: Connection,
        networks: Networks,
        listener: Box<dyn Listener>,
    ) -> Result<Arc<Self>, InstallerError> {
        let settings = settings(connection)?;
        net::configure(self::networks(networks)?);
        let (send, receive) = mpsc::channel();
        let commands = ssh::start_actions(settings, send);
        let confirmation = Arc::new(Mutex::new(None));
        let pending = confirmation.clone();
        std::thread::spawn(move || {
            let mut unit = None;
            while let Ok(event) = receive.recv() {
                let finished = matches!(event, ssh::Event::Finished(_));
                if let Some(event) = convert(event, &pending, &mut unit) {
                    listener.on_event(event);
                }
                if finished {
                    break;
                }
            }
        });
        Ok(Arc::new(Self {
            commands,
            confirmation,
        }))
    }

    /// The user's answer to `ConfirmActivation`.
    pub fn confirm_activation(&self, approve: bool) {
        if let Some(respond) = self
            .confirmation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = respond.send(approve);
        }
    }

    /// Ends the session, also while connecting or waiting for an answer.
    pub fn disconnect(&self) {
        self.confirm_activation(false);
        let _ = self.commands.send(ssh::Command::Disconnect);
    }
}

#[cfg(test)]
mod tests;
