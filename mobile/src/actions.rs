// SPDX-License-Identifier: MPL-2.0
//! Generic actions for a signed JS program. Large inputs never cross the JS bridge.
use super::*;

#[derive(uniffi::Object)]
pub struct PreparedRelease {
    snapshot: bundle::Snapshot,
}

#[derive(uniffi::Record)]
pub struct PreparedInfo {
    pub version: String,
    pub sequence: u64,
    pub compatibility: String,
    pub sha256: String,
    pub size: u64,
    pub launcher_size: u64,
    pub key_size: u64,
    /// The head unit it is for (`qnx6.5-armv7le`, `qnx6.5-x86`): `execute`
    /// refuses its components on another unit with the error `platform`.
    pub platform: String,
}

#[uniffi::export]
impl PreparedRelease {
    #[uniffi::constructor]
    pub fn open(path: Option<String>) -> Result<Arc<Self>, InstallerError> {
        let snapshot =
            bundle::snapshot(path.as_deref().map(Path::new)).ok_or_else(|| invalid("release"))?;
        Ok(Arc::new(Self { snapshot }))
    }
    pub fn info(&self) -> PreparedInfo {
        let s = &self.snapshot;
        PreparedInfo {
            version: s.metadata.version.clone(),
            sequence: s.metadata.sequence,
            compatibility: s.metadata.compatibility.clone(),
            sha256: s.sha256.clone(),
            size: s.bytes.len() as u64,
            launcher_size: s.launcher.len() as u64,
            key_size: s.key.len() as u64,
            platform: s.metadata.unit.platform.to_owned(),
        }
    }
}

#[derive(uniffi::Record)]
pub struct CommandResult {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit: Option<u32>,
    pub signal: Option<String>,
    pub truncated: bool,
}

#[uniffi::export]
impl Session {
    /// Call on a worker thread. Disconnect cancels the command and releases the waiter.
    /// A release's components (`launcher`, `release`, `keyRelease`) are sent
    /// only to the head unit they are for: else the error `platform`, with
    /// nothing sent.
    pub fn execute(
        &self,
        command: String,
        stdin: Vec<u8>,
        source: String,
        release: Option<Arc<PreparedRelease>>,
        max_stdout: u32,
        seconds: u32,
    ) -> Result<CommandResult, InstallerError> {
        if command.is_empty()
            || command.len() > 65536
            || !command.is_ascii()
            || command.contains(['\0', '\''])
            || stdin.len() > 65536
            || max_stdout > 16 * 1024 * 1024
            || !(1..=600).contains(&seconds)
        {
            return Err(invalid("invalid"));
        }
        let mut inputs: Vec<Arc<[u8]>> = vec![];
        let mut platform = None;
        if !stdin.is_empty() {
            inputs.push(stdin.into());
        }
        if !source.is_empty() {
            if source == "testApp" {
                let app = bundle::test_app().ok_or_else(|| invalid("release"))?;
                inputs.push(app.key.into());
                inputs.push(app.package.into());
            } else {
                let release = release.ok_or_else(|| invalid("release"))?;
                let s = &release.snapshot;
                platform = Some(s.metadata.unit.platform);
                match source.as_str() {
                    "launcher" => inputs.push(s.launcher.clone()),
                    "release" => inputs.push(s.bytes.clone()),
                    "keyRelease" => {
                        inputs.push(s.key.clone());
                        inputs.push(s.bytes.clone());
                    }
                    _ => return Err(invalid("invalid")),
                }
            }
        }
        let (reply, result) = oneshot::channel();
        self.commands
            .send(ssh::Command::Execute {
                request: ssh::Execution {
                    command,
                    inputs,
                    max_stdout: max_stdout as usize,
                    seconds: seconds.into(),
                    platform,
                },
                reply,
            })
            .map_err(|_| invalid("closed"))?;
        let output = result
            .blocking_recv()
            .map_err(|_| invalid("closed"))?
            .map_err(|e| {
                invalid(if e == ssh::WRONG_PLATFORM {
                    "platform"
                } else if e.starts_with("no end after") {
                    "transport-started"
                } else {
                    "transport"
                })
            })?;
        Ok(CommandResult {
            stdout: output.stdout,
            stderr: output.stderr,
            exit: output.exit,
            signal: output.signal,
            truncated: output.truncated,
        })
    }
}

#[uniffi::export]
pub fn action_host_version() -> u32 {
    1
}

#[uniffi::export]
pub fn staging_nonce() -> String {
    use rand::TryRng;
    let mut bytes = [0u8; 16];
    if rand::rngs::SysRng.try_fill_bytes(&mut bytes).is_err() {
        return String::new();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(uniffi::Record)]
pub struct CodingValue {
    pub function: String,
    pub target: String,
    pub value: String,
}

#[uniffi::export]
pub fn parse_coding(
    output: String,
    fields: Vec<String>,
) -> Result<Vec<CodingValue>, InstallerError> {
    nbt_installer_core::coding_data::parse(output.as_bytes(), &fields)
        .map(|values| {
            values
                .into_iter()
                .map(|v| CodingValue {
                    function: v.function,
                    target: v.target,
                    value: v.value,
                })
                .collect()
        })
        .map_err(|_| invalid("coding"))
}

#[uniffi::export]
pub fn coding_script(values: Vec<CodingValue>, save: bool) -> Result<String, InstallerError> {
    let values = values
        .into_iter()
        .map(|v| nbt_installer_core::coding_data::Value {
            function: v.function,
            target: v.target,
            value: v.value,
        })
        .collect::<Vec<_>>();
    let bytes =
        nbt_installer_core::coding_data::serialize(&values, save).map_err(|_| invalid("coding"))?;
    String::from_utf8(bytes).map_err(|_| invalid("coding"))
}

#[derive(uniffi::Record)]
pub struct TestAppInfo {
    pub compatibility: String,
    pub key_size: u64,
    pub size: u64,
    pub sha256: String,
}
#[uniffi::export]
pub fn test_app_info() -> Option<TestAppInfo> {
    bundle::test_app().map(|app| TestAppInfo {
        compatibility: app.compatibility,
        key_size: app.key.len() as u64,
        size: app.package.len() as u64,
        sha256: app.sha256,
    })
}
