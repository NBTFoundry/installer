// SPDX-License-Identifier: MPL-2.0
//! "Collect everything": one read-only report of what a car run needs, over
//! SSH, so no USB stick, shell or separate downloads are needed. Each section
//! is one fixed command using only tools the car inventory ran on the head unit
//! (cat, ls, mount, uname, pidin, sloginfo, audioconn -l; the EntryNav2's ps,
//! journalctl, dmesg, systemctl) and the shell's
//! built-ins (for, if, test, echo), with its own size
//! limit and timeout; a section that fails is noted and the rest still run.
//! Nothing here writes on the head unit.

use crate::bench::{LOG_MAX, ROOT, SYSTEM_LOG_MAX, VAR_OPT};
use crate::third_party::{OPT_AA, VAR_AA, VAR_NBTAPP};
use crate::unit::Profile;

/// 16 applications, two logs of 64 KiB each, and their name lines.
const APP_LOGS_MAX: usize = 16 * 2 * 64 * 1024 + 16 * 1024;

pub struct Section {
    pub name: &'static str,
    pub command: String,
    pub limit: usize,
    pub seconds: u64,
}

fn section(name: &'static str, command: String, limit: usize, seconds: u64) -> Section {
    Section {
        name,
        command,
        limit,
        seconds,
    }
}

/// The sections for `unit`, in report order.
pub fn sections(unit: &Profile) -> Vec<Section> {
    let manager = format!("{ROOT}/manager");
    let state = format!("{ROOT}/state/manager");
    let (hmi, plugins, other) = (unit.hmi_root, unit.plugins(), unit.other_plugins);
    // How the HMI plugins section names iDrive's other plugin folder.
    let scope = if other.starts_with("/var/") {
        "var"
    } else {
        "ro"
    };
    let mut all = vec![
        section("system", "uname -a; mount".into(), 16 * 1024, 30),
        section(
            "debug log",
            format!("cat {manager}/debug.log.1 {manager}/debug.log 2>/dev/null; exit 0"),
            LOG_MAX,
            60,
        ),
        section("system log", unit.system.log.into(), SYSTEM_LOG_MAX, 300),
        // Each application's log (manager PROTOCOL.md, "Logs"): output.log.1
        // then output.log, at most 64 KiB each, for at most 16 applications.
        section(
            "application logs",
            format!(
                "for d in {ROOT}/state/*; do for f in $d/output.log.1 $d/output.log; do \
                 if test -f $f; then echo \"--- $f\"; cat $f; fi; done; done; exit 0"
            ),
            APP_LOGS_MAX,
            60,
        ),
        // Read only: -l lists; only -b/-r build or remove a connection. As in
        // tools/car_inventory.sh: both places it may be (which one the car
        // uses is not established), stopped after 10 s if the car's
        // ConnectionMaster does not answer.
        section(
            "audio connections",
            "for a in /fs/sda0/opt/mm/bin/audioconn /opt/mm/bin/audioconn; do \
             if [ -x $a ]; then LD_PRELOAD= $a -l & p=$!; n=0; \
             while kill -0 $p 2>/dev/null && [ $n -lt 10 ]; do sleep 1; n=$((n+1)); done; \
             kill $p 2>/dev/null && echo audioconn -l stopped after 10 s; wait $p; exit; fi; \
             done; echo audioconn not found; exit 1"
                .into(),
            64 * 1024,
            20,
        ),
        section("processes", unit.system.processes.into(), 256 * 1024, 30),
        section(
            "process manager",
            unit.system.services.into(),
            64 * 1024,
            15,
        ),
        section(
            "capture shim",
            format!(
                "cat {state}/shim-state {state}/idrive-start {state}/idrive-crashed; ls -l {state}/hmi.env {state}/libnbt-capture.so /opt/sys/etc/starter.cfg"
            ),
            4096,
            15,
        ),
        section(
            "manager files",
            format!("ls -ld /var {VAR_OPT}; ls -lR {manager} {ROOT}/state {ROOT}/apps"),
            128 * 1024,
            30,
        ),
        section(
            "HMI plugins",
            format!(
                "ls -ld {hmi} {plugins}; \
                 if test -d {plugins}; then ls -la {plugins}/; fi; \
                 for d in NbtManager .NbtManager.setup .NbtManager.old; do \
                 if test -d {plugins}/$d; then echo \"--- $d\"; \
                 ls -la {plugins}/$d/; fi; done; \
                 if test -d {other}; then echo \"--- {scope} Plugins\"; \
                 ls -la {other}/; fi; \
                 for p in {OPT_AA} {VAR_AA} {VAR_NBTAPP}; do \
                 if test -e $p || test -L $p; then ls -ld $p; fi; done; exit 0"
            ),
            32 * 1024,
            15,
        ),
        section("shared memory", "ls -l /dev/shmem".into(), 16 * 1024, 15),
        // Whether the manager uses the car screen (screen.rs), read only.
        section(
            "car screen",
            crate::screen::command(crate::screen::Request::Status),
            1024,
            15,
        ),
    ];
    // No capture shim on a unit without one; the car screen switch is the
    // NBT's; audioconn is QNX's (`/opt/mm`).
    all.retain(|section| match section.name {
        "capture shim" => unit.capture,
        "car screen" => unit.screen_switch,
        "audio connections" => unit.data.is_none(),
        _ => true,
    });
    all
}

/// The last display test of the session (NBT), as its own section.
pub fn append_display_test(report: &mut Vec<u8>, lines: &[u8]) {
    report.extend_from_slice(b"\n===== display test (last run this session) =====\n");
    report.extend_from_slice(lines);
    if !lines.ends_with(b"\n") {
        report.push(b'\n');
    }
}

/// What one section's command produced.
pub struct Output<'a> {
    pub stdout: &'a [u8],
    pub stderr: &'a [u8],
    pub exit: Option<u32>,
    pub truncated: bool,
}

/// The report's first line.
pub fn title(unix_seconds: u64) -> Vec<u8> {
    format!("NBT Manager collection, {unix_seconds} s since 1970 (installer clock)\n").into_bytes()
}

/// One section's output in the report.
pub fn append(report: &mut Vec<u8>, section: &Section, result: Result<Output<'_>, &str>) {
    report.extend_from_slice(
        format!("\n===== {} =====\n$ {}\n", section.name, section.command).as_bytes(),
    );
    match result {
        Ok(Output {
            stdout,
            stderr,
            exit,
            truncated,
        }) => {
            report.extend_from_slice(stdout);
            if !stdout.is_empty() && !stdout.ends_with(b"\n") {
                report.push(b'\n');
            }
            if !stderr.is_empty() {
                report.extend_from_slice(b"----- standard error -----\n");
                report.extend_from_slice(stderr);
                if !stderr.ends_with(b"\n") {
                    report.push(b'\n');
                }
            }
            let exit = exit.map_or("none".into(), |code| code.to_string());
            report.extend_from_slice(
                format!(
                    "----- exit {exit}{} -----\n",
                    if truncated {
                        ", cut at the size limit"
                    } else {
                        ""
                    }
                )
                .as_bytes(),
            );
        }
        Err(error) => {
            report.extend_from_slice(format!("----- not completed: {error} -----\n").as_bytes())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::unit::{ENTRYNAV2, EVO, ORIGINAL_NBT};

    #[test]
    fn sections_are_read_only_and_quoted_once() {
        for unit in [&EVO, &ORIGINAL_NBT, &ENTRYNAV2] {
            read_only_and_quoted_once(unit);
        }
        let original = sections(&ORIGINAL_NBT);
        assert!(!original.iter().any(|s| s.name == "capture shim"));
        assert!(
            original
                .iter()
                .any(|s| s.name == "car screen" && s.command.ends_with(" --display-status"))
        );
        assert!(!sections(&EVO).iter().any(|s| s.name == "car screen"));
        let hmi = original.iter().find(|s| s.name == "HMI plugins").unwrap();
        assert!(
            hmi.command
                .starts_with("ls -ld /var/opt/hmi/data/rw /var/opt/hmi/data/rw/Plugins;")
                && hmi
                    .command
                    .contains("if test -d /opt/hmi/data/ro/Plugins; then echo \"--- ro Plugins\""),
            "{}",
            hmi.command
        );
        let mut report = Vec::new();
        append_display_test(&mut report, b"RESULT OK");
        assert_eq!(
            report,
            b"\n===== display test (last run this session) =====\nRESULT OK\n"
        );
    }

    fn read_only_and_quoted_once(unit: &Profile) {
        let all = sections(unit);
        assert!(all.len() >= 8);
        for s in &all {
            // ssh.rs quotes each command once for the login shell.
            assert!(!s.command.contains('\''), "{}", s.command);
            for writer in [" rm ", ">", "mkdir", "chmod", "mount -u", " -b ", " -r "] {
                let probe = format!(" {} ", s.command);
                assert!(
                    !probe.contains(writer) || s.command.contains("2>/dev/null"),
                    "{writer} in {}",
                    s.command
                );
            }
            assert!(s.limit > 0 && s.seconds > 0);
        }
        let audio = all.iter().find(|s| s.name == "audio connections");
        assert_eq!(audio.is_none(), unit == &ENTRYNAV2);
        if let Some(audio) = audio {
            assert!(audio.command.contains("LD_PRELOAD= $a -l &"));
            assert!(!audio.command.contains(" -b") && !audio.command.contains(" -r"));
        }
        let hmi = all.iter().find(|s| s.name == "HMI plugins").unwrap();
        assert!(hmi.command.contains(&unit.plugins()), "{}", hmi.command);
        let files = all.iter().find(|s| s.name == "manager files").unwrap();
        assert!(files.command.contains(VAR_OPT), "{}", files.command);
        // Every application's log, the older file first, each named.
        let apps = all.iter().find(|s| s.name == "application logs").unwrap();
        assert_eq!(
            apps.command,
            "for d in /var/opt/nbt-manager/state/*; do for f in $d/output.log.1 $d/output.log; do \
             if test -f $f; then echo \"--- $f\"; cat $f; fi; done; done; exit 0"
        );
        assert!(apps.limit >= 16 * 2 * 64 * 1024);
    }

    #[test]
    fn a_report_names_each_section_and_its_outcome() {
        let all = sections(&EVO);
        let named = |name: &str| all.iter().find(|s| s.name == name).unwrap();
        let mut report = title(42);
        let output = |stdout, stderr, exit, truncated| Output {
            stdout,
            stderr,
            exit,
            truncated,
        };
        append(
            &mut report,
            named("system"),
            Ok(output(b"QNX\n", b"", Some(0), false)),
        );
        append(
            &mut report,
            named("audio connections"),
            Ok(output(b"list", b"warn\n", Some(1), true)),
        );
        append(&mut report, named("processes"), Err("timed out"));
        let text = String::from_utf8(report).unwrap();
        assert!(text.starts_with("NBT Manager collection, 42 s"));
        assert!(text.contains("===== system =====\n$ uname -a; mount\nQNX\n----- exit 0 -----\n"));
        assert!(text.contains(
            "list\n----- standard error -----\nwarn\n----- exit 1, cut at the size limit -----"
        ));
        assert!(
            text.contains("===== processes =====\n$ pidin arg\n----- not completed: timed out")
        );
    }
}
