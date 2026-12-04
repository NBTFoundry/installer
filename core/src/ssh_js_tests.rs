// SPDX-License-Identifier: MPL-2.0
/// Both action implementations use the same SSH server and native executor.
#[test]
fn javascript_and_desktop_actions_agree_over_ssh() {
    for (response, operation) in [(4, "install"), (7, "install"), (4, "update"), (5, "update")] {
        let (send, receive) = mpsc::channel();
        let commands = start(settings(serve(response), "test-secret"), send);
        while !matches!(next(&receive), Event::Target(true)) {}
        let command = if operation == "install" {
            Command::Install { launcher: b"test-launcher", release: b"test-release", key: b"key",
                sha256: crate::release::hash_hex(b"test-release"), compatibility: "demo-1".into() }
        } else {
            Command::Update { launcher: b"test-launcher", release: b"test-release",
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
    use std::{io::{BufRead, BufReader, Write}, process::{Command as Process, Stdio}};
    use serde_json::{Value, json};
    let (send, receive) = mpsc::channel();
    let commands = start_actions(settings(port, "test-secret"), send);
    while !matches!(next(&receive), Event::Target(true)) {}
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../js/ssh-conformance.mjs");
    let mut child = Process::new("node").arg(script).arg(operation)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (mut finished, mut restart, mut closed) = (None, false, false);
    for line in stdout.lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let reply = match request["op"].as_str().unwrap() {
            "event" => {
                let event = &request["event"];
                match event["type"].as_str().unwrap() {
                    "restartNeeded" => restart = true,
                    "installFinished" | "updateFinished" | "toolFinished" => finished = event["ok"].as_bool(),
                    _ => {}
                }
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
                json!(String::from_utf8(crate::coding_data::serialize(&values, request["save"].as_bool().unwrap()).unwrap()).unwrap())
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
                    seconds: request["seconds"].as_u64().unwrap(),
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
    (finished.expect("JS did not report an outcome"), restart)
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
    assert_eq!(run_javascript_ssh(port, "codeForApps"), (true, true));
    assert!(!std::fs::read_to_string(&values).unwrap().contains("NICHT_AKTIV"));
    assert_eq!(run_javascript_ssh(port, "restoreCoding"), (true, true));
    let mut found = std::fs::read_to_string(&values).unwrap().lines().map(str::to_owned).collect::<Vec<_>>();
    let mut expected = original.lines().map(str::to_owned).collect::<Vec<_>>();
    found.sort(); expected.sort(); assert_eq!(found, expected);
    assert!(!dir.join("root.coding/backup").exists());
    std::fs::remove_dir_all(dir).unwrap();
}
