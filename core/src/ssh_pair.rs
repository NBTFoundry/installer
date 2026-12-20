// SPDX-License-Identifier: MPL-2.0
//! Pairing a phone from the installer (original NBT, pair.rs): the launcher's
//! `--pair-phone` runs on one channel until its `RESULT`, while the answer to
//! a phone's request and the stop each run as a command of their own on
//! another. Its output is never kept, logged or put in an error text: the
//! Wi-Fi code holds the car's Wi-Fi key and goes only to the pairing window.

use super::{Command, Event, Link, Output, execute, execute_streaming, phase, printable};
use crate::pair::{self, Line, Step};
use std::{future::Future, pin::Pin, sync::mpsc};
use tokio::sync::mpsc as async_mpsc;
use zeroize::Zeroizing;

/// How long the command may run past its window: a last answer, then its end.
const GRACE: u64 = 60;
/// The longest line taken: a longer one is dropped.
const LINE_MAX: usize = 4096;
/// What an operation started during a pairing is told.
const BUSY: &str = "A phone is being paired: try again once it ends.";

/// How a pairing ended: whether the phone is paired, what to tell the
/// owner, and whether the session ends (Disconnect came meanwhile).
pub(super) struct Ended {
    pub ok: bool,
    pub message: String,
    pub leave: bool,
}

type Running<'a> = Pin<Box<dyn Future<Output = Result<Output, String>> + 'a>>;

/// What the pairing has said so far.
#[derive(Default)]
struct Run {
    pid: Option<u32>,
    outcome: Option<pair::Outcome>,
    /// It printed something.
    seen: bool,
    /// Stop as soon as the process id is known.
    stop_wanted: bool,
    leave: bool,
    /// The request waiting for an answer.
    proposal: Option<Step>,
}

impl Run {
    fn line(&mut self, line: Line, events: &mpsc::Sender<Event>) {
        self.seen = true;
        let step = |step| {
            let _ = events.send(Event::Pairing(step));
        };
        let note = |text: String| {
            let _ = events.send(Event::Note(text));
        };
        match line {
            Line::Pid(pid) => self.pid = Some(pid),
            Line::Started(seconds) => {
                step(Step::Started(seconds));
                note(format!(
                    "Pairing open for {seconds} s: tap Pair a car in the NBT Manager phone app."
                ));
            }
            Line::Listening(address) => {
                let _ = events.send(Event::Detail(format!(
                    "Pairing: the phone app connects to {address}."
                )));
            }
            Line::Code(code) => {
                step(Step::Code(code));
                note(
                    "Pairing: scan the Wi-Fi code in the pairing window with the phone app.".into(),
                );
            }
            Line::NoCode => {
                step(Step::NoCode);
                note("Pairing: the head unit's Wi-Fi name and key could not be read: join its Wi-Fi in the phone's settings.".into());
            }
            Line::Waiting(seconds) => step(Step::Waiting(seconds)),
            Line::Usb { ready } => {
                step(Step::Usb { ready });
                note(if ready {
                    "Pairing: the phone on the cable is ready.".into()
                } else {
                    "Pairing: a phone is on the cable.".into()
                });
            }
            Line::Proposal { id, code, name } => {
                note(format!(
                    "Pairing: {} asks to pair. Answer in the pairing window.",
                    if name.is_empty() { "a phone" } else { &name }
                ));
                let proposal = Step::Proposal { id, code, name };
                self.proposal = Some(proposal.clone());
                step(proposal);
            }
            Line::Expired(id) => {
                if matches!(&self.proposal, Some(Step::Proposal { id: current, .. }) if *current == id)
                {
                    self.proposal = None;
                }
                step(Step::Expired(id));
                note("Pairing: the phone's request expired.".into());
            }
            Line::Result(outcome) => self.outcome = Some(outcome),
            Line::Other(text) => {
                let _ = events.send(Event::Detail(format!("Pairing: {text}")));
            }
        }
    }

    /// The answer command's end: a failed one offers the request again
    /// while the pairing runs (`running`).
    fn answered(
        &self,
        result: Result<Output, String>,
        running: bool,
        events: &mpsc::Sender<Event>,
    ) {
        let failure = match result {
            Ok(output) if output.succeeded(pair::ANSWERED) => {
                let _ = events.send(Event::Detail("Pairing: answer delivered.".into()));
                return;
            }
            Ok(output) => output.describe(),
            Err(error) => error,
        };
        let _ = events.send(Event::Detail(format!("Pairing answer: {failure}")));
        if !running {
            return;
        }
        let _ = events.send(Event::Note(
            "The answer did not reach NBT Manager: answer again.".into(),
        ));
        if let Some(proposal) = &self.proposal {
            let _ = events.send(Event::Pairing(proposal.clone()));
        }
    }
}

/// The stop command for the pairing process `pid`.
fn stopping<'a>(link: &'a Link, pid: u32, events: &mpsc::Sender<Event>) -> Running<'a> {
    let command = pair::stop_command(pid);
    let _ = events.send(Event::Detail(format!("Running: {command}")));
    Box::pin(async move { execute(link, &command, &[], 64, 10, |_| {}).await })
}

/// A stop command's end.
fn stopped(result: Result<Output, String>, events: &mpsc::Sender<Event>) {
    if let Err(error) = result {
        let _ = events.send(Event::Detail(format!("Pairing stop: {error}")));
    }
}

pub(super) async fn run(
    link: &Link,
    method: pair::Method,
    commands: &mut async_mpsc::UnboundedReceiver<Command>,
    events: &mpsc::Sender<Event>,
) -> Ended {
    let command = pair::start_command(method, pair::SECONDS);
    phase(events, 0, 1, "Pairing a phone", 0);
    let _ = events.send(Event::Detail(format!("Running: {command}")));
    let (lines_in, mut lines) = async_mpsc::unbounded_channel();
    let mut partial = Zeroizing::new(Vec::new());
    let mut run = Run::default();
    let mut answer: Option<Running> = None;
    let mut stop: Option<Running> = None;
    let result = {
        // Nothing of the output is kept (0 bytes): each line is parsed as it comes.
        let stream = execute_streaming(
            link,
            &command,
            &[],
            0,
            u64::from(pair::SECONDS) + GRACE,
            |_| {},
            |data| {
                partial.extend_from_slice(data);
                while let Some(end) = partial.iter().position(|&b| b == b'\n') {
                    let line = Zeroizing::new(partial.drain(..=end).collect::<Vec<u8>>());
                    let _ = lines_in.send(pair::parse_bytes(&line[..end]));
                }
                if partial.len() > LINE_MAX {
                    partial.clear();
                    let _ = lines_in.send(Line::Other("(a line too long)".into()));
                }
            },
        );
        tokio::pin!(stream);
        loop {
            tokio::select! {
                result = &mut stream => break Some(result),
                Some(line) = lines.recv() => run.line(line, events),
                result = async { answer.as_mut().expect("guarded").await }, if answer.is_some() => {
                    answer = None;
                    run.answered(result, true, events);
                }
                result = async { stop.as_mut().expect("guarded").await }, if stop.is_some() => {
                    stop = None;
                    stopped(result, events);
                    // The command ends with RESULT STOPPED; leaving does not wait for it.
                    if run.leave {
                        break None;
                    }
                }
                command = commands.recv() => match command {
                    Some(Command::PairAnswer { id, yes }) => {
                        if answer.is_some() {
                            let _ = events.send(Event::Detail("Pairing: an answer is already on its way.".into()));
                        } else if let Some(command) = pair::answer_command(&id, yes) {
                            let _ = events.send(Event::Detail(format!("Running: {command}")));
                            answer = Some(Box::pin(async move {
                                execute(link, &command, &[], 256, 30, |_| {}).await
                            }));
                        } else {
                            let _ = events.send(Event::Detail("Pairing: that request is not valid.".into()));
                        }
                    }
                    Some(Command::PairStop) => run.stop_wanted = true,
                    Some(Command::Disconnect) | None => {
                        run.stop_wanted = true;
                        run.leave = true;
                        // Not started yet: nothing to stop.
                        if run.pid.is_none() {
                            break None;
                        }
                    }
                    Some(Command::Execute { reply, .. }) => {
                        let _ = reply.send(Err("busy".into()));
                    }
                    Some(Command::Install { .. }) => {
                        let _ = events.send(Event::Note(BUSY.into()));
                        let _ = events.send(Event::InstallFinished(false));
                    }
                    Some(Command::Update { .. }) => {
                        let _ = events.send(Event::Note(BUSY.into()));
                        let _ = events.send(Event::UpdateFinished(false));
                    }
                    Some(Command::Bench { .. }) => {
                        let _ = events.send(Event::BenchFinished { ok: false, message: BUSY.into() });
                    }
                    Some(Command::Pair { .. }) => {
                        let _ = events.send(Event::Detail("Pairing: already under way.".into()));
                    }
                }
            }
            if let (Some(pid), true, None) = (run.pid, run.stop_wanted, &stop) {
                stop = Some(stopping(link, pid, events));
                // Asked once: a failed stop is not repeated.
                run.stop_wanted = false;
            }
        }
    };
    while let Ok(line) = lines.try_recv() {
        run.line(line, events);
    }
    if !partial.is_empty() {
        run.line(pair::parse_bytes(&partial), events);
    }
    // Their ends, when the pairing ended first.
    if let Some(answer) = answer {
        run.answered(answer.await, false, events);
    }
    if let Some(stop) = stop {
        stopped(stop.await, events);
    }
    let (ok, message) = match result {
        Some(Ok(output)) => {
            let _ = events.send(Event::Detail(format!(
                "Pairing: {}",
                output.describe_exit()
            )));
            if !output.stderr.is_empty() {
                let _ = events.send(Event::Detail(format!(
                    "Pairing errors: {}",
                    printable(&output.stderr)
                )));
            }
            pair::message(run.outcome.as_ref(), output.exit, run.seen)
        }
        Some(Err(error)) => {
            // Its window may still be open on the head unit: close it.
            if let Some(pid) = run.pid {
                stopped(stopping(link, pid, events).await, events);
            }
            let _ = events.send(Event::Detail(format!("Pairing: {error}")));
            (false, format!("The pairing did not complete: {error}"))
        }
        None => (false, "Pairing stopped: the installer disconnected.".into()),
    };
    Ended {
        ok,
        message,
        leave: run.leave,
    }
}
