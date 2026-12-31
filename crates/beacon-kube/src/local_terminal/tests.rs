use super::*;
use crate::sources::export::select;

#[test]
fn quoted_arguments_keep_spaces_and_empty_values() {
    assert!(parse_command("").unwrap().is_empty());
    assert!(parse_command("\"unfinished").is_err());
    assert!(parse_command("\"\" -l").is_err());
    assert!(parse_command("../shell").is_err());
    #[cfg(unix)]
    assert_eq!(
        parse_command("'/Applications/My Shell' -l '' '$HOME'").unwrap(),
        ["/Applications/My Shell", "-l", "", "$HOME"]
    );
    assert_eq!(
        windows_args(r#""C:\Program Files\PowerShell\7\pwsh.exe" "" C:\dev\shell"#).unwrap(),
        [
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            "",
            r"C:\dev\shell"
        ]
    );
    assert!(windows_args("\"unfinished").is_err());
}

fn snapshot() -> Kubeconfig {
    Kubeconfig::from_yaml(
        r#"
apiVersion: v1
kind: Config
current-context: elsewhere
contexts:
- name: elsewhere
  context: {cluster: elsewhere}
- name: demo
  context: {cluster: selected, user: plugin, namespace: old}
clusters:
- name: elsewhere
  cluster: {server: 'https://elsewhere.invalid'}
- name: selected
  cluster: {server: 'https://selected.invalid', proxy-url: 'http://proxy.invalid:8080'}
users:
- name: plugin
  user: {tokenFile: /fixture/rotating-token}
- name: unrelated
  user: {token: never-copy}
"#,
    )
    .unwrap()
}

#[test]
fn writable_contexts_are_isolated_even_with_rotating_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("rotating-token");
    fs::write(&token, "do-not-inline").unwrap();
    let mut original = snapshot();
    original.auth_infos[0]
        .auth_info
        .as_mut()
        .unwrap()
        .token_file = Some(token.to_str().unwrap().into());
    let selected = select(&original, "demo").unwrap();
    let open = |namespace: &str| {
        let cmd = CommandBuilder::new("unused");
        let (cmd, lease) = prepare(
            selected.clone(),
            "https://selected.invalid/",
            "demo",
            namespace.into(),
            false,
            cmd,
            dir.path(),
        )
        .unwrap();
        let path = PathBuf::from(cmd.get_env("KUBECONFIG").unwrap());
        (path, lease)
    };
    let (a, lease_a) = open("team-a");
    let (b, lease_b) = open("team-b");
    assert_ne!(a, b);
    let body = fs::read_to_string(&a).unwrap();
    assert!(!body.contains("never-copy"));
    assert!(!body.contains("do-not-inline"));
    let config: Kubeconfig = serde_json::from_str(&body).unwrap();
    assert_eq!(config.current_context.as_deref(), Some("demo"));
    assert_eq!(config.clusters.len(), 1);
    assert_eq!(config.contexts.len(), 1);
    assert_eq!(config.auth_infos.len(), 1);
    assert_eq!(
        config.auth_infos[0]
            .auth_info
            .as_ref()
            .unwrap()
            .token_file
            .as_deref(),
        token.to_str()
    );
    assert_eq!(
        config.clusters[0]
            .cluster
            .as_ref()
            .unwrap()
            .proxy_url
            .as_deref(),
        Some("http://proxy.invalid:8080")
    );
    assert!(body.contains("team-a"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&a).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(a.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    fs::write(&a, "changed by kubectl").unwrap();
    cleanup(dir.path());
    assert!(a.exists());
    assert!(fs::read_to_string(&b).unwrap().contains("team-b"));
    assert_eq!(original.current_context.as_deref(), Some("elsewhere"));
    drop(lease_a);
    assert!(!a.exists());
    assert!(b.exists());
    let Lease { _lock, directory } = lease_b;
    let _ = directory.keep();
    drop(_lock);
    cleanup(dir.path());
    assert!(!b.exists());
    fs::remove_file(&token).unwrap();
    assert!(
        prepare(
            selected,
            "https://selected.invalid",
            "demo",
            "default".into(),
            false,
            CommandBuilder::new("unused"),
            dir.path()
        )
        .is_err()
    );
}

#[test]
fn direct_mode_bypasses_only_the_selected_host_and_mismatches_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let config = select(&snapshot(), "elsewhere").unwrap();
    let mut cmd = CommandBuilder::new("unused");
    cmd.env("NO_PROXY", "first.invalid");
    cmd.env("no_proxy", "second.invalid");
    let (cmd, _lease) = prepare(
        config.clone(),
        "https://elsewhere.invalid",
        "elsewhere",
        "default".into(),
        true,
        cmd,
        dir.path(),
    )
    .unwrap();
    #[cfg(unix)]
    assert_eq!(
        cmd.get_env("NO_PROXY").unwrap(),
        "first.invalid,second.invalid,elsewhere.invalid"
    );
    assert!(
        cmd.get_env("no_proxy")
            .unwrap()
            .to_string_lossy()
            .contains("elsewhere.invalid")
    );
    assert!(
        prepare(
            config.clone(),
            "https://other.invalid",
            "elsewhere",
            "default".into(),
            false,
            cmd.clone(),
            dir.path()
        )
        .is_err()
    );
    assert!(
        prepare(
            config,
            "https://elsewhere.invalid",
            "missing",
            "default".into(),
            false,
            cmd,
            dir.path()
        )
        .is_err()
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn local_program_starts_without_output_and_receives_input_resize_and_own_config() {
    use futures::StreamExt as _;
    let dir = tempfile::tempdir().unwrap();
    let session = ClusterSession::for_testing(
        crate::ClusterId::from_source("folder", 7, "demo"),
        "https://example.invalid".into(),
        vec![],
    );
    let command =
        r#"/bin/sh -c 'read word; echo "GOT:$word"; stty size; cat "$KUBECONFIG"; exit 17'"#;
    let (terminal, mut events) =
        session.local_terminal(command.into(), "payments".into(), dir.path().into());
    let mut output = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        assert!(matches!(
            events.next().await,
            Some(TerminalEvent::Connected)
        ));
        terminal.resize(113, 36);
        // Readiness must not require a prompt or an initial byte.
        terminal.send("你好\r".as_bytes().to_vec());
        loop {
            match events.next().await {
                Some(TerminalEvent::Output(bytes)) => output.extend(bytes),
                Some(TerminalEvent::Exited(17)) => break,
                other => panic!("{other:?}"),
            }
        }
    })
    .await
    .unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("GOT:你好"), "{output}");
    assert!(output.contains("36 113"), "{output}");
    assert!(output.contains("payments"));
    assert!(output.contains("demo"));
    assert!(!output.contains("beacon-source/"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn raw_keys_and_the_last_bytes_of_large_output_reach_the_terminal() {
    use futures::StreamExt as _;
    let dir = tempfile::tempdir().unwrap();
    let session = ClusterSession::for_testing(
        crate::ClusterId::new("demo"),
        "https://example.invalid".into(),
        vec![],
    );
    let (terminal, mut events) = session.local_terminal(
        r#"/bin/sh -c 'stty raw -echo; printf READY; dd bs=1 count=3 2>/dev/null; dd if=/dev/zero bs=8192 count=384 2>/dev/null; printf END'"#.into(),
        "default".into(),
        dir.path().into(),
    );
    let mut output = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        assert!(matches!(
            events.next().await,
            Some(TerminalEvent::Connected)
        ));
        loop {
            match events.next().await {
                Some(TerminalEvent::Output(bytes)) => {
                    output.extend_from_slice(&bytes);
                    if output == b"READY" {
                        terminal.send(vec![3, 27, 9]); // Ctrl-C, Esc, Tab
                        // Give the child time to fill both bounded channels.
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                }
                Some(TerminalEvent::Exited(0)) => break,
                _ => panic!("unexpected end of raw PTY session"),
            }
        }
    })
    .await
    .unwrap();
    assert!(output.starts_with(b"READY\x03\x1b\t"));
    assert!(output.ends_with(b"END"));
    assert_eq!(output.len(), 8 + 8192 * 384 + 3);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn disconnect_reaps_an_uncooperative_program_and_prevents_relaunch() {
    use futures::StreamExt as _;
    let dir = tempfile::tempdir().unwrap();
    let session = ClusterSession::for_testing(
        crate::ClusterId::new("demo"),
        "https://example.invalid".into(),
        vec![],
    );
    let start = || {
        session.local_terminal(
            r#"/bin/sh -c 'trap "" HUP; echo ready; exec sleep 25'"#.into(),
            "default".into(),
            dir.path().into(),
        )
    };
    let (_terminal, mut events) = start();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        assert!(matches!(
            events.next().await,
            Some(TerminalEvent::Connected)
        ));
        assert!(matches!(
            events.next().await,
            Some(TerminalEvent::Output(_))
        ));
        session.disconnect();
        assert!(matches!(events.next().await, Some(TerminalEvent::Closed)));
        let (_, mut next) = start();
        assert!(matches!(next.next().await, Some(TerminalEvent::Closed)));
        while fs::read_dir(dir.path()).unwrap().count() > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
