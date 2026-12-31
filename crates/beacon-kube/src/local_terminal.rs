//! A workspace terminal gets a writable, single-context copy. It never uses
//! the user's current-context or a file shared with the cluster's transport.
use crate::{ClusterSession, Terminal, TerminalEvent, connection::Proxy, shell_env};
use futures::{SinkExt as _, Stream};
use kube::config::Kubeconfig;
use portable_pty::CommandBuilder;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

const INVALID: &str = "Enter a program name or absolute path and check the quotes.";
const CONFIG_ERROR: &str =
    "Could not prepare the terminal kubeconfig. Reconnect the cluster and try again.";

// Each process holds a shared guard through the final removal of its private
// kubeconfig. GPUI bounds the time available for quit handlers.
static ACTIVE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

pub async fn wait_for_cleanup() {
    let _all_stopped = ACTIVE.write().await;
}

pub fn parse_command(value: &str) -> Result<Vec<String>, &'static str> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(vec![]);
    }
    if value.contains(['\0', '\n', '\r']) {
        return Err(INVALID);
    }
    #[cfg(not(windows))]
    let argv = shell_words::split(value).map_err(|_| INVALID)?;
    #[cfg(windows)]
    let argv = windows_args(value)?;
    let program = argv
        .first()
        .filter(|p| !p.trim().is_empty())
        .ok_or(INVALID)?;
    let path = Path::new(program);
    if !path.is_absolute() && path.file_name() != Some(path.as_os_str()) {
        return Err(INVALID);
    }
    Ok(argv)
}

// Windows quoting keeps backslashes literal except immediately before a
// double quote. Preserve trailing slashes and explicit empty arguments.
#[cfg(any(windows, test))]
fn windows_args(value: &str) -> Result<Vec<String>, &'static str> {
    let mut argv = vec![];
    let mut arg = String::new();
    let (mut quoted, mut started, mut slashes) = (false, false, 0usize);
    for c in value.chars() {
        if c == '\\' {
            slashes += 1;
            started = true;
            continue;
        }
        if c == '"' {
            arg.extend(std::iter::repeat_n('\\', slashes / 2));
            if slashes.is_multiple_of(2) {
                quoted = !quoted;
            } else {
                arg.push('"');
            }
            started = true;
        } else {
            arg.extend(std::iter::repeat_n('\\', slashes));
            if c.is_whitespace() && !quoted {
                if started {
                    argv.push(std::mem::take(&mut arg));
                    started = false;
                }
            } else {
                arg.push(c);
                started = true;
            }
        }
        slashes = 0;
    }
    if quoted {
        return Err(INVALID);
    }
    arg.extend(std::iter::repeat_n('\\', slashes));
    if started {
        argv.push(arg);
    }
    Ok(argv)
}

fn command(value: &str) -> Result<CommandBuilder, String> {
    let argv = parse_command(value)?;
    let path = shell_env::effective_path();
    let mut cmd = if let Some((program, args)) = argv.split_first() {
        let mut cmd = CommandBuilder::new(shell_env::resolve_program_os(program, path.as_deref()));
        cmd.args(args);
        cmd
    } else {
        #[cfg(unix)]
        {
            CommandBuilder::new_default_prog()
        }
        #[cfg(windows)]
        {
            let program = ["pwsh.exe", "powershell.exe", "cmd.exe"]
                .into_iter()
                .map(|name| shell_env::resolve_program_os(name, path.as_deref()))
                .find(|file| Path::new(file).is_absolute())
                .ok_or("Could not start the terminal program.")?;
            CommandBuilder::new(program)
        }
    };
    if let Some(path) = path {
        cmd.env("PATH", path);
    }
    cmd.cwd(std::env::home_dir().ok_or("Could not find your home directory.")?);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    Ok(cmd)
}

#[cfg(unix)]
fn private(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(windows)]
fn private(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
        },
    };
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // Protected inheritable DACL granting full access to the owner only.
    let acl: Vec<_> = "D:P(A;OICI;FA;;;OW)".encode_utf16().chain([0]).collect();
    let mut sd = std::ptr::null_mut();
    // SAFETY: the strings are NUL-terminated and LocalFree releases the
    // descriptor allocated by ConvertStringSecurityDescriptor exactly once.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            1,
            &mut sd,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let ok = SetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            sd,
        );
        let result = if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        LocalFree(sd);
        result
    }
}

struct Lease {
    _lock: File,
    directory: tempfile::TempDir,
}

impl Lease {
    fn write(root: &Path, config: &Kubeconfig) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let directory = tempfile::Builder::new()
            .prefix("session-")
            .tempdir_in(root)?;
        private(directory.path())?;
        let lock = File::create_new(directory.path().join("owner"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let mut options = File::options();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(directory.path().join("config"))?;
        serde_json::to_writer(&mut file, config)?;
        file.flush()?;
        Ok(Self {
            _lock: lock,
            directory,
        })
    }
}

/// Only reap directories carrying our lock marker. Never follow a symlink or
/// assume another instance of Beacon isn't using a session.
pub fn cleanup(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with("session-")
            || !entry.file_type().is_ok_and(|t| t.is_dir())
        {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            if !entry
                .metadata()
                .is_ok_and(|m| m.file_attributes() & 0x400 == 0)
            {
                continue;
            }
        }
        let path = entry.path();
        let marker = path.join("owner");
        if !marker.symlink_metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        if let Ok(lock) = File::options().write(true).open(marker)
            && lock.try_lock().is_ok()
        {
            let _ = fs::remove_dir_all(path);
        }
    }
}

impl ClusterSession {
    pub fn terminal_namespace(&self) -> &str {
        self.local_config
            .as_ref()
            .and_then(|c| c.contexts.first())
            .and_then(|c| c.context.as_ref())
            .and_then(|c| c.namespace.as_deref())
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
    }
}

fn prepare(
    mut config: Kubeconfig,
    server: &str,
    context: &str,
    namespace: String,
    direct: bool,
    mut cmd: CommandBuilder,
    root: &Path,
) -> Result<(CommandBuilder, Lease), String> {
    let url = url::Url::parse(server).map_err(|_| CONFIG_ERROR)?;
    let cluster = config
        .clusters
        .first()
        .and_then(|c| c.cluster.as_ref())
        .ok_or(CONFIG_ERROR)?;
    let target = cluster.server.as_deref();
    if config.current_context.as_deref() != Some(context)
        || target.and_then(|s| url::Url::parse(s).ok()).as_ref() != Some(&url)
    {
        return Err(CONFIG_ERROR.into());
    }
    // Check the active references without copying their current contents.
    // Auth plugins and token rotation must still see later file updates.
    let check_file = |path: Option<&str>, embedded: bool| -> Result<(), String> {
        if !embedded && let Some(path) = path.filter(|p| !p.is_empty()) {
            let file = Path::new(path);
            if !file.is_absolute() || !file.is_file() || File::open(file).is_err() {
                return Err(CONFIG_ERROR.into());
            }
        }
        Ok(())
    };
    check_file(
        cluster.certificate_authority.as_deref(),
        cluster.certificate_authority_data.is_some(),
    )?;
    if let Some(user) = config.auth_infos.first().and_then(|u| u.auth_info.as_ref()) {
        check_file(
            user.client_certificate.as_deref(),
            user.client_certificate_data.is_some(),
        )?;
        check_file(user.client_key.as_deref(), user.client_key_data.is_some())?;
        check_file(user.token_file.as_deref(), user.token.is_some())?;
    }
    let body = config
        .contexts
        .first_mut()
        .and_then(|c| c.context.as_mut())
        .ok_or(CONFIG_ERROR)?;
    body.namespace = Some(namespace);
    if direct {
        let host = url.host_str().ok_or(CONFIG_ERROR)?;
        let vars = ["NO_PROXY", "no_proxy"];
        let mut values = vars
            .iter()
            .filter_map(|k| cmd.get_env(k)?.to_str())
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>();
        values.push(host);
        let value = values.join(",");
        for key in vars {
            cmd.env(key, &value);
        }
    }
    let lease = Lease::write(root, &config).map_err(|_| CONFIG_ERROR)?;
    let path = lease.directory.path().join("config");
    if !path.is_absolute()
        || path.to_str().is_none()
        || !std::env::split_paths(&path).eq([path.clone()])
    {
        return Err(CONFIG_ERROR.into());
    }
    cmd.env("KUBECONFIG", path);
    Ok((cmd, lease))
}

pub(crate) fn open(
    session: &ClusterSession,
    runtime: &tokio::runtime::Handle,
    value: String,
    namespace: String,
    root: PathBuf,
) -> (Terminal, impl Stream<Item = TerminalEvent> + use<>) {
    let config = session.local_config.clone();
    let context = session.id().context_name().to_owned();
    let server = session.server().to_owned();
    let direct = matches!(session.connection_options().proxy, Proxy::Direct);
    let mut disconnected = session.disconnected.subscribe();
    let active = ACTIVE.try_read();
    crate::terminal::session(
        runtime,
        move |mut input, mut resize, mut events| async move {
            let check = disconnected.clone();
            let build = move || {
                let config = config.ok_or(CONFIG_ERROR)?;
                let active = active.map_err(|_| CONFIG_ERROR)?;
                let (command, lease) = prepare(
                    (*config).clone(),
                    &server,
                    &context,
                    namespace,
                    direct,
                    command(&value)?,
                    &root,
                )?;
                if *check.borrow() {
                    return Err(CONFIG_ERROR.to_owned());
                }
                Ok((command, (lease, active)))
            };
            let result = tokio::select! {
                biased;
                _ = disconnected.wait_for(|v| *v) => None,
                result = crate::pty::run(build, true, &mut input, &mut resize, &mut events) => Some(result),
            };
            let event = match result {
                None => TerminalEvent::Closed,
                Some(Err(error)) => TerminalEvent::Failed(error),
                Some(Ok(())) => return,
            };
            let _ = events.send(event).await;
        },
    )
}

#[cfg(test)]
mod tests;
