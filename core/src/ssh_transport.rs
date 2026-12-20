// SPDX-License-Identifier: MPL-2.0
//! Shared SSH channel execution; action-specific checks belong to callers.
use super::*;

/* Counts the bytes written to the SSH socket. Upload progress follows what
 * has left the computer, not what was queued: the SSH window lets megabytes
 * queue ahead of a slow link. */
pub(super) struct Counted<S> {
    pub(super) inner: S,
    pub(super) written: Arc<AtomicUsize>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = &mut *self;
        let result = Pin::new(&mut this.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(bytes)) = result {
            this.written.fetch_add(bytes, Ordering::Relaxed);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// An authenticated session and its socket's byte counter.
pub(super) struct Link {
    pub(super) session: client::Handle<Handler>,
    pub(super) wire: Arc<AtomicUsize>,
    pub(super) on_omap: bool,
    /// The head unit, once read after Connect (unit.rs).
    pub(super) unit: Option<&'static unit::Profile>,
}

/// Standard error kept per command, for the log; the rest is dropped.
const STDERR_KEPT: usize = 4096;

/// What one remote command did, kept whole so the log can show it.
#[derive(Default)]
pub struct Output {
    pub exit: Option<u32>,
    pub signal: Option<String>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Output beyond the kept bytes was dropped.
    pub truncated: bool,
}

fn keep(buffer: &mut Vec<u8>, data: &[u8], limit: usize, truncated: &mut bool) {
    let room = limit.saturating_sub(buffer.len());
    if data.len() > room {
        *truncated = true;
    }
    buffer.extend_from_slice(&data[..data.len().min(room)]);
}

/// Bytes from the head unit as one quoted, escaped line (at most 2 KiB shown).
pub(super) fn printable(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "(none)".into();
    }
    let shown = &bytes[..bytes.len().min(2048)];
    let mut text = format!("{:?}", String::from_utf8_lossy(shown));
    if shown.len() < bytes.len() {
        text.push('…');
    }
    text
}

impl Output {
    fn record(&mut self, message: ChannelMsg, max_stdout: usize, stdout: &mut impl FnMut(&[u8])) {
        match message {
            ChannelMsg::Data { data } => {
                stdout(&data);
                keep(&mut self.stdout, &data, max_stdout, &mut self.truncated)
            }
            ChannelMsg::ExtendedData { data, .. } => {
                keep(&mut self.stderr, &data, STDERR_KEPT, &mut self.truncated)
            }
            ChannelMsg::ExitStatus { exit_status } => {
                self.exit.get_or_insert(exit_status);
            }
            ChannelMsg::ExitSignal {
                signal_name,
                error_message,
                ..
            } => {
                self.signal = Some(format!("{signal_name:?} {error_message}"));
            }
            _ => {}
        }
    }

    /// Exit status 0, no signal and exactly `expected` on standard output.
    pub(super) fn succeeded(&self, expected: &[u8]) -> bool {
        self.exit == Some(0) && self.signal.is_none() && !self.truncated && self.stdout == expected
    }

    /// The exit status, and the signal if any.
    pub(super) fn describe_exit(&self) -> String {
        let mut text = match self.exit {
            Some(code) => format!("exit status {code}"),
            None => "no exit status".into(),
        };
        if let Some(signal) = &self.signal {
            text += &format!(", signal {signal}");
        }
        text
    }

    pub(super) fn describe(&self) -> String {
        let mut text = match self.exit {
            Some(code) => format!("exit status {code}"),
            None => "no exit status".into(),
        };
        if let Some(signal) = &self.signal {
            text += &format!(", signal {signal}");
        }
        text += &format!(
            "; stdout {}; stderr {}",
            printable(&self.stdout),
            printable(&self.stderr)
        );
        if self.truncated {
            text += " (output truncated)";
        }
        text
    }
}

/* Runs `command`, streams `inputs` to its standard input followed by EOF and
 * collects its output until the channel closes. Output is read while input
 * is still being sent, so a command that exits early is reported with its
 * exit status and error text instead of as a stalled upload. An error names
 * the step that broke and includes what the command printed by then.
 * `progress` receives the input bytes that have reached the socket so far
 * (bounded by those queued), at most five times a second. */
pub(super) async fn execute(
    link: &Link,
    command: &str,
    inputs: &[&[u8]],
    max_stdout: usize,
    seconds: u64,
    progress: impl FnMut(usize),
) -> Result<Output, String> {
    execute_streaming(link, command, inputs, max_stdout, seconds, progress, |_| {}).await
}

/* `execute`, with each piece of standard output also given to `stdout` as it
 * arrives, for a tool whose lines are shown while it runs. */
pub(super) async fn execute_streaming(
    link: &Link,
    command: &str,
    inputs: &[&[u8]],
    max_stdout: usize,
    seconds: u64,
    mut progress: impl FnMut(usize),
    mut stdout: impl FnMut(&[u8]),
) -> Result<Output, String> {
    let session = &link.session;
    let mut deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let channel = match tokio::time::timeout_at(deadline, session.channel_open_session()).await {
        Ok(Ok(channel)) => channel,
        Ok(Err(error)) => return Err(format!("could not open an SSH channel: {error}")),
        Err(_) => return Err("timed out opening an SSH channel".into()),
    };
    let (mut reader, writer) = channel.split();
    let Some(command) = remote_shell(command, link.on_omap) else {
        return Err("command contains a single quote".into());
    };
    match tokio::time::timeout_at(deadline, writer.exec(true, command)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(format!("could not send the command: {error}")),
        Err(_) => return Err("timed out sending the command".into()),
    }
    let mut output = Output::default();
    // Input starts once the server accepts the command; anything else that
    // arrives first (window adjustments, early output) is kept or skipped.
    loop {
        match tokio::time::timeout_at(deadline, reader.wait()).await {
            Err(_) => {
                return Err(format!(
                    "no answer to the command request; {}",
                    output.describe()
                ));
            }
            Ok(None | Some(ChannelMsg::Close)) => {
                return Err(format!(
                    "the channel closed before the command started; {}",
                    output.describe()
                ));
            }
            Ok(Some(ChannelMsg::Failure)) => {
                return Err("the head unit refused to run the command".into());
            }
            Ok(Some(ChannelMsg::Success)) => break,
            Ok(Some(message)) => output.record(message, max_stdout, &mut stdout),
        }
    }
    let total: usize = inputs.iter().map(|input| input.len()).sum();
    let start = link.wire.load(Ordering::Relaxed);
    let mut reported = 0usize;
    let mut ticker = tokio::time::interval(Duration::from_millis(200));
    let written = std::cell::Cell::new(0usize);
    let send = async {
        for input in inputs {
            for chunk in input.chunks(32768) {
                match tokio::time::timeout(
                    Duration::from_secs(30),
                    writer.data_bytes(chunk.to_vec()),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => return Err(format!("sending failed: {error}")),
                    Err(_) => {
                        return Err("the head unit accepted no data for 30 seconds".into());
                    }
                }
                written.set(written.get() + chunk.len());
            }
        }
        writer
            .eof()
            .await
            .map_err(|error| format!("could not end the input: {error}"))
    };
    let mut send = std::pin::pin!(send);
    let mut sending = true;
    let mut send_error = None;
    loop {
        tokio::select! {
            _ = ticker.tick(), if reported < total => {
                let on_wire = link
                    .wire
                    .load(Ordering::Relaxed)
                    .saturating_sub(start)
                    .min(written.get());
                if on_wire > reported {
                    reported = on_wire;
                    progress(on_wire);
                }
            }
            result = &mut send, if sending => {
                sending = false;
                if let Err(error) = result {
                    // Collect what the command says about it, briefly.
                    send_error = Some(error);
                    deadline = deadline.min(tokio::time::Instant::now() + Duration::from_secs(5));
                }
            }
            message = tokio::time::timeout_at(deadline, reader.wait()) => match message {
                Err(_) => {
                    let reason = send_error.unwrap_or_else(|| format!("no end after {seconds} s"));
                    return Err(format!(
                        "{reason} ({} of {total} bytes sent); {}",
                        written.get(),
                        output.describe()
                    ));
                }
                Ok(None | Some(ChannelMsg::Close)) => break,
                Ok(Some(message)) => output.record(message, max_stdout, &mut stdout),
            }
        }
    }
    // A command that exits with a failure before reading all its input refused
    // it (the launcher checks before it reads): its own output says why, and
    // the caller reports that, not a broken link.
    if written.get() < total && output.exit.map_or(true, |status| status == 0) {
        let reason = send_error.unwrap_or_else(|| "the command ended".into());
        return Err(format!(
            "{reason} after {} of {total} bytes; {}",
            written.get(),
            output.describe()
        ));
    }
    let delivered = link
        .wire
        .load(Ordering::Relaxed)
        .saturating_sub(start)
        .min(written.get());
    if delivered > reported {
        progress(delivered);
    }
    Ok(output)
}
