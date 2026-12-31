//! Compatibility transport for clusters that accept SPDY exec but reject
//! WebSocket exec. A local PTY is required: with pipes, kubectl disables TTY
//! allocation, so interactive input and terminal resizing stop working.

use futures::channel::mpsc;
use portable_pty::CommandBuilder;

use crate::terminal::TerminalEvent;

/// Keep the exact context of the GUI session; never rely on current-context.
fn command(
    context: &str,
    namespace: &str,
    pod: &str,
    container: Option<&str>,
    argv: &[String],
    transport: &crate::connection::Transport,
) -> CommandBuilder {
    let merged_path = crate::shell_env::merged_path();
    let program = crate::shell_env::resolve_program("kubectl", merged_path.as_deref());
    let mut command = CommandBuilder::new(program);
    if let Some(path) = &merged_path {
        command.env("PATH", path);
    }
    command.args([
        "--context",
        context,
        "--namespace",
        namespace,
        "--request-timeout=30s",
        "exec",
        "-i",
        "-t",
        pod,
    ]);
    if let Some(container) = container {
        command.args(["--container", container]);
    }
    if let Some(config) = &transport.config {
        command.arg("--kubeconfig");
        command.arg(config.path());
    }
    for (name, value) in transport.environment() {
        command.env(name, value);
    }
    command.arg("--");
    command.args(argv);
    command.env("TERM", "xterm-256color");
    // The native attempt already failed before starting a command. Going
    // straight to SPDY avoids repeating the rejected WebSocket handshake.
    command.env("KUBECTL_REMOTE_COMMAND_WEBSOCKETS", "false");
    command
}

pub(crate) struct Target<'a> {
    pub context: &'a str,
    pub namespace: &'a str,
    pub pod: &'a str,
    pub container: Option<&'a str>,
    pub transport: &'a crate::connection::Transport,
}

pub(crate) async fn run(target: Target<'_>, argv: &[String]) -> crate::Result<crate::exec::Output> {
    use crate::exec::{MAX_OUTPUT, Output, TIMEOUT, read_into};
    use std::process::Stdio;
    let failure = |error: std::io::Error| crate::Error::Forward {
        what: "kubectl exec failed".into(),
        cause: error.to_string(),
    };
    let merged_path = crate::shell_env::merged_path();
    let program = crate::shell_env::resolve_program("kubectl", merged_path.as_deref());
    let mut command = tokio::process::Command::new(program);
    if let Some(path) = &merged_path {
        command.env("PATH", path);
    }
    command.args([
        "--context",
        target.context,
        "--namespace",
        target.namespace,
        "--request-timeout=30s",
        "exec",
        target.pod,
    ]);
    if let Some(container) = target.container {
        command.args(["--container", container]);
    }
    if let Some(config) = &target.transport.config {
        command.arg("--kubeconfig").arg(config.path());
    }
    command
        .arg("--")
        .args(argv)
        .env("KUBECTL_REMOTE_COMMAND_WEBSOCKETS", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (name, value) in target.transport.environment() {
        command.env(name, value);
    }
    let mut child = command.spawn().map_err(failure)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let stop = tokio::sync::Notify::new();
    let collected = tokio::time::timeout(TIMEOUT, async {
        let (out_truncated, err_truncated) = tokio::join!(
            read_into(stdout, &mut stdout_buf, &stop),
            read_into(stderr, &mut stderr_buf, &stop),
        );
        if out_truncated || err_truncated {
            let _ = child.kill().await;
            return Ok::<_, std::io::Error>((None, true));
        }
        let status = child.wait().await?;
        Ok((Some(status), false))
    })
    .await;
    let stdout = String::from_utf8_lossy(&stdout_buf).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_buf).into_owned();
    match collected {
        Ok(result) => {
            let (status, truncated) = result.map_err(failure)?;
            let note = if truncated || stdout.len() >= MAX_OUTPUT || stderr.len() >= MAX_OUTPUT {
                Some(format!("Output truncated at {} KiB.", MAX_OUTPUT / 1024))
            } else if status.is_some_and(|status| !status.success()) && stderr.is_empty() {
                status.map(|status| format!("kubectl exited with {status}"))
            } else {
                None
            };
            Ok(Output {
                stdout,
                stderr,
                note,
            })
        }
        Err(_) => {
            let _ = child.kill().await;
            Ok(Output {
                stdout,
                stderr,
                note: Some(format!("Stopped after {}s.", TIMEOUT.as_secs())),
            })
        }
    }
}

pub(crate) async fn attach(
    target: Target<'_>,
    argv: &[String],
    input: &mut mpsc::UnboundedReceiver<Vec<u8>>,
    resize: &mut mpsc::UnboundedReceiver<(u16, u16)>,
    events: &mut mpsc::Sender<TerminalEvent>,
) -> Result<(), String> {
    let command = command(
        target.context,
        target.namespace,
        target.pod,
        target.container,
        argv,
        target.transport,
    );
    crate::pty::run(move || Ok((command, ())), false, input, resize, events).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_pins_the_target_and_preserves_command_arguments() {
        let command = command(
            "web-dev-cluster",
            "team-a",
            "pod-a",
            Some("app"),
            &[
                "sh".into(),
                "-c".into(),
                "printf '$HOME; hello world'".into(),
            ],
            &crate::connection::Transport::default(),
        );
        let args: Vec<_> = command
            .get_argv()
            .iter()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "kubectl",
                "--context",
                "web-dev-cluster",
                "--namespace",
                "team-a",
                "--request-timeout=30s",
                "exec",
                "-i",
                "-t",
                "pod-a",
                "--container",
                "app",
                "--",
                "sh",
                "-c",
                "printf '$HOME; hello world'"
            ]
        );
    }
}
