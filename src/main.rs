#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
// SPDX-License-Identifier: GPL-3.0-or-later

mod display_check;
mod licenses;
mod pairing;
mod terminal;

use nbt_installer_core::{
    DEFAULT_HOST, DEFAULT_PASSWORD, DEFAULT_PORT, DEFAULT_USER, activation, bench, bundle, coding,
    fetch, pair, screen, ssh, third_party, unit,
};

use eframe::egui::{self, FontId, RichText};
use std::{
    io::Write as _,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use zeroize::Zeroizing;

/// Log lines kept on screen; older ones are dropped (the log file keeps all).
const LOG_LINES: usize = 2000;

struct Line {
    /// Seconds since the installer started.
    at: f32,
    /// Diagnostic detail, shown only with the debug log on.
    detail: bool,
    text: String,
}

struct App {
    licenses: licenses::View,
    display_check: Option<display_check::View>,
    host: String,
    port: String,
    user: String,
    password: Zeroizing<String>,
    /// The vehicle gateway for enabling SSH; empty searches the cable.
    gateway: String,
    log: Vec<Line>,
    /// Show diagnostic detail and write the log to a file; off by default.
    debug: bool,
    receiver: Option<mpsc::Receiver<ssh::Event>>,
    commands: Option<UnboundedSender<ssh::Command>>,
    activation_confirmation: Option<(
        String,
        Option<String>,
        ssh::ActivationMethod,
        oneshot::Sender<bool>,
    )>,
    /// The offline-flash risk acknowledgement, reset for every prompt.
    offline_ack: bool,
    connected: bool,
    target: bool,
    /// The head unit connected to, once read.
    car: Option<&'static unit::Profile>,
    /// The head unit whose NBT Manager release Install and Update send: the
    /// one connected to, else the user's choice (kept in `data`).
    unit: &'static unit::Profile,
    bundle: Option<bundle::Bundle>,
    /// Whether `bundle` is a beta (pre-release), as far as known.
    beta: bool,
    /// The sequence of the release built in (test kits only).
    own: Option<u64>,
    /// Offer betas: the newest release, whatever it is. Off unless the user
    /// asked for them (kept in `data`).
    betas: bool,
    /// The version the user chose instead of the newest (kept in `data`).
    version: Option<String>,
    /// The releases the catalog offered at the last look-up, newest first.
    listed: Vec<fetch::Offer>,
    /// The installer's data folder: the downloaded release and the user's
    /// choices; none in tests.
    data: Option<PathBuf>,
    /// The look-up and download of a release, while it runs.
    fetching: Option<mpsc::Receiver<fetch::Event>>,
    /// Bytes downloaded and to download.
    fetched: (usize, usize),
    updating: bool,
    /// The current operation's step: index from 0, step count and label.
    phase: Option<(usize, usize, String)>,
    /// Bytes sent and to send in the current step.
    progress: (usize, usize),
    /// When the current transfer first reported progress, and how far it was.
    progress_since: Option<(std::time::Instant, usize)>,
    test_app: Option<ssh::TestApp>,
    controller_config: String,
    confirm_removal: bool,
    /// The head unit's coding for apps, as last read.
    coding: coding::Status,
    /// Code for apps or Restore coding, waiting for the user's confirmation.
    confirm_coding: Option<bench::Action>,
    /// Coding checked, waiting for the user's confirmation.
    confirm_checked: bool,
    /// Third-party plugins and companion installs detected on the head unit.
    third_party: third_party::Status,
    /// Third-party item waiting for the user's confirmation before removal.
    confirm_third_party: Option<third_party::Item>,
    /// Pre-install third-party cleanup prompt waiting for user choice.
    confirm_preinstall_cleanup: bool,
    /// Start Install once the confirmed pre-install cleanup finishes cleanly.
    pending_install_after_cleanup: bool,
    /// The head unit has to restart to load the new plugin or apply new
    /// coding: offer it once the operation that asked has finished.
    restart_prompt: bool,
    /// The display test's next question (the test picture, then what was
    /// seen), asked once its run has finished.
    display_next: Option<bench::DisplayNext>,
    /// The Pair a phone window (NBT), open until closed.
    pairing: Option<pairing::View>,
    /// Whether NBT Manager uses the car screen (NBT), as last read.
    car_screen: Option<screen::State>,
    /// With the debug log on, every line is also written here.
    log_file: Option<std::fs::File>,
    started: std::time::Instant,
}

/* Where the installer log and fetched debug logs go: Documents\NBT Manager logs, else the app's data folder. */
fn log_folder() -> Option<std::path::PathBuf> {
    directories::UserDirs::new()
        .and_then(|dirs| dirs.document_dir().map(|dir| dir.join("NBT Manager logs")))
        .or_else(|| {
            directories::ProjectDirs::from("net", "nbt-manager", "installer")
                .map(|dirs| dirs.data_local_dir().join("logs"))
        })
}

impl Default for App {
    fn default() -> Self {
        let (bundle, release_message) = bundle::load();
        let test_app = bundle::test_app();
        Self {
            licenses: licenses::View::default(),
            display_check: None,
            host: DEFAULT_HOST.into(),
            port: DEFAULT_PORT.to_string(),
            user: DEFAULT_USER.into(),
            password: Zeroizing::new(DEFAULT_PASSWORD.to_owned()),
            gateway: String::new(),
            log: [
                "Address and password are prefilled: press Connect. If SSH does not answer, the installer offers to enable it.".to_owned(),
                release_message,
            ]
            .into_iter()
            .map(|text| Line { at: 0.0, detail: false, text })
            .collect(),
            debug: false,
            receiver: None,
            commands: None,
            activation_confirmation: None,
            offline_ack: false,
            connected: false,
            target: false,
            car: None,
            unit: bundle.as_ref().map_or(&unit::EVO, |bundle| bundle.unit),
            own: bundle.as_ref().map(|bundle| bundle.sequence),
            bundle,
            beta: false,
            betas: false,
            version: None,
            listed: Vec::new(),
            data: None,
            fetching: None,
            fetched: (0, 0),
            updating: false,
            phase: None,
            progress: (0, 0),
            progress_since: None,
            test_app,
            controller_config: bench::CONFIG_EXAMPLE.to_owned(),
            confirm_removal: false,
            coding: coding::Status::default(),
            confirm_coding: None,
            confirm_checked: false,
            third_party: third_party::Status::default(),
            confirm_third_party: None,
            confirm_preinstall_cleanup: false,
            pending_install_after_cleanup: false,
            restart_prompt: false,
            display_next: None,
            pairing: None,
            car_screen: None,
            log_file: None,
            started: std::time::Instant::now(),
        }
    }
}

impl App {
    /// The installer as started, with its data folder `data`: the release an
    /// earlier download left there, then the release file given on the
    /// command line. Without a release built in, and without a file, it looks
    /// up the chosen or newest release online at once.
    fn started(data: Option<PathBuf>, file: Option<PathBuf>) -> Self {
        let mut app = Self {
            betas: data
                .as_deref()
                .is_some_and(|folder| folder.join(BETAS).exists()),
            ..Self::default()
        };
        // A release built in decides the unit; otherwise the last one chosen.
        if app.own.is_none()
            && let Some(chosen) = data
                .as_deref()
                .and_then(|folder| std::fs::read_to_string(folder.join(UNIT)).ok())
                .and_then(|text| unit::by_platform(text.trim()))
        {
            app.unit = chosen;
        }
        app.data = data;
        app.version = app.kept_version();
        app.take_kept();
        match file {
            Some(file) => app.take_file(&file, None),
            None if app.own.is_none() && bundle::takes_files() => app.fetch(),
            None => {}
        }
        app
    }

    /// The release of the chosen unit an earlier download left, when it is
    /// newer than any built in.
    fn take_kept(&mut self) {
        if let Some((kept, beta)) = self
            .data
            .as_deref()
            .and_then(|folder| fetch::kept(&folder.join(RELEASES), self.unit))
        {
            self.log(format!(
                "Using the release downloaded earlier: NBT Manager {}{} for the {}.",
                kept.version,
                beta_tag(beta),
                kept.unit.name
            ));
            self.bundle = Some(kept);
            self.beta = beta;
        }
    }

    /// The version chosen for the unit's releases, kept in `data`.
    fn kept_version(&self) -> Option<String> {
        self.data
            .as_deref()
            .and_then(|folder| std::fs::read_to_string(folder.join(version_file(self.unit))).ok())
            .map(|text| text.trim().to_owned())
            .filter(|version| plain_version(version))
    }

    /// Install and Update send `unit`'s NBT Manager from now on: the release
    /// downloaded for it earlier, then the chosen or newest one online. A
    /// release built in (a test kit) is for its unit only.
    fn select_unit(&mut self, unit: &'static unit::Profile) {
        if unit == self.unit {
            return;
        }
        if self.own.is_some() {
            self.log(format!(
                "This installer carries NBT Manager for the {} only: for the {}, use the published installer.",
                self.unit.name, unit.name
            ));
            return;
        }
        self.log(format!(
            "Install and Update send NBT Manager for the {} from now on.",
            unit.name
        ));
        if let Some(needs) = unit.ssh_unlock {
            self.log(needs);
        }
        self.set_unit(unit);
        self.bundle = None;
        self.beta = false;
        self.take_kept();
        if bundle::takes_files() {
            self.fetch();
        }
    }

    /// The unit chosen, kept for the next start with its own version choice.
    fn set_unit(&mut self, unit: &'static unit::Profile) {
        // What was prefilled for the other unit; anything typed stays.
        if self.receiver.is_none() {
            if self.host == self.unit.address {
                self.host = unit.address.into();
            }
            if unit.ssh_unlock.is_some() && *self.password == DEFAULT_PASSWORD {
                self.password.clear();
            } else if unit.ssh_unlock.is_none() && self.password.is_empty() {
                *self.password = DEFAULT_PASSWORD.into();
            }
        }
        self.unit = unit;
        self.keep(
            UNIT,
            (unit != &unit::EVO).then_some(unit.platform.as_bytes()),
        );
        self.version = self.kept_version();
        self.listed.clear();
    }

    /// Install and Update send the release in `path` from now on, when it is
    /// a signed NBT Manager release this installer may send, for the head
    /// unit connected to if any. `download`: whether it is a beta, for a
    /// release this installer downloaded for the chosen unit.
    fn take_file(&mut self, path: &Path, download: Option<bool>) {
        match bundle::supplied_file(path) {
            Some(taken) if download.is_some() && taken.unit != self.unit => self.log(format!(
                "The download is not NBT Manager for the {}: it is not used.",
                self.unit.name
            )),
            Some(taken) if self.car.is_some_and(|car| car != taken.unit) => {
                let car = self.car.unwrap_or(taken.unit);
                self.log(format!(
                    "{} is NBT Manager for the {}, and this head unit is an {}: it is not used. Take the {}'s release (nbt-manager-<version>{}.nbtr).",
                    path.display(),
                    taken.unit.name,
                    car.name,
                    car.name,
                    car.tag,
                ));
            }
            Some(taken) => {
                let beta = download.unwrap_or(false);
                if taken.unit != self.unit {
                    self.set_unit(taken.unit);
                }
                self.log(match download {
                    Some(_) => format!(
                        "Downloaded. Install and Update now send NBT Manager {}{} for the {}, sequence {}.",
                        taken.version,
                        beta_tag(beta),
                        taken.unit.name,
                        taken.sequence
                    ),
                    None => format!(
                        "Install and Update now send NBT Manager {} for the {} (sequence {}), from {}.",
                        taken.version,
                        taken.unit.name,
                        taken.sequence,
                        path.display()
                    ),
                });
                self.bundle = Some(taken);
                self.beta = beta;
            }
            None if !bundle::takes_files() => {
                self.log("This development build has no key to check a release file with.")
            }
            None => self.log(format!(
                "{} cannot be used: it is not a signed NBT Manager release for these head units, or it is older than the one in this installer.",
                path.display()
            )),
        }
    }

    /// Looks up the NBT Manager releases online and downloads the chosen
    /// version, else the newest (betas included or not), unless it is the one
    /// in use.
    fn fetch(&mut self) {
        let Some(folder) = self.data.as_ref().map(|data| data.join(RELEASES)) else {
            self.log("Cannot find a folder to keep a downloaded release in.");
            return;
        };
        let request = fetch::Request {
            unit: self.unit,
            compatibility: self.bundle.as_ref().map_or_else(
                || DEFAULT_COMPATIBILITY.to_owned(),
                |bundle| bundle.compatibility.clone(),
            ),
            betas: self.betas,
            version: self.version.clone(),
            have: self.bundle.as_ref().map(|bundle| bundle.sequence),
            oldest: self.own.unwrap_or(0),
            folder,
        };
        let (send, receive) = mpsc::channel();
        fetch::start(request, send);
        self.fetching = Some(receive);
        self.fetched = (0, 0);
        let unit = self.unit.name;
        self.log(match (&self.version, self.betas) {
            (Some(version), _) => {
                format!("Looking up NBT Manager {version} for the {unit} online…")
            }
            (None, true) => format!(
                "Looking up the newest NBT Manager release for the {unit} online, betas included…"
            ),
            (None, false) => {
                format!("Looking up the newest stable NBT Manager release for the {unit} online…")
            }
        });
    }

    /// The Beta releases box: kept for the next start, then the newest
    /// release looked up again.
    fn set_betas(&mut self, on: bool) {
        self.keep_betas(on);
        self.keep_version(None);
        if bundle::takes_files() {
            self.fetch();
        }
    }

    /// A version chosen in the list, or the newest: kept for the next start,
    /// then downloaded.
    fn set_version(&mut self, version: Option<String>) {
        self.keep_version(version);
        if bundle::takes_files() {
            self.fetch();
        }
    }

    fn keep_betas(&mut self, on: bool) {
        self.betas = on;
        self.keep(BETAS, on.then_some(&b""[..]));
    }

    fn keep_version(&mut self, version: Option<String>) {
        self.keep(
            &version_file(self.unit),
            version.as_deref().map(str::as_bytes),
        );
        self.version = version;
    }

    /// Writes `name` in the data folder with `content`, or removes it.
    fn keep(&mut self, name: &str, content: Option<&[u8]>) {
        let Some(data) = &self.data else {
            return;
        };
        let path = data.join(name);
        let saved = match content {
            Some(content) => {
                std::fs::create_dir_all(data).and_then(|_| std::fs::write(&path, content))
            }
            None => std::fs::remove_file(&path).or_else(|error| {
                (error.kind() == std::io::ErrorKind::NotFound)
                    .then_some(())
                    .ok_or(error)
            }),
        };
        if saved.is_err() {
            self.log("The choice could not be saved on this computer: it lasts until the installer closes.");
        }
    }

    fn poll_fetch(&mut self) {
        let mut events = Vec::new();
        if let Some(receiver) = &self.fetching {
            loop {
                match receiver.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.fetching = None;
                        break;
                    }
                }
            }
        }
        for event in events {
            let sends = match &self.bundle {
                Some(bundle) => format!(
                    "Install and Update send NBT Manager {}{}.",
                    bundle.version,
                    beta_tag(self.beta)
                ),
                None => "There is no release to install yet: press Check online once this computer has internet, or drop a release file (.nbtr) on this window.".to_owned(),
            };
            match event {
                fetch::Event::Listed(offers) => self.listed = offers,
                fetch::Event::Unlisted => {
                    let chosen = self.version.clone().unwrap_or_default();
                    if self.bundle.as_ref().is_some_and(|b| b.version == chosen) {
                        self.log(format!("NBT Manager {chosen} is no longer listed online. {sends}"));
                    } else {
                        self.log(format!("NBT Manager {chosen} is no longer listed online: back to the newest release."));
                        self.set_version(None);
                    }
                }
                fetch::Event::InUse { beta } => {
                    self.beta = beta;
                    let version = self.bundle.as_ref().map(|b| b.version.clone()).unwrap_or_default();
                    self.log(match self.version {
                        Some(_) => format!(
                            "NBT Manager {version}{} is downloaded already: Install and Update send it.",
                            beta_tag(beta)
                        ),
                        None => format!(
                            "NBT Manager {version}{} is the newest {}release: Install and Update send it.",
                            beta_tag(beta),
                            if self.betas { "" } else { "stable " }
                        ),
                    });
                }
                fetch::Event::Nothing => self.log(match self.bundle {
                    Some(_) => format!("Nothing newer is published. {sends}"),
                    None => format!("No NBT Manager release is published for the {} yet. {sends}", self.unit.name),
                }),
                fetch::Event::Downloading { version, size: bytes, beta } => {
                    self.fetched = (0, bytes);
                    self.log(format!(
                        "Downloading NBT Manager {version}{} ({})…",
                        beta_tag(beta),
                        size(bytes)
                    ));
                }
                fetch::Event::Progress { got, total } => self.fetched = (got, total),
                fetch::Event::Ready { path, beta, .. } => self.take_file(&path, Some(beta)),
                fetch::Event::Failed(error) => self.log(format!(
                    "{} {sends}",
                    match error {
                        fetch::Error::Offline =>
                            "Could not reach the release list: this computer needs an internet connection, which the ENET cable alone does not give.",
                        fetch::Error::Catalog => "The release list could not be read; try again later.",
                        fetch::Error::Download =>
                            "The download broke off or did not match its checksum; try again.",
                        fetch::Error::Disk => "The download could not be saved on this computer.",
                    }
                )),
            }
        }
    }

    fn log(&mut self, message: impl Into<String>) {
        self.push(false, message.into());
    }

    /// A diagnostic line, shown and saved only with the debug log on.
    fn detail(&mut self, message: impl Into<String>) {
        self.push(true, message.into());
    }

    fn push(&mut self, detail: bool, text: String) {
        let line = Line {
            at: self.started.elapsed().as_secs_f32(),
            detail,
            text,
        };
        if let Some(file) = &mut self.log_file {
            let _ = writeln!(file, "[{:8.1}s] {}", line.at, line.text);
        }
        if self.log.len() == LOG_LINES {
            self.log.remove(0);
        }
        self.log.push(line);
    }

    /* The debug log checkbox. Detail is always recorded, so switching it on
     * after a failure still shows what led to it; the file then starts with
     * every line kept so far. */
    fn set_debug(&mut self, on: bool) {
        self.debug = on;
        if !on {
            self.log_file = None;
            return;
        }
        let Some(folder) = log_folder() else {
            self.log("Cannot find a folder for the installer log file.");
            return;
        };
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = folder.join(format!("installer-{seconds}.log"));
        match std::fs::create_dir_all(&folder).and_then(|_| std::fs::File::create(&path)) {
            Ok(mut file) => {
                for line in &self.log {
                    let _ = writeln!(file, "[{:8.1}s] {}", line.at, line.text);
                }
                self.log_file = Some(file);
                self.log(format!("Debug log on; also written to {}", path.display()));
            }
            Err(error) => self.log(format!(
                "Could not create the log file in {}: {error}",
                folder.display()
            )),
        }
    }

    fn save_log(&mut self, system: bool, data: &[u8]) {
        if system {
            self.save_file("system log", "slog", "log", data);
        } else {
            self.save_file("debug log", "debug", "log", data);
        }
    }

    fn save_file(&mut self, what: &str, prefix: &str, extension: &str, data: &[u8]) {
        let Some(folder) = log_folder() else {
            self.log(format!("Cannot find a folder to save the {what} in."));
            return;
        };
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = folder.join(format!("{prefix}-{seconds}.{extension}"));
        match std::fs::create_dir_all(&folder).and_then(|_| std::fs::write(&path, data)) {
            Ok(()) => self.log(format!("The {what} was saved to {}", path.display())),
            Err(_) => self.log(format!("Could not save the {what} in {}", folder.display())),
        }
    }

    fn open_terminal(&mut self) {
        let Some(args) = terminal::ssh_args(self.host.trim(), self.port.trim(), self.user.trim())
        else {
            self.log("Check the address, port and username in Connection settings.");
            return;
        };
        match terminal::open(&args, &self.password) {
            Ok(()) => self.log(format!("Opened a terminal: ssh {}", args.join(" "))),
            Err(error) => self.log(format!("Could not open a terminal with ssh: {error}")),
        }
    }

    fn bench(&mut self, action: bench::Action) {
        if let Some(commands) = &self.commands
            && commands
                .send(ssh::Command::Bench {
                    action,
                    test_app: self.test_app.clone(),
                })
                .is_ok()
        {
            self.start_transfer();
        }
    }

    /// Install and Update can send a release: there is one, for the head
    /// unit connected to, and no operation or download is running.
    fn sendable(&self) -> bool {
        self.bundle
            .as_ref()
            .is_some_and(|bundle| self.car.is_none_or(|car| car == bundle.unit))
            && !self.updating
            && self.fetching.is_none()
    }

    fn start_transfer(&mut self) {
        self.updating = true;
        self.phase = None;
        self.progress = (0, 0);
        self.progress_since = None;
    }

    /// The overall bar: finished steps plus the current step's share.
    fn overall(&self) -> Option<(f32, String)> {
        let (index, count, label) = self.phase.as_ref()?;
        let fill = (*index as f32 + self.progress_text().0) / (*count).max(1) as f32;
        Some((
            fill.min(1.0),
            format!("Step {} of {count}: {label}", index + 1),
        ))
    }

    /// The progress bar's fill and text: bytes sent, speed and time left.
    fn progress_text(&self) -> (f32, String) {
        let (sent, total) = self.progress;
        if total == 0 {
            return (0.0, "Working…".into());
        }
        if sent >= total {
            return (
                1.0,
                format!("{} sent; waiting for the head unit…", size(total)),
            );
        }
        let mut text = format!("{} of {} sent", size(sent), size(total));
        if let Some((since, from)) = self.progress_since {
            let seconds = since.elapsed().as_secs_f64();
            let rate = (sent - from) as f64 / seconds;
            if seconds >= 1.0 && rate > 0.0 {
                let left = ((total - sent) as f64 / rate).ceil() as u64;
                text += &format!(
                    " · {}/s · about {}:{:02} left",
                    size(rate as usize),
                    left / 60,
                    left % 60
                );
            }
        }
        (sent as f32 / total as f32, text)
    }

    /// The log as shown and copied: detail only with the debug log on.
    fn log_text(&self) -> String {
        let mut text = String::new();
        for line in self.log.iter().filter(|line| self.debug || !line.detail) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&line.text);
        }
        text
    }

    fn connect(&mut self) {
        let host = self.host.trim().to_ascii_lowercase();
        let port = self.port.parse::<u16>().ok().filter(|value| *value > 0);
        if !ssh::valid_host(&host)
            || port.is_none()
            || self.user.is_empty()
            || self.user.len() > 128
            || self.user.chars().any(char::is_control)
            || (self.password.is_empty() && self.unit.ssh_unlock.is_none())
            || self.password.len() > 1024
        {
            self.log("Enter a valid host, port, username and password.");
            return;
        }
        let Some(gateway) = parse_gateway(&self.gateway) else {
            self.log("Enter the gateway address as four numbers, such as 169.254.24.4, or leave it empty to search for it.");
            return;
        };
        let settings = ssh::Settings {
            host,
            port: port.unwrap(),
            user: self.user.clone(),
            // Copy, not take: the field keeps the password for the next attempt.
            password: Zeroizing::new(self.password.as_str().to_owned()),
            gateway,
            unit: self.unit,
        };
        let (send, receive) = mpsc::channel();
        self.commands = Some(ssh::start(settings, send));
        self.receiver = Some(receive);
    }

    fn poll(&mut self) {
        let mut events = Vec::new();
        if let Some(receiver) = &self.receiver {
            loop {
                match receiver.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        events.push(ssh::Event::Finished("SSH worker stopped."));
                        break;
                    }
                }
            }
        }
        for event in events {
            match event {
                ssh::Event::Message(message) => self.log(message),
                ssh::Event::ConfirmActivation {
                    host,
                    hint,
                    method,
                    respond,
                } => {
                    if method == ssh::ActivationMethod::EvoOffline {
                        self.offline_ack = false;
                    }
                    self.activation_confirmation = Some((host, hint, method, respond));
                }
                ssh::Event::Host(host) => self.host = host,
                ssh::Event::Note(message) => self.log(message),
                ssh::Event::Detail(message) => self.detail(message),
                ssh::Event::Connected => {
                    self.connected = true;
                    self.log("SSH authentication succeeded.");
                }
                ssh::Event::Phase {
                    index,
                    count,
                    label,
                    bytes,
                } => {
                    self.phase = Some((index, count, label));
                    self.progress = (0, bytes);
                    self.progress_since = None;
                }
                ssh::Event::Unit(unit) => {
                    self.car = Some(unit);
                    self.select_unit(unit);
                }
                ssh::Event::Target(target) => {
                    self.target = target;
                    self.phase = None;
                }
                ssh::Event::Progress { sent, total } => {
                    if self.progress_since.is_none() {
                        self.progress_since = Some((std::time::Instant::now(), sent));
                    }
                    self.progress = (sent, total);
                }
                ssh::Event::InstallFinished(success) => {
                    self.phase = None;
                    self.updating = false;
                    // The connection stays usable: every operation starts afresh.
                    self.log(if success {
                        "Manager and iDrive plugin installed. iDrive loads the plugin after a restart."
                    } else {
                        "Installation did not complete; the reason is above. Install can be retried at once."
                    });
                }
                ssh::Event::UpdateFinished(success) => {
                    self.phase = None;
                    self.updating = false;
                    self.log(if success {
                        "Update staged. Open NBT Manager and keep it open for at least 10 seconds to confirm the update."
                    } else {
                        "The update could not be staged; the reason is above."
                    });
                }
                ssh::Event::RestartNeeded => self.restart_prompt = true,
                ssh::Event::Display(next) => self.display_next = Some(next),
                // The Wi-Fi code in a step stays in the pairing window.
                ssh::Event::Pairing(step) => {
                    if let Some(view) = &mut self.pairing {
                        view.step(step);
                    }
                }
                ssh::Event::PairingFinished { ok, message } => {
                    self.phase = None;
                    self.updating = false;
                    self.log(if ok {
                        message.clone()
                    } else {
                        format!("Failed: {message}")
                    });
                    self.pairing
                        .get_or_insert_with(pairing::View::default)
                        .finished(ok, message);
                }
                ssh::Event::CarScreen(state) => self.car_screen = Some(state),
                ssh::Event::Coding(status) => self.coding = status,
                ssh::Event::ThirdParty(status) => self.third_party = status,
                ssh::Event::BenchFinished { ok, message } => {
                    self.phase = None;
                    self.updating = false;
                    self.log(if ok {
                        message
                    } else {
                        format!("Failed: {message}")
                    });
                    if self.pending_install_after_cleanup {
                        self.pending_install_after_cleanup = false;
                        if ok
                            && self.connected
                            && self.target
                            && let (Some(commands), Some(bundle)) = (&self.commands, &self.bundle)
                            && commands.send(bundle.install()).is_ok()
                        {
                            self.start_transfer();
                        } else if !ok {
                            self.log("Install was cancelled because cleanup did not complete.");
                        }
                    }
                }
                ssh::Event::LogFetched { system, data } => self.save_log(system, &data),
                ssh::Event::Collected(data) => {
                    self.save_file("collection", "collect", "txt", &data)
                }
                ssh::Event::Finished(message) => {
                    self.log(message);
                    self.phase = None;
                    self.connected = false;
                    self.target = false;
                    self.car = None;
                    self.updating = false;
                    self.receiver = None;
                    self.commands = None;
                    self.activation_confirmation = None;
                    self.restart_prompt = false;
                    self.display_next = None;
                    self.pairing = None;
                    self.car_screen = None;
                    self.coding = coding::Status::default();
                    self.confirm_coding = None;
                    self.confirm_checked = false;
                    self.third_party = third_party::Status::default();
                    self.confirm_third_party = None;
                    self.confirm_preinstall_cleanup = false;
                    self.pending_install_after_cleanup = false;
                }
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll();
        self.poll_fetch();
        if let Some(view) = &mut self.display_check {
            if view.show(ui) {
                self.display_check = None;
            }
            return;
        }
        // A release file dropped on the window.
        let dropped = ui.ctx().input(|input| {
            input
                .raw
                .dropped_files
                .first()
                .map(|file| file.path().to_owned())
        });
        if let Some(path) = dropped {
            if self.updating || self.fetching.is_some() {
                self.log("Drop the release file again once the current operation has finished.");
            } else {
                self.take_file(&path, None);
            }
        }
        self.licenses.show(ui.ctx());
        if self.receiver.is_some() || self.fetching.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("NBT Manager Installer");
                if ui.button("Licenses").clicked() { self.licenses.open(); }
            });
            ui.label(RichText::new(licenses::HEAD_UNIT_WARNING).color(ui.visuals().warn_fg_color));
            ui.add_space(8.0);
            // The connection details are built in; shown only on request.
            egui::CollapsingHeader::new("Connection settings")
                .default_open(false)
                .show(ui, |ui| ui.add_enabled_ui(self.receiver.is_none(), |ui| {
                egui::Grid::new("connection").num_columns(2).show(ui, |ui| {
                    ui.label("Address");
                    ui.text_edit_singleline(&mut self.host);
                    ui.end_row();
                    ui.label("Port");
                    ui.text_edit_singleline(&mut self.port);
                    ui.end_row();
                    ui.label("Username");
                    ui.text_edit_singleline(&mut self.user);
                    ui.end_row();
                    // Shown in clear text on purpose: this is the NBT-EVO's
                    // published default, not a personal secret, and masking it
                    // stopped it being read back, copied or corrected.
                    ui.label("Password");
                    let given = if self.unit.ssh_unlock.is_some() { "comes with the SSH unlock" } else { "" };
                    ui.add(egui::TextEdit::singleline(&mut *self.password).hint_text(given));
                    ui.end_row();
                    ui.label("Gateway");
                    ui.add(egui::TextEdit::singleline(&mut self.gateway).hint_text("searched on the cable"))
                        .on_hover_text("Only for enabling SSH. Leave empty to search for the car's gateway. Type its address when the search finds nothing, for example after a Wi-Fi ENET adapter gave the car an address of its own.");
                    ui.end_row();
                });
            }));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.receiver.is_none(), egui::Button::new("Connect"))
                    .clicked()
                {
                    self.connect();
                }
                if ui
                    .button("Open SSH terminal")
                    .on_hover_text("Opens ssh to the head unit in a terminal window, with the connection settings above.")
                    .clicked()
                {
                    self.open_terminal();
                }
                if ui
                    .add_enabled(
                        self.receiver.is_some()
                            && self.activation_confirmation.is_none()
                            && !self.updating,
                        egui::Button::new("Disconnect"),
                    )
                    .clicked()
                    && let Some(commands) = &self.commands
                {
                    let _ = commands.send(ssh::Command::Disconnect);
                }
                if ui
                    .add_enabled(
                        self.connected && self.target && self.sendable(),
                        egui::Button::new("Install"),
                    )
                    .clicked()
                {
                    if third_party::cleanup_candidates(&self.third_party).is_empty() {
                        if let (Some(commands), Some(bundle)) = (&self.commands, &self.bundle)
                            && commands.send(bundle.install()).is_ok()
                        {
                            self.start_transfer();
                        }
                    } else {
                        self.confirm_preinstall_cleanup = true;
                    }
                }
                if ui
                    .add_enabled(
                        self.connected && self.target && self.sendable(),
                        egui::Button::new("Update"),
                    )
                    .clicked()
                    && let (Some(commands), Some(bundle)) = (&self.commands, &self.bundle)
                    && commands
                        .send(bundle.update())
                        .is_ok()
                {
                    self.start_transfer();
                }
                if let Some(car) = self.car
                    && pair::available(car)
                    && ui
                        .add_enabled(
                            self.connected && self.target && self.pairing.is_none(),
                            egui::Button::new("Pair a phone…"),
                        )
                        .on_hover_text("Pairs a phone with NBT Manager from here, over the head unit's Wi-Fi or an Android phone's USB cable, for when the car screen does not show NBT Manager.")
                        .clicked()
                {
                    self.pairing = Some(pairing::View::default());
                }
                if self.receiver.is_some() && !self.connected {
                    ui.spinner();
                }
            });
            if self.unit == &unit::EVO && self.receiver.is_none() && !self.connected && !self.updating
                && ui.button("Black display check…").on_hover_text("Read only over ENET, without SSH.").clicked()
            {
                self.display_check = Some(display_check::View::new(self.gateway.clone()));
            }
            // What this unit needs first, before anything is downloaded or sent.
            if let Some(needs) = self.unit.ssh_unlock
                && self.car.is_none()
            {
                ui.label(RichText::new(needs).color(ui.visuals().warn_fg_color));
            }
            ui.horizontal_wrapped(|ui| {
                let idle = bundle::takes_files() && self.fetching.is_none() && !self.updating;
                let mut chosen = self.unit;
                ui.add_enabled_ui(idle && self.car.is_none() && self.own.is_none(), |ui| {
                    egui::ComboBox::from_id_salt("unit")
                        .selected_text(self.unit.title())
                        .show_ui(ui, |ui| {
                            for unit in unit::PROFILES {
                                ui.selectable_value(&mut chosen, unit, unit.title());
                            }
                        })
                })
                .response
                .on_hover_text("The head unit NBT Manager is for. Connect chooses it by itself.")
                .on_disabled_hover_text("Chosen by the head unit connected to, or by the release this installer carries.");
                if chosen != self.unit {
                    self.select_unit(chosen);
                }
                ui.label(match &self.bundle {
                    Some(bundle) => format!("Sends NBT Manager {}{}.", bundle.version, beta_tag(self.beta)),
                    None if self.fetching.is_some() => "Looking up NBT Manager…".to_owned(),
                    None => "No NBT Manager release yet.".to_owned(),
                });
                let mut betas = self.betas;
                if ui
                    .add_enabled(idle, egui::Checkbox::new(&mut betas, "Beta releases"))
                    .on_hover_text("Unticked: the newest stable NBT Manager release. Ticked: the newest one, test versions (pre-releases) included. Update takes only a release newer than any the car has run.")
                    .on_disabled_hover_text("Not during an operation, and not in a build without the manager's key.")
                    .changed()
                {
                    self.set_betas(betas);
                }
                let mut picked = None;
                ui.add_enabled_ui(idle && !self.listed.is_empty(), |ui| {
                    egui::ComboBox::from_id_salt("version")
                        .selected_text(self.version.as_deref().unwrap_or("Newest"))
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(self.version.is_none(), "Newest").clicked() {
                                picked = Some(None);
                            }
                            for offer in &self.listed {
                                let chosen = self.version.as_deref() == Some(offer.version.as_str());
                                let text = format!("{}{}", offer.version, beta_tag(offer.beta));
                                if ui.selectable_label(chosen, text).clicked() {
                                    picked = Some(Some(offer.version.clone()));
                                }
                            }
                        })
                })
                .response
                .on_hover_text("Newest follows new releases. An older version stays chosen until you pick another. Update refuses a release older than the car runs: to go back, Remove NBT Manager (Test tools; it deletes the applications and their data), then Install.")
                .on_disabled_hover_text("Lists the releases online once the installer has read them.");
                if let Some(version) = picked
                    && version != self.version
                {
                    self.set_version(version);
                }
                if ui
                    .add_enabled(idle, egui::Button::new("Check online"))
                    .on_hover_text("Looks up the newest NBT Manager release online again and downloads it for Install and Update. This computer needs an internet connection; nothing is sent to the car. A release file (.nbtr) dropped on this window is taken too.")
                    .on_disabled_hover_text("Not during an operation, and not in a build without the manager's key.")
                    .clicked()
                {
                    self.fetch();
                }
                if self.fetching.is_some() {
                    ui.spinner();
                    let (got, total) = self.fetched;
                    if total > 0 {
                        ui.label(format!("{} of {}", size(got), size(total)));
                    }
                }
            });
            if self.connected && self.target && self.coding.known {
                ui.horizontal_wrapped(|ui| {
                    let idle = !self.updating;
                    // Code for apps and Restore coding only while coding
                    // writes are on (off: coding.rs `WRITES`); otherwise the
                    // owner codes with BimmerCode or E-Sys.
                    let writes = coding::writes();
                    ui.label(if self.coding.coded {
                        "Head unit coding: coded for apps.".to_owned()
                    } else if writes && self.coding.codable {
                        "Head unit coding: not coded for apps, so App Manager cannot appear."
                            .to_owned()
                    } else {
                        format!(
                            "Head unit coding: not coded for apps, so App Manager cannot appear. {}",
                            coding::GUIDANCE
                        )
                    });
                    if writes
                        && self.coding.codable
                        && ui
                            .add_enabled(idle, egui::Button::new("Code for apps…"))
                            .on_hover_text("Switches on REMOTE_HMI, A4A and A4A_REMOTE_APPS (HU_NBT), as BimmerCode or E-Sys would. Asks first.")
                            .clicked()
                    {
                        self.confirm_coding = Some(bench::Action::CodeForApps);
                    }
                    if writes
                        && self.coding.restorable
                        && ui
                            .add_enabled(idle, egui::Button::new("Restore coding…"))
                            .on_hover_text("Puts back the coding values found before the installer changed them. Asks first.")
                            .clicked()
                    {
                        self.confirm_coding = Some(bench::Action::RestoreCoding);
                    }
                });
                if self.coding.changed {
                    ui.label(RichText::new(coding::CHECK).color(ui.visuals().warn_fg_color));
                    // Not a coding write: allowed while writes are off.
                    if ui
                        .add_enabled(!self.updating, egui::Button::new("Coding checked…"))
                        .on_hover_text("You checked the coding and it is fine: removes this note, here and on the phone. The coding does not change. Asks first.")
                        .clicked()
                    {
                        self.confirm_checked = true;
                    }
                }
            }
            if self.connected
                && self.target
                && self.third_party.known
                && !self.third_party.items.is_empty()
            {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    let has_conflict = self
                        .third_party
                        .items
                        .iter()
                        .any(|item| item.id_conflict || item.runtime_conflict);
                    let heading =
                        RichText::new("Other iDrive plugins found on this head unit").strong();
                    ui.label(if has_conflict {
                        heading.color(ui.visuals().warn_fg_color)
                    } else {
                        heading
                    });
                    let idle = !self.updating;
                    for item in &self.third_party.items {
                        ui.horizontal_wrapped(|ui| {
                            let mut summary = item.name.clone();
                            let mut details = Vec::new();
                            if !item.connector_ids.is_empty() {
                                details.push(format!(
                                    "connector {}",
                                    item.connector_ids
                                        .iter()
                                        .map(u32::to_string)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ));
                            }
                            if !item.focus_ids.is_empty() {
                                details.push(format!(
                                    "focus {}",
                                    item.focus_ids
                                        .iter()
                                        .map(u32::to_string)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ));
                            }
                            if !details.is_empty() {
                                summary.push_str(&format!(" ({})", details.join("; ")));
                            }
                            ui.label(summary);
                            if item.id_conflict {
                                ui.label(
                                    RichText::new("Uses NBT Manager's iDrive IDs: iDrive cannot run both")
                                        .color(ui.visuals().warn_fg_color),
                                )
                                .on_hover_text("With two plugins on the same IDs, App Manager's entry may not respond and this plugin may stop working. Remove it, or keep it and do not install NBT Manager.");
                            } else if item.runtime_conflict {
                                let note = if item.stop_agent {
                                    "NBTApps — may compete for Bluetooth"
                                } else {
                                    "Standalone Android Auto — conflicts with NBT Manager's Android Auto"
                                };
                                ui.label(RichText::new(note).color(ui.visuals().warn_fg_color));
                            }
                            if item.removable
                                && ui
                                    .add_enabled(idle, egui::Button::new("Remove…"))
                                    .on_hover_text(item.paths.join("\n"))
                                    .clicked()
                            {
                                self.confirm_third_party = Some(item.clone());
                            }
                        });
                    }
                });
            }
            let tools = self.connected && self.target && !self.updating;
            egui::CollapsingHeader::new("Test tools").show(ui, |ui| {
                ui.add_enabled_ui(tools, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button("Collect everything")
                            .on_hover_text("Saves one file with the debug and system logs, the applications' logs, the audio connections, the processes and the manager's files. Reads only.")
                            .clicked()
                        {
                            self.bench(bench::Action::CollectAll);
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Head unit debug log:");
                        if ui.button("Switch on").clicked() { self.bench(bench::Action::LogOn); }
                        if ui.button("Save to this computer").clicked() { self.bench(bench::Action::FetchLog); }
                        if ui.button("Switch off and delete").clicked() { self.bench(bench::Action::LogOff); }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Head unit system log:");
                        if ui
                            .button("Save to this computer")
                            .on_hover_text("Runs sloginfo on the iDrive processor and saves its output (iDrive's and other plugins' messages, such as Android Auto's).")
                            .clicked()
                        {
                            self.bench(bench::Action::FetchSystemLog);
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button("Restart the head unit…")
                            .on_hover_text("Restarts the whole head unit, as switching the car off and on. Asks first.")
                            .clicked()
                        {
                            self.restart_prompt = true;
                        }
                    });
                    let car = self.car.unwrap_or(&unit::EVO);
                    if bench::command(&bench::Action::DisplayTest, car).is_some() {
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .button("Display test")
                                .on_hover_text("Reads what the head unit's display libraries offer, with NBT Manager's display probe; nothing changes on the screen. When it passes, it offers to show a test picture (asks first). Its lines appear in the log, and Collect everything keeps them.")
                                .clicked()
                            {
                                self.bench(bench::Action::DisplayTest);
                            }
                        });
                    }
                    if bench::command(&bench::Action::CarScreen(screen::Request::Status), car).is_some() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(self.car_screen.as_ref().map_or_else(
                                || "Car screen: not read.".to_owned(),
                                screen::State::describe,
                            ));
                            let (on, off, retry) = match &self.car_screen {
                                Some(screen::State::On | screen::State::Trying(_)) => (false, true, false),
                                Some(screen::State::Off) => (true, false, false),
                                Some(screen::State::Failed { .. }) => (false, true, true),
                                None => (false, false, false),
                            };
                            if self.car_screen.is_none()
                                && ui.button("Read").on_hover_text("Reads whether NBT Manager uses the car screen. Reads only.").clicked()
                            {
                                self.bench(bench::Action::CarScreen(screen::Request::Status));
                            }
                            if retry
                                && ui.button("Try again").on_hover_text("NBT Manager tries the car screen again at its next start.").clicked()
                            {
                                self.bench(bench::Action::CarScreen(screen::Request::Retry));
                            }
                            if on
                                && ui.button("Turn on").on_hover_text("NBT Manager uses the car screen from its next start.").clicked()
                            {
                                self.bench(bench::Action::CarScreen(screen::Request::On));
                            }
                            if off
                                && ui.button("Turn off").on_hover_text("NBT Manager runs without the car screen from its next start; the phone app, installs and applications keep working. Turn on undoes it.").clicked()
                            {
                                self.bench(bench::Action::CarScreen(screen::Request::Off));
                            }
                        });
                    }
                    if car.capture {
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .button("Shim on")
                                .on_hover_text("Turns the automatic shim on again after it failed or was turned off.")
                                .clicked()
                            {
                                self.bench(bench::Action::Shim(true));
                            }
                            if ui
                                .button("Shim off")
                                .on_hover_text("iDrive starts without the shim from its next start, until Shim on.")
                                .clicked()
                            {
                                self.bench(bench::Action::Shim(false));
                            }
                        });
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(self.test_app.is_some() && car == &unit::EVO, egui::Button::new("Install test application v1"))
                            .on_disabled_hover_text("This installer was built without a test application, or the head unit is not an NBT EVO (the test application is an NBT EVO program).")
                            .clicked()
                        {
                            self.bench(bench::Action::ProvisionTestApp);
                        }
                        if ui.button("Remove NBT Manager…").clicked() { self.confirm_removal = true; }
                    });
                    // Folded by default: it is rarely needed and takes most of the panel.
                    egui::CollapsingHeader::new("Controller settings (manager/controller.conf)")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.controller_config)
                                    .font(FontId::monospace(12.0))
                                    .desired_rows(6)
                                    .desired_width(f32::INFINITY),
                            );
                            ui.horizontal(|ui| {
                                if ui.button("Write controller.conf").clicked() {
                                    let text = self.controller_config.replace("\r\n", "\n");
                                    self.bench(bench::Action::WriteConfig(text));
                                }
                                if ui.button("Remove controller.conf").clicked() { self.bench(bench::Action::RemoveConfig); }
                            });
                        });
                });
            });
            ui.separator();
            // Two bars over the log: the whole operation, then its current step.
            if let Some((fill, text)) = self.overall() {
                ui.add(egui::ProgressBar::new(fill).text(text));
                let (fill, text) = self.progress_text();
                ui.add(egui::ProgressBar::new(fill).text(text).animate(fill < 1.0));
                ui.add_space(4.0);
            }
            ui.horizontal(|ui| {
                ui.label("Log");
                if ui.button("Copy log").clicked() {
                    ui.ctx().copy_text(self.log_text());
                }
                let mut debug = self.debug;
                if ui
                    .checkbox(&mut debug, "Debug log")
                    .on_hover_text("Also show each command sent to the head unit and its answers, and save the log to Documents\\NBT Manager logs.")
                    .changed()
                {
                    self.set_debug(debug);
                }
            });
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(self.log_text()).font(FontId::monospace(13.0)),
                        )
                        .selectable(true),
                    );
                });
        });
        if let Some((host, hint, method, respond)) = self.activation_confirmation.take() {
            let mut accept = None;
            let mut ack = if method == ssh::ActivationMethod::EvoOffline {
                self.offline_ack
            } else {
                false
            };
            let title = if method == ssh::ActivationMethod::EvoOffline {
                "Offline unlock?"
            } else {
                "Enable SSH?"
            };
            egui::Window::new(title)
                .collapsible(false).resizable(false)
                .show(ui.ctx(), |ui| {
                    match method {
                        ssh::ActivationMethod::OriginalNbt => {
                            ui.label(format!("SSH did not answer at {host}. The installer can enable SSH on the NBT through its diagnostic service."));
                        }
                        ssh::ActivationMethod::EvoOffline => {
                            ui.label(format!("SSH did not answer at {host}, and the online activation service did not enable it. The installer can unlock the head unit offline by writing a modified starter.cfg to its flash memory and restarting it."));
                        }
                        ssh::ActivationMethod::Service => {
                            ui.label(format!("SSH did not answer at {host}; it is probably not enabled on the head unit yet."));
                        }
                    }
                    // The configured address cannot be reached from this
                    // computer: say what to check before the choice.
                    if let Some(hint) = &hint {
                        ui.add_space(4.0);
                        ui.label(RichText::new(hint).strong());
                        ui.add_space(4.0);
                    }
                    match method {
                        ssh::ActivationMethod::OriginalNbt => {
                            ui.label("Enabling it talks to the NBT's diagnostic service on the car's network and runs a race in its signed diagnostic job to start SSH, telnet and qconn as root until the head unit restarts. It writes nothing to flash and contacts no online service.");
                            ui.label("The signed diagnostic job it uses normally sets the head unit's SDARS transport mode to 0; if the race does not replace it in time, that setting may change.");
                        }
                        ssh::ActivationMethod::EvoOffline => {
                            ui.label("It keeps the debug package stopped and moves only devc-pty and inetd into the normal boot package, so the head unit's stock SSH and telnet start with its root password (qconn stays off).");
                            ui.label(RichText::new("For NBT EVO 007.xxx firmware only — do not use on 001_05x. The starter.cfg write is persistent; an interrupted write can leave the head unit unable to boot. Park the car with a charger connected and do not disconnect during the write. The head unit restarts afterwards.").strong());
                        }
                        ssh::ActivationMethod::Service => {
                            ui.label("Enabling it finds the car's gateway on the cable, sends it diagnostic commands and relays its answers to the same online service as the Bavarian SSH Client:");
                            ui.monospace(activation::SERVER);
                            ui.label("If the online service cannot be reached, the installer can offer an offline unlock afterwards.");
                        }
                    }
                    ui.horizontal(|ui| {
                        if method == ssh::ActivationMethod::EvoOffline {
                            ui.checkbox(&mut ack, "I understand this replaces starter.cfg with the stock 007.xxx inetd layout and an interrupted write can brick the head unit");
                            if ui.add_enabled(ack, egui::Button::new("Unlock offline")).clicked() {
                                accept = Some(true);
                            }
                        } else if ui.button("Enable SSH").clicked() {
                            accept = Some(true);
                        }
                        if ui.button("Cancel").clicked() { accept = Some(false); }
                    });
                });
            if let Some(accept) = accept {
                self.offline_ack = false;
                let _ = respond.send(accept);
            } else {
                self.offline_ack = ack;
                self.activation_confirmation = Some((host, hint, method, respond));
            }
        }
        // Shown when the install or update that asked for it has finished.
        if self.restart_prompt && !self.updating {
            let mut restart = None;
            let modal = egui::Modal::new(egui::Id::unique("restart-idrive")).show(ui.ctx(), |ui| {
                ui.set_max_width(360.0);
                ui.heading("Restart the head unit?");
                ui.add_space(4.0);
                ui.label("The whole head unit restarts, as when the car is switched off and on: the screen goes dark and the installer disconnects. iDrive loads NBT Manager's new entry, and applies new coding, only after a restart; NBT Manager takes a new car screen setting when it starts again. Switching the car off and on does the same.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Later").clicked() { restart = Some(false); }
                    if ui.button("Restart the head unit").clicked() { restart = Some(true); }
                });
            });
            if modal.should_close() {
                restart.get_or_insert(false);
            }
            if let Some(restart) = restart {
                self.restart_prompt = false;
                if restart && self.connected && self.target {
                    self.bench(bench::Action::RestartIdrive);
                }
            }
        }
        // The display test's questions, once its run has finished.
        if let Some(next) = self.display_next
            && !self.updating
        {
            let mut choice = None;
            let picture = next == bench::DisplayNext::Picture;
            egui::Window::new(if picture {
                "Show a test picture on the car screen?"
            } else {
                "What did the car screen show?"
            })
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.set_max_width(420.0);
                if picture {
                    ui.label("The display test found what it needs. NBT Manager can now show a red screen, then a moving gradient, for about 10 seconds, then give the screen back to iDrive.");
                    ui.label(RichText::new("If the head unit's display service fails, the screen may stay black until the head unit restarts.").color(ui.visuals().warn_fg_color));
                    ui.horizontal(|ui| {
                        if ui.button("Show the test picture").clicked() {
                            choice = Some(Some(bench::Action::DisplayPicture));
                        }
                        if ui.button("Not now").clicked() {
                            choice = Some(None);
                        }
                    });
                } else {
                    ui.label("Did you see a red screen, then a moving gradient?");
                    ui.horizontal(|ui| {
                        for (label, seen) in [
                            ("Yes", bench::Seen::Both),
                            ("Only red", bench::Seen::OnlyRed),
                            ("No", bench::Seen::Nothing),
                        ] {
                            if ui.button(label).clicked() {
                                choice = Some(Some(bench::Action::DisplaySeen(seen)));
                            }
                        }
                    });
                }
            });
            if let Some(action) = choice {
                self.display_next = None;
                if let Some(action) = action
                    && self.connected
                    && self.target
                {
                    self.bench(action);
                }
            }
        }
        if let Some(view) = &mut self.pairing {
            let idle = self.connected && self.target && !self.updating;
            match view.show(ui.ctx(), idle) {
                Some(pairing::Action::Start(method)) => {
                    if let Some(commands) = &self.commands
                        && commands.send(ssh::Command::Pair { method }).is_ok()
                    {
                        view.started();
                        self.start_transfer();
                    }
                }
                Some(pairing::Action::Answer { id, yes }) => {
                    if let Some(commands) = &self.commands {
                        let _ = commands.send(ssh::Command::PairAnswer { id, yes });
                    }
                }
                Some(pairing::Action::Stop) => {
                    if let Some(commands) = &self.commands {
                        let _ = commands.send(ssh::Command::PairStop);
                    }
                }
                Some(pairing::Action::Close) => self.pairing = None,
                None => {}
            }
        }
        if !coding::writes() {
            self.confirm_coding = None;
        }
        if !self.coding.changed {
            self.confirm_checked = false;
        }
        if self.confirm_checked {
            let mut choice = None;
            egui::Window::new("Coding checked?")
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.set_max_width(420.0);
                    ui.label(
                        "The head unit's coding is fine? This only removes the installer's note.",
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Coding checked").clicked() {
                            choice = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            choice = Some(false);
                        }
                    });
                });
            if let Some(confirmed) = choice {
                self.confirm_checked = false;
                if confirmed && self.connected && self.target && !self.updating {
                    self.bench(bench::Action::CodingChecked);
                }
            }
        }
        if let Some(action) = self.confirm_coding.clone() {
            let restore = action == bench::Action::RestoreCoding;
            let mut choice = None;
            egui::Window::new(if restore { "Restore coding?" } else { "Code for apps?" })
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.set_max_width(420.0);
                    if restore {
                        ui.label("The installer puts back the coding values it found before its first change (REMOTE_HMI, A4A, A4A_REMOTE_APPS) and deletes its copy of them. Without that coding, App Manager disappears after the next restart.");
                    } else {
                        ui.label("The installer switches on REMOTE_HMI, A4A and A4A_REMOTE_APPS in the head unit's coding (HU_NBT), as BimmerCode or E-Sys would. It first saves the values found on the head unit: Restore coding puts them back.");
                        ui.label("A4A also turns on the head unit's own phone apps features. A dealer's coding or software update can put the factory values back: the installer then offers this again.");
                    }
                    ui.label("iDrive applies coding after a head unit restart, which the installer offers next.");
                    ui.horizontal(|ui| {
                        if ui.button(if restore { "Restore coding" } else { "Code for apps" }).clicked() {
                            choice = Some(true);
                        }
                        if ui.button("Cancel").clicked() { choice = Some(false); }
                    });
                });
            if let Some(confirmed) = choice {
                self.confirm_coding = None;
                if confirmed && self.connected && self.target && !self.updating {
                    self.bench(action);
                }
            }
        }
        if self.confirm_removal {
            let mut choice = None;
            egui::Window::new("Remove NBT Manager?")
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label("This deletes /var/opt/nbt-manager (the manager, the applications installed through it, their data and keys) and the iDrive plugin folder. iDrive's own files are not touched.");
                    ui.label("Reboot the head unit afterwards to unload the plugin.");
                    ui.horizontal(|ui| {
                        if ui.button("Remove everything").clicked() { choice = Some(true); }
                        if ui.button("Cancel").clicked() { choice = Some(false); }
                    });
                });
            if let Some(remove) = choice {
                self.confirm_removal = false;
                if remove && self.connected && self.target && !self.updating {
                    self.bench(bench::Action::RemoveAll);
                }
            }
        }
        if let Some(item) = self.confirm_third_party.clone() {
            let mut choice = None;
            egui::Window::new("Remove third-party plugin?")
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.set_max_width(420.0);
                    ui.label(RichText::new(&item.name).strong());
                    ui.label("This permanently removes these paths from the head unit:");
                    for path in &item.paths {
                        ui.monospace(path);
                    }
                    if item.stop_agent {
                        ui.label("If nbtagent is running, it will be stopped first.");
                    }
                    if item.needs_restart {
                        ui.label("A head unit restart will be offered afterwards so iDrive unloads the plugin.");
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Remove").clicked() {
                            choice = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            choice = Some(false);
                        }
                    });
                });
            if let Some(confirmed) = choice {
                self.confirm_third_party = None;
                if confirmed && self.connected && self.target && !self.updating {
                    self.bench(bench::Action::RemoveThirdParty(item.id));
                }
            }
        }
        if self.confirm_preinstall_cleanup {
            let candidates = third_party::cleanup_candidates(&self.third_party);
            if candidates.is_empty() {
                self.confirm_preinstall_cleanup = false;
            } else {
                let has_nbtapps = self.third_party.items.iter().any(|item| item.stop_agent);
                let unremovable: Vec<String> = self
                    .third_party
                    .items
                    .iter()
                    .filter(|item| !item.removable)
                    .map(|item| item.name.clone())
                    .collect();
                let ids: Vec<String> = candidates.iter().map(|item| item.id.clone()).collect();
                let mut action_choice = None;
                egui::Window::new("Clean up before installing?")
                    .collapsible(false)
                    .resizable(false)
                    .show(ui.ctx(), |ui| {
                        ui.set_max_width(460.0);
                        ui.label(if has_nbtapps {
                            "NBTApps and other third-party iDrive plugins were found on this head unit. Removing them restores a clean stock state and avoids plugin ID and Bluetooth conflicts with NBT Manager."
                        } else {
                            "Third-party iDrive plugins or companion files were found on this head unit. Removing them restores a clean stock state before installing NBT Manager."
                        });
                        ui.add_space(4.0);
                        ui.label("These paths will be permanently removed:");
                        for item in &candidates {
                            ui.label(RichText::new(&item.name).strong());
                            for path in &item.paths {
                                ui.monospace(path);
                            }
                        }
                        if has_nbtapps {
                            ui.add_space(4.0);
                            ui.label("If nbtagent is running, it will be stopped first.");
                        }
                        if !unremovable.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Skipped (remove manually over SSH if needed): {}",
                                    unremovable.join(", ")
                                ))
                                .color(ui.visuals().warn_fg_color),
                            );
                        }
                        ui.add_space(4.0);
                        ui.label("A head unit restart will be offered after installation completes.");
                        ui.add_space(6.0);
                        let can_run = self.connected && self.target && self.sendable();
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(can_run, egui::Button::new("Clean up & install"))
                                .clicked()
                            {
                                action_choice = Some(Some(true));
                            }
                            if ui
                                .add_enabled(can_run, egui::Button::new("Install without removing"))
                                .clicked()
                            {
                                action_choice = Some(Some(false));
                            }
                            if ui.button("Cancel").clicked() {
                                action_choice = Some(None);
                            }
                        });
                    });
                match action_choice {
                    Some(Some(true)) => {
                        self.confirm_preinstall_cleanup = false;
                        if self.connected && self.target && self.sendable() {
                            self.pending_install_after_cleanup = true;
                            self.bench(bench::Action::CleanThirdParty(ids));
                        }
                    }
                    Some(Some(false)) => {
                        self.confirm_preinstall_cleanup = false;
                        if self.connected
                            && self.target
                            && self.sendable()
                            && let (Some(commands), Some(bundle)) = (&self.commands, &self.bundle)
                            && commands.send(bundle.install()).is_ok()
                        {
                            self.start_transfer();
                        }
                    }
                    Some(None) => {
                        self.confirm_preinstall_cleanup = false;
                    }
                    None => {}
                }
            }
        }
    }
}

/// The Gateway field: `Some(None)` when empty (search), `Some(Some(ip))` for
/// a unicast IPv4 address, `None` for anything else.
fn parse_gateway(text: &str) -> Option<Option<std::net::Ipv4Addr>> {
    let text = text.trim();
    if text.is_empty() {
        return Some(None);
    }
    let ip = text.parse::<std::net::Ipv4Addr>().ok()?;
    let usable =
        !(ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || ip.is_loopback());
    usable.then_some(Some(ip))
}

/// The head units a build without a release looks up releases for.
const DEFAULT_COMPATIBILITY: &str = "nbt-evo-dev";
/// In the data folder: the downloaded release's folder.
const RELEASES: &str = "releases";
/// In the data folder: present when the user ticked Beta releases. (Until
/// 0.16.0 betas were the default and `stable-only` marked the opposite: not read any more.)
const BETAS: &str = "betas";
/// In the data folder: the version the user chose instead of the newest, for
/// NBT EVO; another unit's file ends with its tag (`version-x86`).
const VERSION: &str = "version";
/// In the data folder: the platform of the unit chosen, when not NBT EVO.
const UNIT: &str = "unit";

/// The data file of the version chosen for `unit`'s releases.
fn version_file(unit: &unit::Profile) -> String {
    format!("{VERSION}{}", unit.tag)
}

/// A version as the catalog may name it.
fn plain_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 48
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/* The app's own data folder: the downloaded release and the beta choice. */
fn data_folder() -> Option<PathBuf> {
    directories::ProjectDirs::from("net", "nbt-manager", "installer")
        .map(|dirs| dirs.data_local_dir().to_owned())
}

/// After a version: says it is a beta.
fn beta_tag(beta: bool) -> &'static str {
    if beta { " (beta)" } else { "" }
}

/// A byte count for people: KB below one megabyte, else MB.
fn size(bytes: usize) -> String {
    if bytes < 1024 * 1024 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn main() -> eframe::Result {
    // Started by ssh as its askpass program (terminal.rs): print the password.
    if let Some(password) = std::env::var_os(terminal::ASKPASS_PASSWORD) {
        println!("{}", password.to_string_lossy());
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([700.0, 700.0])
            .with_min_inner_size([420.0, 360.0]),
        ..Default::default()
    };
    eframe::run_native(
        "NBT Manager Installer",
        options,
        Box::new(|_| {
            // A release file dropped on the program's icon is its argument.
            let file = std::env::args_os().nth(1).map(PathBuf::from);
            Ok(Box::new(App::started(data_folder(), file)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_field_is_empty_or_one_unicast_address() {
        use std::net::Ipv4Addr;
        assert_eq!(parse_gateway("  "), Some(None));
        assert_eq!(
            parse_gateway(" 192.168.16.100 "),
            Some(Some(Ipv4Addr::new(192, 168, 16, 100)))
        );
        for bad in [
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "127.0.0.1",
            "169.254.24",
            "car",
            "169.254.24.4:6801",
        ] {
            assert_eq!(parse_gateway(bad), None, "{bad}");
        }
    }

    fn wait(app: &mut App) {
        while app.fetching.is_some() {
            app.poll_fetch();
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The real catalog, with internet, in a build with the manager's key and
    /// no release (as published): `NBT_MANAGER_PUBLIC_KEY=release/manager-public.pem
    /// cargo test live_release -- --ignored`.
    #[test]
    #[ignore]
    fn live_release_is_downloaded_at_start_kept_and_follows_the_beta_choice() {
        let folder = std::env::temp_dir().join(format!("nbt-data-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut app = App::started(Some(folder.clone()), None);
        assert!(app.own.is_none() && !app.betas && app.fetching.is_some());
        wait(&mut app);
        assert!(!app.beta, "{}", app.log_text());
        app.set_betas(true);
        wait(&mut app);
        let newest = app.bundle.as_ref().expect("a downloaded release").sequence;
        // The next start finds it again, and the newest is the one in use.
        let mut again = App::started(Some(folder.clone()), None);
        assert_eq!(again.bundle.as_ref().unwrap().sequence, newest);
        wait(&mut again);
        assert!(
            again.log_text().ends_with("Install and Update send it."),
            "{}",
            again.log_text()
        );
        // An older version, chosen: downloaded, and kept for the next start.
        let older = again.listed[1].clone();
        again.set_version(Some(older.version.clone()));
        wait(&mut again);
        assert_eq!(again.bundle.as_ref().unwrap().sequence, older.sequence);
        let mut chosen = App::started(Some(folder.clone()), None);
        assert_eq!(chosen.version.as_deref(), Some(older.version.as_str()));
        wait(&mut chosen);
        assert!(
            chosen
                .log_text()
                .ends_with("is downloaded already: Install and Update send it."),
            "{}",
            chosen.log_text()
        );
        drop(chosen);
        // Stable only: kept for the next start; the newest stable release,
        // the chosen version forgotten.
        again.set_betas(false);
        wait(&mut again);
        let stable = again.bundle.as_ref().unwrap().sequence;
        assert!(stable <= newest && !again.beta, "{}", again.log_text());
        let third = App::started(Some(folder.clone()), None);
        assert!(!third.betas && third.version.is_none());
        assert_eq!(third.bundle.as_ref().unwrap().sequence, stable);
        drop(third);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn betas_are_offered_only_when_asked_for() {
        assert!(!App::default().betas);
        let folder = std::env::temp_dir().join(format!("nbt-default-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let betas = || App::started(Some(folder.clone()), Some(folder.join("none"))).betas;
        assert!(!betas());
        // An older installer's mark says the same.
        std::fs::write(folder.join("stable-only"), b"").unwrap();
        assert!(!betas());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn choices_are_kept_and_nothing_is_sent_while_a_download_runs() {
        let folder = std::env::temp_dir().join(format!("nbt-betas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut app = App {
            data: Some(folder.clone()),
            ..App::default()
        };
        app.keep_betas(true);
        assert!(folder.join(BETAS).exists() && app.betas);
        assert!(App::started(Some(folder.clone()), Some(folder.join("none"))).betas);
        app.keep_betas(false);
        assert!(!folder.join(BETAS).exists() && !app.betas);
        // Switched off again with nothing to remove: no complaint.
        app.keep_betas(false);
        assert!(!app.log_text().contains("could not be saved"));
        // A chosen version: kept, read back, forgotten; a damaged file ignored.
        app.keep_version(Some("0.18.1".into()));
        let read = |folder: &PathBuf| {
            App::started(Some(folder.clone()), Some(folder.join("none"))).version
        };
        assert_eq!(read(&folder).as_deref(), Some("0.18.1"));
        std::fs::write(folder.join(VERSION), "0.18.1\n").unwrap();
        assert_eq!(read(&folder).as_deref(), Some("0.18.1"));
        std::fs::write(folder.join(VERSION), "../x y").unwrap();
        assert_eq!(read(&folder), None);
        app.keep_version(None);
        assert!(!folder.join(VERSION).exists());
        let (_send, receive) = mpsc::channel();
        app.fetching = Some(receive);
        assert!(!app.sendable());
        let _ = std::fs::remove_dir_all(&folder);
    }

    fn release_for(unit: &'static unit::Profile) -> bundle::Bundle {
        bundle::Bundle {
            release: b"",
            launcher: b"",
            key: b"",
            sha256: String::new(),
            compatibility: "nbt-evo-dev".into(),
            version: "0.49.0".into(),
            sequence: 49000,
            unit,
        }
    }

    #[test]
    fn the_unit_follows_the_choice_then_the_head_unit_connected_to() {
        let folder = std::env::temp_dir().join(format!("nbt-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut app = App {
            data: Some(folder.clone()),
            ..App::default()
        };
        assert_eq!(app.unit, &unit::EVO);
        app.keep_version(Some("0.48.0".into()));
        app.bundle = Some(release_for(&unit::EVO));
        // Chosen: kept for the next start, with its own version choice.
        app.select_unit(&unit::ORIGINAL_NBT);
        app.fetching = None;
        assert!(app.bundle.is_none() && app.version.is_none());
        assert_eq!(
            std::fs::read_to_string(folder.join(UNIT)).unwrap(),
            "qnx6.5-x86"
        );
        app.keep_version(Some("0.49.0".into()));
        assert!(folder.join("version-x86").exists());
        let again = App::started(Some(folder.clone()), Some(folder.join("none")));
        assert_eq!(again.unit, &unit::ORIGINAL_NBT);
        assert_eq!(again.version.as_deref(), Some("0.49.0"));
        // The EntryNav2: its own address and no prefilled password; what was typed stays.
        app.select_unit(&unit::ENTRYNAV2);
        app.fetching = None;
        assert_eq!(
            (app.host.as_str(), app.password.as_str()),
            ("169.254.1.0", "")
        );
        assert!(app.log_text().contains("needs its SSH unlocked first"));
        *app.password = "typed".into();
        app.select_unit(&unit::ORIGINAL_NBT);
        app.fetching = None;
        assert_eq!(
            (app.host.as_str(), app.password.as_str()),
            (DEFAULT_HOST, "typed")
        );
        // Connected to an NBT EVO: its releases again, and its version choice.
        let (send, receive) = mpsc::channel();
        app.receiver = Some(receive);
        app.bundle = Some(release_for(&unit::ORIGINAL_NBT));
        send.send(ssh::Event::Connected).unwrap();
        send.send(ssh::Event::Unit(&unit::EVO)).unwrap();
        send.send(ssh::Event::Target(true)).unwrap();
        app.poll();
        app.fetching = None;
        assert_eq!((app.car, app.unit), (Some(&unit::EVO), &unit::EVO));
        assert_eq!(app.version.as_deref(), Some("0.48.0"));
        assert!(!folder.join(UNIT).exists());
        assert!(
            app.log_text()
                .contains("Install and Update send NBT Manager for the NBT EVO from now on."),
            "{}",
            app.log_text()
        );
        // Another unit's release is never sent to it; its own is.
        app.bundle = Some(release_for(&unit::ORIGINAL_NBT));
        assert!(!app.sendable());
        app.bundle = Some(release_for(&unit::EVO));
        assert!(app.sendable());
        // A release built in fixes the unit.
        let mut kit = App {
            own: Some(49000),
            bundle: Some(release_for(&unit::EVO)),
            ..App::default()
        };
        kit.select_unit(&unit::ORIGINAL_NBT);
        assert!(kit.unit == &unit::EVO && kit.bundle.is_some() && kit.fetching.is_none());
        assert!(
            kit.log_text()
                .ends_with("for the NBT, use the published installer.")
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn background_install_events_update_progress_and_request_reboot() {
        let mut app = App::default();
        let (send, receive) = mpsc::channel();
        app.receiver = Some(receive);
        app.updating = true;
        send.send(ssh::Event::Connected).unwrap();
        send.send(ssh::Event::Target(true)).unwrap();
        send.send(ssh::Event::Progress { sent: 3, total: 4 })
            .unwrap();
        app.poll();
        assert!(app.connected && app.target && app.updating);
        assert_eq!(app.progress, (3, 4));
        assert_eq!(app.progress_text().0, 0.75);
        send.send(ssh::Event::RestartNeeded).unwrap();
        send.send(ssh::Event::InstallFinished(true)).unwrap();
        app.poll();
        // The connection stays usable for a restart or another try.
        assert!(app.connected && app.target && !app.updating);
        assert!(app.restart_prompt);
        assert!(app.log_text().contains("loads the plugin after a restart"));
        // The display test's question waits for the window; disconnecting
        // withdraws it and the restart offer.
        send.send(ssh::Event::Display(bench::DisplayNext::Picture))
            .unwrap();
        app.poll();
        assert_eq!(app.display_next, Some(bench::DisplayNext::Picture));
        send.send(ssh::Event::Finished("SSH connection closed."))
            .unwrap();
        app.poll();
        assert!(!app.restart_prompt && app.display_next.is_none());
    }

    #[test]
    fn pairing_and_car_screen_reach_their_places_and_the_key_stays_out_of_the_log() {
        let mut app = App::default();
        // Details shown, as with the debug log on (without its file).
        app.debug = true;
        let (send, receive) = mpsc::channel();
        app.receiver = Some(receive);
        app.connected = true;
        app.target = true;
        app.car = Some(&unit::ORIGINAL_NBT);
        send.send(ssh::Event::CarScreen(screen::State::Off))
            .unwrap();
        app.poll();
        assert_eq!(app.car_screen, Some(screen::State::Off));
        app.pairing = Some(pairing::View::default());
        app.updating = true;
        let pair::Line::Code(code) = pair::parse("QR WIFI:T:WPA;S:car;P:car-secret-key;;") else {
            panic!("a code");
        };
        send.send(ssh::Event::Pairing(pair::Step::Code(code)))
            .unwrap();
        send.send(ssh::Event::Detail("Pairing: answer delivered.".into()))
            .unwrap();
        send.send(ssh::Event::PairingFinished {
            ok: true,
            message: "Paired with Pixel.".into(),
        })
        .unwrap();
        app.poll();
        assert!(!app.updating && app.pairing.is_some());
        let log = app.log_text();
        assert!(
            log.contains("Paired with Pixel.") && !log.contains("secret"),
            "{log}"
        );
        // Disconnecting closes the window and forgets the state.
        send.send(ssh::Event::Finished("SSH connection closed."))
            .unwrap();
        app.poll();
        assert!(app.pairing.is_none() && app.car_screen.is_none());
    }

    #[test]
    fn failed_update_keeps_the_connection_and_logs_are_copyable_and_bounded() {
        let mut app = App::default();
        let (send, receive) = mpsc::channel();
        app.receiver = Some(receive);
        app.connected = true;
        app.target = true;
        app.updating = true;
        send.send(ssh::Event::UpdateFinished(false)).unwrap();
        app.poll();
        assert!(app.connected && app.target && !app.updating);
        assert!(app.log_text().contains("could not be staged"));
        for index in 0..LOG_LINES + 10 {
            app.log(format!("event {index}"));
        }
        assert_eq!(app.log.len(), LOG_LINES);
        let copied = app.log_text();
        assert!(!copied.contains("event 9\n"));
        assert!(copied.starts_with("event 10\n"));
        assert!(copied.ends_with(&format!("event {}", LOG_LINES + 9)));
    }

    #[test]
    fn detail_shows_only_with_the_debug_log_and_progress_reads_in_bytes() {
        let mut app = App::default();
        let (send, receive) = mpsc::channel();
        app.receiver = Some(receive);
        send.send(ssh::Event::Note("gateway found".into())).unwrap();
        send.send(ssh::Event::Detail(
            "Installing failed: exit status 1".into(),
        ))
        .unwrap();
        app.poll();
        assert!(!app.debug);
        assert!(app.log_text().ends_with("gateway found"));
        // Switching on later still shows detail recorded before (no file in tests).
        app.debug = true;
        assert!(
            app.log_text()
                .ends_with("gateway found\nInstalling failed: exit status 1")
        );

        app.start_transfer();
        assert_eq!(app.progress_text(), (0.0, "Working…".into()));
        assert_eq!(app.overall(), None);
        app.progress = (512 * 1024, 3 * 1024 * 1024);
        assert_eq!(app.progress_text().1, "512 KB of 3.0 MB sent");
        // Step 2 of 4, half sent: the overall bar is at (1 + 0.5) / 4.
        app.phase = Some((1, 4, "Sending and installing the manager".into()));
        app.progress = (1024 * 1024, 2 * 1024 * 1024);
        assert_eq!(
            app.overall(),
            Some((
                0.375,
                "Step 2 of 4: Sending and installing the manager".into()
            ))
        );
        app.progress = (512 * 1024, 3 * 1024 * 1024);
        app.progress = (3 * 1024 * 1024, 3 * 1024 * 1024);
        assert_eq!(
            app.progress_text().1,
            "3.0 MB sent; waiting for the head unit…"
        );
    }

    #[test]
    fn evo_offline_unlock_keeps_its_own_prompt_method() {
        let mut app = App::default();
        let (send, receive) = mpsc::channel();
        app.receiver = Some(receive);
        let (respond, _answer) = oneshot::channel::<bool>();
        send.send(ssh::Event::ConfirmActivation {
            host: "169.254.199.119:22".into(),
            hint: None,
            method: ssh::ActivationMethod::EvoOffline,
            respond,
        })
        .unwrap();
        app.poll();
        assert!(matches!(
            app.activation_confirmation.as_ref(),
            Some((_, _, ssh::ActivationMethod::EvoOffline, _))
        ));
    }

    #[test]
    fn original_nbt_unlock_updates_the_address_and_prompt_method() {
        let mut app = App::default();
        let (send, receive) = mpsc::channel();
        app.receiver = Some(receive);
        let (respond, _answer) = oneshot::channel::<bool>();
        send.send(ssh::Event::ConfirmActivation {
            host: "169.254.199.119:22".into(),
            hint: None,
            method: ssh::ActivationMethod::OriginalNbt,
            respond,
        })
        .unwrap();
        send.send(ssh::Event::Host("169.254.199.99".into()))
            .unwrap();
        app.poll();
        assert_eq!(app.host, "169.254.199.99");
        assert!(matches!(
            app.activation_confirmation.as_ref(),
            Some((_, _, ssh::ActivationMethod::OriginalNbt, _))
        ));
    }
}
