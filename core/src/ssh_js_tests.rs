// SPDX-License-Identifier: MPL-2.0
/// Both action implementations use the same SSH server and native executor.
#[test]
fn javascript_and_desktop_actions_agree_over_ssh() {
    for (response, operation) in [(4, "install"), (7, "install"), (4, "update"), (5, "update")] {
        let (send, receive) = mpsc::channel();
        let commands = start(settings(serve(response), "test-secret"), send);
        while !matches!(next(&receive), Event::Target(true)) {}
        let command = if operation == "install" {
            Command::Install { unit: &unit::EVO, launcher: b"test-launcher", release: b"test-release", key: b"key",
                sha256: crate::release::hash_hex(b"test-release"), compatibility: "demo-1".into() }
        } else {
            Command::Update { unit: &unit::EVO, launcher: b"test-launcher", release: b"test-release",
                sha256: crate::release::hash_hex(b"test-release") }
        };
        commands.send(command).unwrap();
        let mut desktop_restart = false;
        let desktop_ok = loop {
            match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::RestartNeeded => desktop_restart = true,
                Event::InstallFinished(ok) | Event::UpdateFinished(ok) => break ok,
                Event::Finished(message) => panic!("{message}"),
                _ => {}
            }
        };
        commands.send(Command::Disconnect).unwrap();
        let (js_ok, js_restart) = run_javascript_ssh(serve(response), operation);
        assert_eq!((js_ok, js_restart), (desktop_ok, desktop_restart), "{operation} response {response}");
    }
}

fn run_javascript_ssh(port: u16, operation: &str) -> (bool, bool) {
    run_javascript_ssh_with_arg(port, operation, None).0
}

fn run_javascript_ssh_with_arg(
    port: u16,
    operation: &str,
    argument: Option<&str>,
) -> ((bool, bool), Option<serde_json::Value>) {
    run_javascript_ssh_core(port, operation, argument, false)
}

/// `coding_writes`: the JS core with its coding write switch on (off as built).
fn run_javascript_ssh_core(
    port: u16,
    operation: &str,
    argument: Option<&str>,
    coding_writes: bool,
) -> ((bool, bool), Option<serde_json::Value>) {
    let (outcome, mut last) = run_javascript_ssh_events(port, operation, argument, coding_writes);
    (outcome, last.remove("thirdParty"))
}

/// The outcome and the last event of each type the JS core sent.
fn run_javascript_ssh_events(
    port: u16,
    operation: &str,
    argument: Option<&str>,
    coding_writes: bool,
) -> ((bool, bool), std::collections::HashMap<String, serde_json::Value>) {
    use std::{io::{BufRead, BufReader, Write}, process::{Command as Process, Stdio}};
    use serde_json::{Value, json};
    let (send, receive) = mpsc::channel();
    let commands = start_actions(settings(port, "test-secret"), send);
    while !matches!(next(&receive), Event::Target(true)) {}
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../js/ssh-conformance.mjs");
    let mut cmd = Process::new("node");
    cmd.arg(script).arg(operation);
    if coding_writes {
        cmd.env("NBT_TEST_CODING_WRITES", "1");
    }
    if let Some(arg) = argument {
        cmd.arg(arg);
    }
    let mut child = cmd
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (mut finished, mut restart, mut closed) = (None, false, false);
    let mut last = std::collections::HashMap::new();
    for line in stdout.lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let reply = match request["op"].as_str().unwrap() {
            "event" => {
                let event = &request["event"];
                let kind = event["type"].as_str().unwrap();
                match kind {
                    "restartNeeded" => restart = true,
                    "installFinished" | "updateFinished" | "toolFinished" => finished = event["ok"].as_bool(),
                    _ => {}
                }
                last.insert(kind.to_owned(), event.clone());
                continue;
            }
            "done" => break,
            "release" => json!({"handle": 1, "size":12, "keySize":3, "launcherSize":13,
                "compatibility":"demo-1", "sha256":crate::release::hash_hex(b"test-release")}),
            "close" => { assert_eq!(request["handle"], 1); closed = true; Value::Null }
            "parseCoding" => {
                let fields = request["fields"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_owned()).collect::<Vec<_>>();
                let values = crate::coding_data::parse(request["output"].as_str().unwrap().as_bytes(), &fields).unwrap();
                json!(values.iter().map(|v| json!({"function":v.function,"target":v.target,"value":v.value})).collect::<Vec<_>>())
            }
            "codingScript" => {
                let values = request["values"].as_array().unwrap().iter().map(|v| crate::coding_data::Value {
                    function: v["function"].as_str().unwrap().into(), target: v["target"].as_str().unwrap().into(), value:v["value"].as_str().unwrap().into()
                }).collect::<Vec<_>>();
                // As the phone's native host: a refused script is an error the JS sees.
                match crate::coding_data::serialize(&values, request["save"].as_bool().unwrap()) {
                    Ok(script) => json!(String::from_utf8(script).unwrap()),
                    Err(error) => { writeln!(stdin, "{}", json!({"error":error})).unwrap(); continue; }
                }
            }
            "execute" => {
                let mut inputs: Vec<Arc<[u8]>> = vec![];
                let text = request["stdin"].as_str().unwrap().as_bytes();
                if !text.is_empty() { inputs.push(text.into()); }
                match request["source"].as_str().unwrap() {
                    "launcher" => inputs.push(b"test-launcher".as_slice().into()),
                    "release" => inputs.push(b"test-release".as_slice().into()),
                    "keyRelease" => { inputs.push(b"key".as_slice().into()); inputs.push(b"test-release".as_slice().into()); }
                    "" => {}, other => panic!("unexpected bulk source {other}"),
                }
                let (reply, result) = oneshot::channel();
                commands.send(Command::Execute { request: Execution {
                    command: request["command"].as_str().unwrap().into(), inputs,
                    max_stdout: request["limit"].as_u64().unwrap() as usize,
                    seconds: request["seconds"].as_u64().unwrap(), platform: None,
                }, reply }).unwrap();
                match result.blocking_recv().unwrap() {
                    Ok(output) => json!({"stdout":String::from_utf8_lossy(&output.stdout),
                        "stderr":String::from_utf8_lossy(&output.stderr), "exit":output.exit,
                        "signal":output.signal, "truncated":output.truncated}),
                    Err(error) => { writeln!(stdin, "{}", json!({"error":error})).unwrap(); continue; }
                }
            }
            other => panic!("unknown request {other}"),
        };
        writeln!(stdin, "{}", json!({"value":reply})).unwrap();
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
    if operation == "install" || operation == "update" { assert!(closed, "prepared release not closed"); }
    commands.send(Command::Disconnect).unwrap();
    let outcome = if operation == "connected" {
        (true, restart)
    } else {
        (finished.expect("JS did not report an outcome"), restart)
    };
    (outcome, last)
}

#[cfg(unix)]
#[test]
fn javascript_coding_and_restore_use_native_ssh_and_coding_mechanics() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("nbt-js-coding-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("Plugins")).unwrap();
    let values = dir.join("values");
    let original = "REMOTE_HMI=NICHT_AKTIV\nA4A=AKTIV\nA4A_REMOTE_APPS=NICHT_AKTIV\n";
    std::fs::write(&values, original).unwrap();
    let shell = dir.join("sysetshellevo");
    std::fs::write(&shell, format!(r##"#!/bin/sh
values="{}"
while read command rest; do
  case "$command" in
    dumpc) value=$(sed -n "s/^$rest=//p" "$values"); echo "setc $rest=$value" ;;
    setc) name=${{rest%%=*}}; grep -v "^$name=" "$values" > "$values.new"; echo "$rest" >> "$values.new"; mv "$values.new" "$values" ;;
    store|getlast) echo OK ;;
    exit) exit 0 ;;
  esac
done
"##, values.display())).unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    let target = ShellTarget { root: dir.join("root"), plugins:dir.join("Plugins"), launcher:None, coding:Some(shell) };
    let port = serve_target(0, None, Some(target), Algorithm::Ed25519);
    // As built, coding writes are off in the JS core and natively: nothing runs.
    let writes = crate::coding::test_writes::hold(false);
    assert_eq!(run_javascript_ssh(port, "codeForApps"), (false, false));
    assert_eq!(run_javascript_ssh(port, "restoreCoding"), (false, false));
    assert_eq!(std::fs::read_to_string(&values).unwrap(), original);
    assert!(!dir.join("root.coding").exists());
    // Coding checked, writes off: the JS core and the desktop both delete the
    // installer's backup folder only, never the coding, and read it again.
    std::fs::write(dir.join("keep"), "keep").unwrap();
    for javascript in [true, false] {
        std::fs::create_dir_all(dir.join("root.coding")).unwrap();
        std::fs::write(dir.join("root.coding/backup"), "setc REMOTE_HMI=NICHT_AKTIV\n").unwrap();
        let (ok, restart, changed) = if javascript {
            let ((ok, restart), events) = run_javascript_ssh_events(port, "codingChecked", None, false);
            let coding = &events["coding"];
            assert_eq!(coding["known"], true);
            assert_eq!(coding["dismissible"], false);
            (ok, restart, coding["changed"].as_bool().unwrap())
        } else {
            let (send, receive) = mpsc::channel();
            let commands = start(settings(port, "test-secret"), send);
            while !matches!(next(&receive), Event::Target(true)) {}
            commands.send(Command::Bench { action: crate::bench::Action::CodingChecked, test_app: None }).unwrap();
            let (mut restart, mut changed) = (false, None);
            let ok = loop {
                match receive.recv_timeout(Duration::from_secs(30)).unwrap() {
                    Event::RestartNeeded => restart = true,
                    Event::Coding(status) => changed = Some(status.changed),
                    Event::BenchFinished { ok, .. } => break ok,
                    Event::Finished(message) => panic!("{message}"),
                    _ => {}
                }
            };
            commands.send(Command::Disconnect).unwrap();
            (ok, restart, changed.unwrap())
        };
        assert_eq!((ok, restart, changed), (true, false, false), "javascript {javascript}");
        assert!(!dir.join("root.coding").exists());
        assert_eq!(std::fs::read_to_string(&values).unwrap(), original);
        assert_eq!(std::fs::read_to_string(dir.join("keep")).unwrap(), "keep");
        assert!(dir.join("Plugins").exists());
    }
    // The JS core's switch alone does not write either: the native mechanics
    // refuse a script that stores.
    assert_eq!(run_javascript_ssh_core(port, "codeForApps", None, true).0, (false, false));
    assert!(std::fs::read_to_string(&values).unwrap().contains("NICHT_AKTIV"));
    let _ = std::fs::remove_dir_all(dir.join("root.coding"));
    // The write path, for when a car proves it.
    writes.set(true);
    assert_eq!(run_javascript_ssh_core(port, "codeForApps", None, true).0, (true, true));
    assert!(!std::fs::read_to_string(&values).unwrap().contains("NICHT_AKTIV"));
    assert_eq!(run_javascript_ssh_core(port, "restoreCoding", None, true).0, (true, true));
    drop(writes);
    let mut found = std::fs::read_to_string(&values).unwrap().lines().map(str::to_owned).collect::<Vec<_>>();
    let mut expected = original.lines().map(str::to_owned).collect::<Vec<_>>();
    found.sort(); expected.sort(); assert_eq!(found, expected);
    assert!(!dir.join("root.coding/backup").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn javascript_third_party_inspect_and_removal_agree_with_rust_over_ssh() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(format!("nbt-js-third-party-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("root");
    let plugins = base.join("Plugins");
    let var_plugins = root.with_extension("var-plugins");
    let opt_aa = root.with_extension("opt-aa");
    let var_nbtapp = root.with_extension("var-nbtapp");
    for path in [
        &root,
        &plugins.join("NbtManager"),
        &plugins.join("NbtAad"),
        &var_plugins.join("Conflict"),
        &opt_aa,
        &var_nbtapp,
    ] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(
        plugins.join("NbtAad/NbtAad.manifest"),
        "<plugin><pluginAppConnector><id>210</id></pluginAppConnector></plugin>",
    )
    .unwrap();
    std::fs::write(
        var_plugins.join("Conflict/Conflict.manifest"),
        "<plugin><pluginAppConnector><id>220</id></pluginAppConnector></plugin>",
    )
    .unwrap();
    set_mode(&plugins, 0o555);
    let target = ShellTarget {
        root: root.clone(),
        plugins: plugins.clone(),
        launcher: None,
        coding: None,
    };
    let port = serve_target(0, None, Some(target), Algorithm::Ed25519);

    let ((ok, _), status) = run_javascript_ssh_with_arg(port, "connected", None);
    assert!(ok);
    let items = status.unwrap()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 3);

    let ((ok, restart), _) = run_javascript_ssh_with_arg(port, "removeThirdParty", Some("companion:nbtapp"));
    assert!(ok && !restart);
    assert!(!var_nbtapp.exists());

    let ((ok, restart), after) =
        run_javascript_ssh_with_arg(port, "cleanThirdParty", Some("plugin:ro:NbtAad\nplugin:var:Conflict"));
    assert!(ok && restart);
    assert!(!plugins.join("NbtAad").exists());
    assert!(!var_plugins.join("Conflict").exists());
    assert!(!opt_aa.exists());
    assert!(plugins.join("NbtManager").exists());
    assert_eq!(
        std::fs::metadata(&plugins).unwrap().permissions().mode() & 0o777,
        0o555
    );
    assert!(after.unwrap()["items"].as_array().unwrap().is_empty());

    set_mode(&plugins, 0o755);
    let _ = std::fs::remove_dir_all(&base);
}
