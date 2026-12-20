// SPDX-License-Identifier: MPL-2.0
//! Native connection and command events, independent of action definitions.
use super::*;

/// What the session reports, as `ssh::Event` without its reply channel.
#[derive(uniffi::Enum)]
pub enum InstallerEvent {
    Message {
        text: String,
    },
    /// SSH did not answer; ask the user, then call `confirm_activation`.
    ConfirmActivation {
        host: String,
        hint: Option<String>,
    },
    Note {
        text: String,
    },
    /// Diagnostic detail, shown only with the debug log on.
    Detail {
        text: String,
    },
    Phase {
        index: u32,
        count: u32,
        label: String,
        bytes: u64,
    },
    Connected,
    /// Whether NBT Manager can be installed here; `platform` names the head
    /// unit (`qnx6.5-armv7le`, `qnx6.5-x86`), `None` when it was not read.
    Target {
        ok: bool,
        platform: Option<String>,
    },
    Progress {
        sent: u64,
        total: u64,
    },
    InstallFinished {
        ok: bool,
    },
    UpdateFinished {
        ok: bool,
    },
    /// The head unit has to restart to load the new plugin or apply new
    /// coding; offer a restart.
    RestartNeeded,
    /// The head unit's coding for apps (after Connect and each coding change):
    /// `known` false when it could not be read; `codable` offers Code for apps,
    /// `restorable` Restore coding.
    Coding {
        known: bool,
        coded: bool,
        codable: bool,
        restorable: bool,
    },
    ToolFinished {
        ok: bool,
        message: String,
    },
    LogFetched {
        system: bool,
        data: Vec<u8>,
    },
    /// The "Collect everything" report, to save as one file.
    Collected {
        data: Vec<u8>,
    },
    /// The session ended; nothing follows.
    Finished {
        message: String,
    },
}

#[uniffi::export(callback_interface)]
pub trait Listener: Send + Sync {
    fn on_event(&self, event: InstallerEvent);
}

/// `None` for an event the phone does not receive; `unit` keeps the head
/// unit read before `Target`, which carries its platform.
pub(super) fn convert(
    event: ssh::Event,
    pending: &Mutex<Option<oneshot::Sender<bool>>>,
    unit: &mut Option<&'static nbt_installer_core::unit::Profile>,
) -> Option<InstallerEvent> {
    use ssh::Event as E;
    Some(match event {
        E::Message(text) => InstallerEvent::Message { text: text.into() },
        E::ConfirmActivation {
            host,
            hint,
            respond,
            ..
        } => {
            *pending.lock().unwrap_or_else(|p| p.into_inner()) = Some(respond);
            InstallerEvent::ConfirmActivation { host, hint }
        }
        E::Host(_) => return None,
        E::Note(text) => InstallerEvent::Note { text },
        E::Detail(text) => InstallerEvent::Detail { text },
        E::Phase {
            index,
            count,
            label,
            bytes,
        } => InstallerEvent::Phase {
            index: index as u32,
            count: count as u32,
            label,
            bytes: bytes as u64,
        },
        E::Connected => InstallerEvent::Connected,
        E::Unit(read) => {
            *unit = Some(read);
            return None;
        }
        E::Target(ok) => InstallerEvent::Target {
            ok,
            platform: unit.map(|unit| unit.platform.to_owned()),
        },
        E::Progress { sent, total } => InstallerEvent::Progress {
            sent: sent as u64,
            total: total as u64,
        },
        E::InstallFinished(ok) => InstallerEvent::InstallFinished { ok },
        E::UpdateFinished(ok) => InstallerEvent::UpdateFinished { ok },
        E::RestartNeeded => InstallerEvent::RestartNeeded,
        E::Coding(status) => InstallerEvent::Coding {
            known: status.known,
            coded: status.coded,
            codable: status.codable,
            restorable: status.restorable,
        },
        // Phone apps run third-party plugin inspection in the signed JS actions bundle (`ACTIONS = true`);
        // preserve the existing UniFFI `InstallerEvent` ABI across Android and iOS builds.
        E::ThirdParty(_) => InstallerEvent::Detail {
            text: String::new(),
        },
        // The phone's display test runs in the JS actions bundle, which sends its own events.
        // The desktop's own tools: the phone's run in its signed actions.
        E::Display(_) | E::Pairing(_) | E::PairingFinished { .. } | E::CarScreen(_) => return None,
        E::BenchFinished { ok, message } => InstallerEvent::ToolFinished { ok, message },
        E::LogFetched { system, data } => InstallerEvent::LogFetched { system, data },
        E::Collected(data) => InstallerEvent::Collected { data },
        E::Finished(text) => InstallerEvent::Finished {
            message: text.into(),
        },
    })
}
