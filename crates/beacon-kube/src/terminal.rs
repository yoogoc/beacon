//! An interactive shell in a container.
//!
//! This is the one place Beacon opens a two-way stream: bytes go down to the
//! container's stdin, bytes come back from its stdout, and a resize channel
//! tells it how big the window is. The API server multiplexes all three over
//! one WebSocket.
//!
//! Everything about *interpreting* those bytes -- the escape sequences, the
//! grid, the colours -- belongs to the UI, because it is a rendering problem.
//! What lives here is the plumbing, which is a stream in one direction and two
//! channels in the other.

use std::{
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use futures::{Sink, SinkExt as _, Stream, channel::mpsc};
use k8s_openapi::api::core::v1::Pod;
use kube::{
    Api,
    api::{AttachParams, TerminalSize},
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// What the container wrote, and what became of the session.
#[derive(Debug)]
pub enum TerminalEvent {
    Connected,
    Output(Vec<u8>),
    /// The shell exited, which ends the session.
    Closed,
    /// Exit status of a local PTY program.
    Exited(u32),
    Failed(String),
}

/// Bounded output channel capacity so noisy commands apply backpressure to the
/// container stream instead of buffering megabytes in memory.
const EVENT_CHANNEL_CAPACITY: usize = 128;

pub(crate) struct Events {
    receiver: mpsc::Receiver<TerminalEvent>,
    task: tokio::task::JoinHandle<()>,
}

impl Stream for Events {
    type Item = TerminalEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.receiver).poll_next(cx)
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Upgrade failures happen before the remote command starts, so retrying
/// those through kubectl cannot execute the command twice. Never retry a
/// running process, an authentication failure, or a network timeout.
pub(crate) fn can_fallback(error: &kube::Error) -> bool {
    matches!(error,
        kube::Error::UpgradeConnection(kube::client::UpgradeConnectionError::ProtocolSwitch(status))
        if matches!(status.as_u16(), 400 | 403 | 404 | 405 | 426 | 501)
    )
}

/// The writing end of a session.
///
/// Cloneable and cheap: it is two channel senders, and a send never blocks the
/// thread that types.
#[derive(Clone)]
pub struct Terminal {
    input: mpsc::UnboundedSender<Vec<u8>>,
    resize: mpsc::UnboundedSender<(u16, u16)>,
}

impl Terminal {
    /// An in-memory stdin for foreground terminal interaction tests.
    #[cfg(feature = "test-support")]
    pub fn for_testing() -> (Self, mpsc::UnboundedReceiver<Vec<u8>>) {
        let (input, receiver) = mpsc::unbounded();
        let (resize, _) = mpsc::unbounded();
        (Self { input, resize }, receiver)
    }

    /// Sends keystrokes, already encoded.
    ///
    /// Encoding is the UI's job: what a key means depends on the terminal's
    /// current modes, which is state the grid owns.
    pub fn send(&self, bytes: Vec<u8>) {
        let _ = self.input.unbounded_send(bytes);
    }

    /// Tells the container how big the window is.
    ///
    /// Without this a shell wraps at eighty columns whatever the pane is, and
    /// anything full-screen draws itself in the wrong place.
    pub fn resize(&self, columns: u16, rows: u16) {
        let _ = self.resize.unbounded_send((columns, rows));
    }
}

/// The command a shell session starts with.
///
/// Tried in order, because a container may have neither: distroless images
/// have no shell at all, and `bash` is far from universal.
pub const SHELLS: [&str; 3] = ["/bin/bash", "/bin/sh", "sh"];

/// Kubernetes exec cannot set environment variables. Bootstrap them inside the
/// container, then replace the bootstrap with an explicitly interactive shell.
pub fn shell_command(shell: Option<&str>) -> Vec<String> {
    if let Some(shell) = shell {
        vec![
            shell.into(),
            "-c".into(),
            "export TERM=xterm-256color COLORTERM=truecolor; exec \"$0\" -i".into(),
            shell.into(),
        ]
    } else {
        vec!["/bin/sh".into(), "-c".into(), "export TERM=xterm-256color COLORTERM=truecolor; if command -v bash >/dev/null 2>&1; then exec bash -i; else exec /bin/sh -i; fi".into()]
    }
}

/// Opens an interactive session.
///
/// The returned stream is a channel, safe to poll from the foreground thread;
/// dropping it ends the session and closes the WebSocket.
pub fn attach(
    client: kube::Client,
    runtime: &tokio::runtime::Handle,
    context: String,
    namespace: String,
    pod: String,
    container: Option<String>,
    command: Vec<String>,
) -> (Terminal, impl Stream<Item = TerminalEvent> + use<>) {
    attach_with_transport(
        client,
        runtime,
        Target {
            context,
            namespace,
            pod,
            container,
        },
        command,
        crate::connection::Transport::default(),
    )
}

pub(crate) struct Target {
    pub context: String,
    pub namespace: String,
    pub pod: String,
    pub container: Option<String>,
}
pub(crate) fn attach_with_transport(
    client: kube::Client,
    runtime: &tokio::runtime::Handle,
    target: Target,
    command: Vec<String>,
    transport: crate::connection::Transport,
) -> (Terminal, impl Stream<Item = TerminalEvent> + use<>) {
    let Target {
        context,
        namespace,
        pod,
        container,
    } = target;
    session(
        runtime,
        move |mut input_rx, mut resize_rx, mut events_tx| async move {
            let api: Api<Pod> = Api::namespaced(client, &namespace);

            let mut params = AttachParams::interactive_tty();
            if let Some(container) = &container {
                params = params.container(container);
            }

            let mut process = match tokio::time::timeout(
                Duration::from_secs(30),
                api.exec(&pod, command.clone(), &params),
            )
            .await
            {
                Ok(Ok(process)) => process,
                Ok(Err(error)) if can_fallback(&error) => {
                    tracing::info!(%context, %namespace, %pod, %error, "WebSocket exec refused; falling back to kubectl/SPDY");
                    let target = crate::kubectl::Target {
                        context: &context,
                        namespace: &namespace,
                        pod: &pod,
                        container: container.as_deref(),
                        transport: &transport,
                    };
                    if let Err(error) = crate::kubectl::attach(
                        target,
                        &command,
                        &mut input_rx,
                        &mut resize_rx,
                        &mut events_tx,
                    )
                    .await
                    {
                        let _ = events_tx.send(TerminalEvent::Failed(error)).await;
                    }
                    return;
                }
                Ok(Err(error)) => {
                    let _ = events_tx
                        .send(TerminalEvent::Failed(crate::error::diagnose(&error)))
                        .await;
                    return;
                }
                Err(_) => {
                    let _ = events_tx.send(TerminalEvent::Failed("Timed out after 30s while connecting to the container. Check the cluster connection and try again.".into())).await;
                    return;
                }
            };

            let (Some(mut stdin), Some(mut stdout)) = (process.stdin(), process.stdout()) else {
                let _ = events_tx
                    .send(TerminalEvent::Failed(
                        "the API server did not open a terminal".to_string(),
                    ))
                    .await;
                return;
            };
            let mut sizes = process.terminal_size();
            // The exec status is the only place a shell that could not *start* is
            // reported. Without it a distroless container -- which has no shell at
            // all -- produces a pane that opens and closes with nothing said.
            let status = process.take_status();
            if events_tx.send(TerminalEvent::Connected).await.is_err() {
                return;
            }

            let mut chunk = [0u8; 8192];
            loop {
                tokio::select! {
                    read = stdout.read(&mut chunk) => match read {
                        Ok(0) => break,
                        Err(error) => {
                            let _ = events_tx.send(TerminalEvent::Failed(error.to_string())).await;
                            return;
                        }
                        Ok(read) => {
                            if events_tx
                                .send(TerminalEvent::Output(chunk[..read].to_vec()))
                                .await
                                .is_err()
                            {
                                // The pane is gone. Dropping everything here closes
                                // the WebSocket, which is what ends the shell.
                                return;
                            }
                        }
                    },
                    typed = futures::StreamExt::next(&mut input_rx) => match typed {
                        Some(bytes) => {
                            if let Err(error) = stdin.write_all(&bytes).await {
                                let _ = events_tx.send(TerminalEvent::Failed(error.to_string())).await;
                                return;
                            }
                            let _ = stdin.flush().await;
                        }
                        None => return,
                    },
                    size = futures::StreamExt::next(&mut resize_rx) => {
                        match (size, sizes.as_mut()) {
                            (Some((columns, rows)), Some(sizes)) => { let _ = send_size(sizes, columns, rows).await; }
                            (None, _) => return,
                            _ => {},
                        }
                    }
                }
            }

            let failure = match status {
                Some(status) => status.await.and_then(failure_message),
                None => None,
            };
            let transport_failure = process
                .join()
                .await
                .err()
                .map(|error| crate::error::diagnose(&error));

            let _ = events_tx
                .send(match failure.or(transport_failure) {
                    Some(failure) => TerminalEvent::Failed(failure),
                    None => TerminalEvent::Closed,
                })
                .await;
        },
    )
}

pub(crate) fn session<F: Future<Output = ()> + Send + 'static>(
    runtime: &tokio::runtime::Handle,
    run: impl FnOnce(
        mpsc::UnboundedReceiver<Vec<u8>>,
        mpsc::UnboundedReceiver<(u16, u16)>,
        mpsc::Sender<TerminalEvent>,
    ) -> F,
) -> (Terminal, Events) {
    let (input_tx, input_rx) = mpsc::unbounded::<Vec<u8>>();
    let (resize_tx, resize_rx) = mpsc::unbounded::<(u16, u16)>();
    let (events_tx, events_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);

    let task = runtime.spawn(run(input_rx, resize_rx, events_tx));
    (
        Terminal {
            input: input_tx,
            resize: resize_tx,
        },
        Events {
            receiver: events_rx,
            task,
        },
    )
}

/// The message from a failed exec, or `None` when the shell simply exited.
///
/// Keep non-zero exits visible too; otherwise a crashed debug shell looks like
/// a successful close, with its only diagnostic discarded.
fn failure_message(
    status: k8s_openapi::apimachinery::pkg::apis::meta::v1::Status,
) -> Option<String> {
    if status.status.as_deref() != Some("Failure") {
        return None;
    }
    Some(
        status
            .message
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| {
                status
                    .reason
                    .unwrap_or_else(|| "The shell ended with an error.".into())
            }),
    )
}

async fn send_size<S>(sizes: &mut S, columns: u16, rows: u16) -> Result<(), S::Error>
where
    S: Sink<TerminalSize> + Unpin,
{
    sizes
        .send(TerminalSize {
            width: columns,
            height: rows,
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn debug_shell_keeps_running_after_a_failed_command_and_exports_color_support() {
        use std::io::Write as _;
        let argv = shell_command(Some("/bin/sh"));
        let mut shell = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        shell.stdin.take().unwrap().write_all(b"false\nprintf '\\033[31m%s\\033[0m\\n' \"$TERM:$COLORTERM\"\nprintf 'still-open\\n'\nexit 0\n").unwrap();
        let output = shell.wait_with_output().unwrap();
        assert!(output.status.success());
        let output = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.contains("\x1b[31mxterm-256color:truecolor\x1b[0m"),
            "{output}"
        );
        assert!(output.contains("still-open"));
    }

    #[test]
    fn only_rejected_upgrades_can_be_retried() {
        for code in [400, 403, 404, 405, 426, 501] {
            let error = kube::Error::UpgradeConnection(
                kube::client::UpgradeConnectionError::ProtocolSwitch(code.try_into().unwrap()),
            );
            assert!(can_fallback(&error));
        }
        for code in [401, 429, 500, 503] {
            let error = kube::Error::UpgradeConnection(
                kube::client::UpgradeConnectionError::ProtocolSwitch(code.try_into().unwrap()),
            );
            assert!(!can_fallback(&error));
        }
    }

    #[tokio::test]
    async fn closing_a_pane_cancels_an_unfinished_handshake() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = kube::Config::new(
            format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap(),
        );
        let client = kube::Client::try_from(config).unwrap();
        let (terminal, events) = attach(
            client,
            &tokio::runtime::Handle::current(),
            "unused".into(),
            "default".into(),
            "test".into(),
            None,
            vec!["sh".into()],
        );
        let (_connection, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        drop(events);
        tokio::time::timeout(Duration::from_secs(2), async {
            while !terminal.input.is_closed() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("dropping the pane must abort the network task");
    }

    /// A session that nobody is reading has to end, or the WebSocket and the
    /// shell behind it live until the process does.
    #[tokio::test]
    async fn dropping_the_stream_closes_the_writing_end() {
        let (input, mut rx) = mpsc::unbounded::<Vec<u8>>();
        let (resize, _resize_rx) = mpsc::unbounded::<(u16, u16)>();
        let terminal = Terminal { input, resize };

        terminal.send(b"ls\n".to_vec());
        assert_eq!(
            futures::StreamExt::next(&mut rx).await,
            Some(b"ls\n".to_vec())
        );

        drop(rx);
        // A send after the reader is gone is a no-op rather than a panic: the
        // pane may type one more key while the session is tearing down.
        terminal.send(b"x".to_vec());
    }

    #[tokio::test]
    async fn a_resize_carries_both_dimensions() {
        let (input, _input_rx) = mpsc::unbounded::<Vec<u8>>();
        let (resize, mut rx) = mpsc::unbounded::<(u16, u16)>();
        let terminal = Terminal { input, resize };

        terminal.resize(120, 40);
        assert_eq!(futures::StreamExt::next(&mut rx).await, Some((120, 40)));
    }

    /// A container with no shell is the case this exists for: the session
    /// opens, closes immediately, and the only explanation is on the status
    /// channel.
    #[test]
    fn a_shell_that_could_not_start_is_reported() {
        use k8s_openapi::apimachinery::pkg::apis::meta::v1::Status;

        let failed = Status {
            status: Some("Failure".into()),
            reason: Some("InternalError".into()),
            message: Some("exec: \"/bin/sh\": stat /bin/sh: no such file or directory".into()),
            ..Default::default()
        };
        assert!(failure_message(failed).is_some());

        // A non-zero exit must remain visible in the terminal status bar.
        let exited = Status {
            status: Some("Failure".into()),
            reason: Some("NonZeroExitCode".into()),
            message: Some("command terminated with non-zero exit code".into()),
            ..Default::default()
        };
        assert!(
            failure_message(exited)
                .unwrap()
                .contains("non-zero exit code")
        );
    }

    /// Distroless images have no shell at all, so the list has to be tried
    /// rather than assumed.
    #[test]
    fn the_shell_list_starts_with_the_nicest_one() {
        assert_eq!(SHELLS[0], "/bin/bash");
        assert!(SHELLS.contains(&"/bin/sh"));
    }
}
