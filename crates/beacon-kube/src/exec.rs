//! Running a command in a container.
//!
//! One-shot only: a command is sent, its output is collected, and the process
//! ends. That covers the thing people actually reach for — `ls /etc`,
//! `cat a config file`, `env` — without the machinery an interactive session
//! needs, which is a VT parser, a grid, key encoding and resize plumbing.
//!
//! The interactive version is the biggest single piece of work in the project
//! and it is deliberately not here. What is here is the 90% that a read-mostly
//! client is for.

use k8s_openapi::api::core::v1::Pod;
use kube::{Api, api::AttachParams};
use tokio::io::AsyncReadExt as _;

use crate::{Error, Result};

/// How long a command is given before it is abandoned.
///
/// Without this, `cat /dev/zero` or a command waiting on stdin holds a
/// WebSocket open until the window closes.
pub(crate) const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Beyond this the pane is not showing output any more, it is showing a wall.
pub(crate) const MAX_OUTPUT: usize = 1024 * 1024;

/// What a command produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    /// Set when the command was cut short rather than finishing.
    pub note: Option<String>,
}

impl Output {
    /// Everything, in the order a terminal would have shown it -- which is not
    /// quite true of interleaved streams, but is what a pane can show.
    pub fn combined(&self) -> String {
        match (self.stdout.is_empty(), self.stderr.is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.stdout.clone(),
            (true, false) => self.stderr.clone(),
            (false, false) => format!("{}\n{}", self.stdout, self.stderr),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.stdout.is_empty() && self.stderr.is_empty()
    }
}

/// Splits a command line the way a shell would, as far as quoting goes.
///
/// Not a shell: there is no expansion, no pipes and no redirection, because
/// none of that happens here — the argv is handed to the container directly.
/// Quoting is supported because paths have spaces in them.
pub fn split(command: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;

    for character in command.chars() {
        match (quote, character) {
            (Some(open), c) if c == open => quote = None,
            (Some(_), c) => current.push(c),
            (None, c @ ('"' | '\'')) => {
                quote = Some(c);
                // `""` is an argument, even though it adds no characters.
                any = true;
            }
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() || any {
                    parts.push(std::mem::take(&mut current));
                    any = false;
                }
            }
            (None, c) => current.push(c),
        }
    }

    if !current.is_empty() || any {
        parts.push(current);
    }
    parts
}

/// Runs a command in a container and collects what it wrote.
pub async fn run(
    client: &kube::Client,
    context: &str,
    namespace: &str,
    pod: &str,
    container: Option<&str>,
    command: &[String],
) -> Result<Output> {
    run_with_transport(
        client,
        context,
        namespace,
        pod,
        container,
        command,
        &crate::connection::Transport::default(),
    )
    .await
}

pub(crate) async fn run_with_transport(
    client: &kube::Client,
    context: &str,
    namespace: &str,
    pod: &str,
    container: Option<&str>,
    command: &[String],
    transport: &crate::connection::Transport,
) -> Result<Output> {
    if command.is_empty() {
        return Err(Error::Forward {
            what: "nothing to run".to_string(),
            cause: "the command was empty".to_string(),
        });
    }

    let api: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let mut params = AttachParams::default()
        .stdin(false)
        .stdout(true)
        .stderr(true);
    if let Some(container) = container {
        params = params.container(container);
    }

    let mut process = match tokio::time::timeout(TIMEOUT, api.exec(pod, command.to_vec(), &params))
        .await
    {
        Ok(Ok(process)) => process,
        Ok(Err(error)) if crate::terminal::can_fallback(&error) => {
            tracing::info!(%context, %namespace, %pod, %error, "WebSocket exec refused; falling back to kubectl/SPDY");
            return crate::kubectl::run(
                crate::kubectl::Target {
                    context,
                    namespace,
                    pod,
                    container,
                    transport,
                },
                command,
            )
            .await;
        }
        Ok(Err(error)) => return Err(error.into()),
        Err(_) => {
            return Err(Error::Forward {
                what: "could not start command".into(),
                cause: "timed out after 30s while connecting to the container".into(),
            });
        }
    };

    let stdout = process.stdout();
    let stderr = process.stderr();
    let status = process.take_status();

    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let stop = tokio::sync::Notify::new();
    let collected = tokio::time::timeout(TIMEOUT, async {
        let (out_truncated, err_truncated) = tokio::join!(
            read_into(stdout, &mut stdout_buf, &stop),
            read_into(stderr, &mut stderr_buf, &stop),
        );
        if out_truncated || err_truncated {
            return (None, true);
        }

        // The exec status arrives on its own channel, and it is the only place
        // a command that could not *start* is reported. Without it, `ls` in a
        // distroless image looks exactly like a command that printed nothing.
        let failure = match status {
            Some(status) => status.await.and_then(failure_message),
            None => None,
        };

        (failure, false)
    })
    .await;

    let stdout_text = String::from_utf8_lossy(&stdout_buf).into_owned();
    let stderr_text = String::from_utf8_lossy(&stderr_buf).into_owned();
    let mut output = match collected {
        Ok((failure, truncated)) => {
            if truncated {
                process.abort();
            }
            Output {
                stdout: stdout_text,
                stderr: match (stderr_text.is_empty(), failure) {
                    (_, None) => stderr_text,
                    (true, Some(failure)) => failure,
                    (false, Some(failure)) => format!("{stderr_text}\n{failure}"),
                },
                note: truncated.then(|| format!("Output truncated at {} KiB.", MAX_OUTPUT / 1024)),
            }
        }
        Err(_) => {
            process.abort();
            Output {
                stdout: stdout_text,
                stderr: stderr_text,
                note: Some(format!("Stopped after {}s.", TIMEOUT.as_secs())),
            }
        }
    };

    if output.note.is_none()
        && (output.stdout.len() >= MAX_OUTPUT || output.stderr.len() >= MAX_OUTPUT)
    {
        output.note = Some(format!("Output truncated at {} KiB.", MAX_OUTPUT / 1024));
    }

    tracing::info!(%pod, %namespace, command = ?command, "ran a command");
    Ok(output)
}

/// The message from a non-zero exit, or `None` when the command succeeded.
///
/// A command that ran and exited non-zero reports `reason: NonZeroExitCode`
/// and has already written its own diagnosis to stderr, so repeating the
/// status would be noise. A command that never started has nothing else to
/// say, and that message is the whole answer.
fn failure_message(
    status: k8s_openapi::apimachinery::pkg::apis::meta::v1::Status,
) -> Option<String> {
    if status.status.as_deref() != Some("Failure") {
        return None;
    }
    if status.reason.as_deref() == Some("NonZeroExitCode") {
        return None;
    }
    status.message.filter(|message| !message.is_empty())
}

pub(crate) async fn read_into(
    stream: Option<impl tokio::io::AsyncRead + Unpin>,
    collected: &mut Vec<u8>,
    stop: &tokio::sync::Notify,
) -> bool {
    let Some(mut stream) = stream else {
        return false;
    };

    let mut chunk = [0u8; 8192];
    let mut truncated = false;

    loop {
        if collected.len() >= MAX_OUTPUT {
            truncated = true;
            stop.notify_waiters();
            break;
        }
        let read = tokio::select! {
            biased;
            _ = stop.notified() => break,
            result = stream.read(&mut chunk) => result,
        };
        match read {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                let remaining = MAX_OUTPUT - collected.len();
                let keep = count.min(remaining);
                collected.extend_from_slice(&chunk[..keep]);
                if count > remaining || collected.len() >= MAX_OUTPUT {
                    truncated = true;
                    stop.notify_waiters();
                    break;
                }
            }
        }
    }

    collected.truncate(MAX_OUTPUT);
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_splits_on_whitespace() {
        assert_eq!(split("ls -la /etc"), ["ls", "-la", "/etc"]);
        assert_eq!(split("  env  "), ["env"]);
        assert!(split("").is_empty());
        assert!(split("   ").is_empty());
    }

    /// Paths have spaces in them, so quoting has to work even though this is
    /// not a shell.
    #[test]
    fn quoting_keeps_an_argument_together() {
        assert_eq!(
            split(r#"cat "/etc/my config.yaml""#),
            ["cat", "/etc/my config.yaml"]
        );
        assert_eq!(
            split("sh -c 'echo hello world'"),
            ["sh", "-c", "echo hello world"]
        );
    }

    /// An empty string is an argument. Dropping it silently would change what
    /// the command means.
    #[test]
    fn an_empty_quoted_argument_survives() {
        assert_eq!(split(r#"sh -c "" x"#), ["sh", "-c", "", "x"]);
    }

    #[test]
    fn quotes_inside_a_word_do_not_split_it() {
        assert_eq!(split(r#"echo a"b c"d"#), ["echo", "ab cd"]);
    }

    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Status;

    fn status(state: &str, reason: Option<&str>, message: &str) -> Status {
        Status {
            status: Some(state.to_string()),
            reason: reason.map(str::to_string),
            message: Some(message.to_string()),
            ..Default::default()
        }
    }

    /// A command that could not start says so only on the status channel.
    /// Without reading it, `ls` in a distroless image looks identical to a
    /// command that ran and printed nothing.
    #[test]
    fn a_command_that_could_not_start_is_reported() {
        let failed = status(
            "Failure",
            Some("InternalError"),
            "exec: \"ls\": executable file not found in $PATH",
        );
        assert!(
            failure_message(failed)
                .expect("a message")
                .contains("executable file not found")
        );
    }

    /// A command that ran and exited non-zero has already written its own
    /// diagnosis to stderr; repeating the status on top of it is noise.
    #[test]
    fn a_non_zero_exit_is_left_to_stderr() {
        assert!(
            failure_message(status(
                "Failure",
                Some("NonZeroExitCode"),
                "command terminated with non-zero exit code"
            ))
            .is_none()
        );
    }

    #[test]
    fn a_successful_command_has_no_failure_message() {
        assert!(failure_message(status("Success", None, "")).is_none());
        assert!(failure_message(Status::default()).is_none());
    }

    #[test]
    fn output_reads_as_one_stream() {
        let only_out = Output {
            stdout: "hello".into(),
            ..Default::default()
        };
        assert_eq!(only_out.combined(), "hello");

        let both = Output {
            stdout: "hello".into(),
            stderr: "oh no".into(),
            note: None,
        };
        assert_eq!(both.combined(), "hello\noh no");

        assert!(Output::default().is_empty());
        assert_eq!(Output::default().combined(), "");
    }

    #[tokio::test]
    async fn read_into_stops_immediately_at_cap_and_notifies_sibling() {
        let infinite = tokio::io::repeat(b'x');
        let (mut writer, reader) = tokio::io::duplex(64);
        tokio::io::AsyncWriteExt::write_all(&mut writer, b"partial-stderr")
            .await
            .unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let stop = tokio::sync::Notify::new();
        let (out_truncated, err_truncated) =
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                tokio::join!(
                    read_into(Some(infinite), &mut out, &stop),
                    read_into(Some(reader), &mut err, &stop),
                )
            })
            .await
            .expect("must stop immediately when MAX_OUTPUT is reached");
        assert!(out_truncated);
        assert!(!err_truncated);
        assert_eq!(out.len(), MAX_OUTPUT);
        assert_eq!(err, b"partial-stderr");
    }
}
