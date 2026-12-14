//! Recovering the user's real `PATH`.
//!
//! When Beacon is launched from Finder, GNOME or a `.desktop` entry, its `PATH`
//! is the bare system default -- it does not contain `/opt/homebrew/bin`,
//! `~/.local/bin`, `~/.asdf/shims` or anything else a login shell sets up.
//! kubeconfig `exec` credential plugins (`aws`, `gke-gcloud-auth-plugin`,
//! `kubelogin`) then fail with a "no such file or directory" that points at
//! nothing the user recognises.
//!
//! So we ask the user's shell what `PATH` should be, exactly like Zed and
//! VS Code do, and merge it into our own environment before any connection is
//! attempted.
//!
//! The shell has to be started **interactive as well as login**, which is not
//! obvious and is easy to get wrong in a way that tests clean. `zsh -lc` reads
//! `.zshenv`, `.zprofile` and `.zlogin` but *not* `.zshrc`, and `.zshrc` is
//! where `brew shellenv`, mise, asdf, nvm, pnpm and krew usually end up. Worse,
//! probing `zsh -lc` from a terminal looks perfectly healthy: the terminal's
//! own interactive shell already had those entries and the child simply
//! inherits them. The gap only appears from Finder, where there is nothing to
//! inherit -- which is the one case this module exists for.
//!
//! Being interactive means the rc files may print things, so the answer is
//! delimited by a marker and everything around it is thrown away.

use std::{
    ffi::{OsStr, OsString},
    io::Read as _,
    path::Path,
    process::{Command, Stdio},
    sync::{OnceLock, mpsc},
    time::{Duration, Instant},
};

use tokio::sync::watch;

/// How long we are willing to wait for one shell. A pathological profile
/// (a network call in `.zshrc`) must not hold up the whole application.
///
/// Five rather than three because an interactive shell does more: this machine
/// takes ~0.5s, but a profile with nvm or conda in it is routinely seconds.
/// The budget is per attempt, and there are at most two.
const SHELL_TIMEOUT: Duration = Duration::from_secs(5);

/// Wraps the answer so that whatever an rc file printed can be discarded.
const MARKER: &str = "__beacon_path_7f3a__";

/// Background probe result: `None` while still probing, `Some(merged)` once
/// finished (`Some(Some(path))` when the shell added entries).
static PROBE: OnceLock<watch::Receiver<Option<Option<String>>>> = OnceLock::new();

/// Starts probing the user's login shell `PATH` on a background thread so
/// application startup never blocks waiting on `.zshrc` / nvm / conda.
///
/// Call once after logging is initialized. The resolved `PATH` is awaited by
/// [`path`] before cluster authentication and passed explicitly to credential
/// plugins and helper subprocesses without mutating the process environment.
pub fn start_background_login_shell_path() {
    if cfg!(windows) {
        // Windows processes inherit the full user PATH from the registry
        // regardless of how they are launched.
        return;
    }

    let (tx, rx) = watch::channel(None);
    if PROBE.set(rx).is_err() {
        return;
    }

    let spawn = std::thread::Builder::new()
        .name("beacon-shell-path".into())
        .spawn(move || {
            let current = std::env::var("PATH").unwrap_or_default();
            let merged =
                query_login_shell_path().and_then(|shell_path| merge_paths(&shell_path, &current));
            if let Some(path) = &merged {
                tracing::debug!(path = %path, "resolved login shell PATH in background");
            }
            let _ = tx.send(Some(merged));
        });

    if let Err(err) = spawn {
        tracing::warn!(%err, "could not start background login shell PATH probe");
    }
}

/// Returns the resolved `PATH`, awaiting the background login-shell probe if
/// one was started and is still running.
pub async fn path() -> Option<String> {
    if let Some(rx) = PROBE.get() {
        let mut rx = rx.clone();
        let _ = rx.wait_for(Option::is_some).await;
        if let Some(Some(merged)) = rx.borrow().as_ref() {
            return Some(merged.clone());
        }
    }
    std::env::var("PATH").ok()
}

/// Returns the merged login-shell `PATH` only if the background probe finished
/// and discovered entries beyond the inherited process `PATH`.
pub fn merged_path() -> Option<String> {
    PROBE
        .get()
        .and_then(|rx| rx.borrow().as_ref().and_then(Clone::clone))
}

/// Non-blocking effective `PATH`: returns the resolved login-shell `PATH` when
/// available, otherwise the inherited process `PATH`.
pub fn effective_path() -> Option<String> {
    merged_path().or_else(|| std::env::var("PATH").ok())
}

/// Resolves a bare executable name against `path` so subprocesses find tools
/// installed in login-shell directories even without mutating global `PATH`.
pub fn resolve_program(program: &str, path: Option<&str>) -> String {
    resolve_program_os(program, path)
        .to_string_lossy()
        .into_owned()
}

/// Like [`resolve_program`], preserving arbitrary OS path encodings for direct
/// `Command::new` callers.
pub fn resolve_program_os(program: impl AsRef<OsStr>, path: Option<&str>) -> OsString {
    let program = program.as_ref();
    let program_path = Path::new(program);
    if program.is_empty() || program_path.components().count() != 1 {
        return program.to_os_string();
    }
    let Some(path) = path else {
        return program.to_os_string();
    };
    for directory in std::env::split_paths(path) {
        let candidate = directory.join(program_path);
        if is_executable(&candidate) {
            return candidate.into_os_string();
        }
    }
    program.to_os_string()
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Asks `$SHELL` what `PATH` is.
///
/// Interactive *and* login first, for the reason in the module comment. The
/// login-only attempt is the fallback, and it is worth having twice over: a
/// shell that rejects `-i` without a terminal fails immediately and costs
/// nothing, and a `.zshrc` slow enough to time out is a file the fallback does
/// not read at all -- so the second attempt tends to succeed exactly when the
/// first one could not.
fn query_login_shell_path() -> Option<String> {
    let shell = std::env::var("SHELL").ok()?;
    if shell.is_empty() {
        return None;
    }

    ask(&shell, &["-i", "-l", "-c"]).or_else(|| ask(&shell, &["-l", "-c"]))
}

/// Runs one shell with the given flags and reads the marked answer out of it.
///
/// The flags are passed separately rather than clustered as `-ilc`: bash and
/// zsh accept either, fish only accepts them apart.
fn ask(shell: &str, flags: &[&str]) -> Option<String> {
    let script = format!("printf '%s%s%s' '{MARKER}' \"$PATH\" '{MARKER}'");

    let mut child = match Command::new(shell)
        .args(flags)
        .arg(&script)
        // Without this an rc file that reads from stdin waits forever --
        // the timeout would cover it, but only by spending the whole budget.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            tracing::warn!(?flags, %err, "could not run the shell");
            return None;
        }
    };

    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = tx.send(bytes);
    });

    let deadline = Instant::now() + SHELL_TIMEOUT;
    let exited = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    tracing::warn!(?flags, timeout = ?SHELL_TIMEOUT, "the shell did not answer in time");
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                tracing::warn!(?flags, %err, "could not wait for the shell");
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };

    if !exited {
        return None;
    }

    // The status is deliberately not checked. An interactive shell can
    // exit non-zero for reasons that have nothing to do with us -- the
    // last command in an rc file, a `compinit` complaint -- and if the
    // markers are there, the answer between them is still the answer.
    let bytes = rx.recv_timeout(Duration::from_millis(200)).ok()?;
    extract(&String::from_utf8_lossy(&bytes))
}

/// Pulls the answer out from between the two markers.
///
/// An interactive shell's rc files may print anything at all around it -- a
/// banner, an update notice, a fortune -- so the payload is delimited rather
/// than assumed to be the whole of stdout.
fn extract(stdout: &str) -> Option<String> {
    let (_, rest) = stdout.split_once(MARKER)?;
    let (path, _) = rest.split_once(MARKER)?;
    let path = path.trim();
    (!path.is_empty()).then(|| path.to_string())
}

/// Puts the login shell's entries first, then appends anything the current
/// environment has that the shell did not mention.
///
/// Keeping the extras matters when Beacon *was* started from a terminal that
/// had a project-specific PATH -- we must not throw that away.
///
/// Returns `None` when the merge would be a no-op.
fn merge_paths(shell_path: &str, current: &str) -> Option<String> {
    let mut merged: Vec<&str> = shell_path.split(':').filter(|e| !e.is_empty()).collect();
    let mut added_anything = false;

    for entry in current.split(':').filter(|e| !e.is_empty()) {
        if !merged.contains(&entry) {
            merged.push(entry);
            added_anything = true;
        }
    }

    let result = merged.join(":");
    // No-op if we neither gained shell entries nor kept extras.
    if result == current && !added_anything {
        return None;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::{MARKER, extract, merge_paths};

    #[test]
    fn the_answer_survives_a_chatty_rc_file() {
        let stdout = format!("Welcome!\nnode: v22\n{MARKER}/opt/homebrew/bin:/usr/bin{MARKER}");
        assert_eq!(extract(&stdout).unwrap(), "/opt/homebrew/bin:/usr/bin");
    }

    #[test]
    fn output_without_markers_is_not_a_path() {
        // A shell that died before running the script prints its own error,
        // and taking that as PATH would be worse than keeping what we have.
        assert!(extract("zsh: can't find terminal definition").is_none());
    }

    #[test]
    fn a_half_written_answer_is_refused() {
        assert!(extract(&format!("{MARKER}/opt/homebrew/bin")).is_none());
    }

    #[test]
    fn an_empty_path_is_not_an_answer() {
        assert!(extract(&format!("{MARKER}{MARKER}")).is_none());
    }

    #[test]
    fn shell_entries_come_first() {
        let merged = merge_paths("/opt/homebrew/bin:/usr/bin", "/usr/bin:/bin").unwrap();
        assert_eq!(merged, "/opt/homebrew/bin:/usr/bin:/bin");
    }

    #[test]
    fn keeps_entries_the_shell_did_not_report() {
        let merged = merge_paths("/usr/bin", "/usr/bin:/my/project/bin").unwrap();
        assert_eq!(merged, "/usr/bin:/my/project/bin");
    }

    #[test]
    fn does_not_duplicate_entries() {
        let merged = merge_paths("/usr/bin:/bin", "/bin:/usr/bin").unwrap();
        assert_eq!(merged, "/usr/bin:/bin");
    }

    #[test]
    fn identical_paths_are_a_noop() {
        assert!(merge_paths("/usr/bin:/bin", "/usr/bin:/bin").is_none());
    }

    #[test]
    fn ignores_empty_segments() {
        let merged = merge_paths("/usr/bin::", ":/bin:").unwrap();
        assert_eq!(merged, "/usr/bin:/bin");
    }

    #[test]
    fn resolves_bare_executable_from_path_and_keeps_explicit_paths() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("demo-tool");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let search = dir.path().to_string_lossy().into_owned();
        assert_eq!(
            super::resolve_program("demo-tool", Some(&search)),
            tool.to_string_lossy()
        );
        assert_eq!(
            super::resolve_program("/abs/demo-tool", Some(&search)),
            "/abs/demo-tool"
        );
        assert_eq!(
            super::resolve_program("missing-tool", Some(&search)),
            "missing-tool"
        );
    }
}
