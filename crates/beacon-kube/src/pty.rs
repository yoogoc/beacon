//! Local pseudo-terminal shared by kubectl exec and local workspace tabs.
use crate::terminal::TerminalEvent;
use futures::{SinkExt as _, StreamExt as _, channel::mpsc};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    time::Duration,
};

enum Input {
    Bytes(Vec<u8>),
    Resize(u16, u16),
}

enum Event {
    Output(Vec<u8>),
    Finished(Result<portable_pty::ExitStatus, String>),
    Failed(String),
}

const EVENT_CHANNEL_CAPACITY: usize = 128;

struct Process {
    _cancel: std::sync::mpsc::Sender<()>,
    input: tokio::sync::mpsc::UnboundedSender<Input>,
    events: mpsc::Receiver<Event>,
}

fn spawn(
    command: CommandBuilder,
    local: bool,
    runtime: &tokio::runtime::Handle,
    lease: impl Send + 'static,
) -> Result<Process, String> {
    let pair = native_pty_system()
        .openpty(PtySize {
            cols: 100,
            rows: 28,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|error| format!("Could not open a local terminal: {error}"))?;
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| error.to_string())?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|error| error.to_string())?;
    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(|error| {
            if local {
                "Could not start the terminal program.".to_owned()
            } else {
                format!("WebSocket exec was refused and kubectl could not start: {error}. Install kubectl or make it available on Beacon's PATH.")
            }
        })?;
    drop(pair.slave);
    let group = match Group::new(&*child, &*pair.master) {
        Ok(group) => group,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.to_string());
        }
    };
    let (cancel, cancelled) = std::sync::mpsc::channel();

    let (events_tx, events) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
    let mut output_tx = events_tx.clone();
    let (drained_tx, drained_rx) = std::sync::mpsc::channel();
    #[cfg(unix)]
    let poll_fd = group.master.clone();
    runtime.spawn_blocking(move || {
        let mut chunk = [0; 8192];
        loop {
            // A detached descendant may keep the slave open after the
            // foreground job exits. Don't block runtime shutdown on it.
            #[cfg(unix)]
            if !wait_readable(&poll_fd, &output_tx) {
                break;
            }
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    if futures::executor::block_on(
                        output_tx.send(Event::Output(chunk[..count].to_vec())),
                    )
                    .is_err()
                    {
                        break;
                    }
                }
                // Unix PTYs may signal EOF with EIO when the slave closes.
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    tracing::debug!(%error, "PTY reader closed");
                    break;
                }
            }
        }
        let _ = drained_tx.send(());
    });

    let mut exit_tx = events_tx.clone();
    runtime.spawn_blocking(move || {
        // This is the sole reaper. A PID cannot be reused between the
        // cancellation check and signalling the foreground job.
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Err(error) => break Err(error.to_string()),
                Ok(None) => {}
            }
            if cancelled.recv_timeout(Duration::from_millis(100))
                != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                group.stop();
                let _ = child.wait();
                return;
            }
        };
        drop(group);
        drop(lease);
        // Preserve the final error/output before delivering Finished.
        let _ = drained_rx.recv_timeout(Duration::from_secs(2));
        let _ = futures::executor::block_on(exit_tx.send(Event::Finished(status)));
    });

    let (input, input_rx) = tokio::sync::mpsc::unbounded_channel();
    runtime.spawn_blocking(move || write_input(pair.master, writer, input_rx, events_tx));
    Ok(Process {
        _cancel: cancel,
        input,
        events,
    })
}

fn write_input(
    master: Box<dyn MasterPty + Send>,
    mut writer: Box<dyn Write + Send>,
    mut input: tokio::sync::mpsc::UnboundedReceiver<Input>,
    mut events: mpsc::Sender<Event>,
) {
    while let Some(input) = input.blocking_recv() {
        let result = match input {
            Input::Bytes(bytes) => writer
                .write_all(&bytes)
                .and_then(|_| writer.flush())
                .map_err(|error| error.to_string()),
            Input::Resize(cols, rows) => master
                .resize(PtySize {
                    cols,
                    rows,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|error| error.to_string()),
        };
        if let Err(error) = result {
            let _ = futures::executor::block_on(events.send(Event::Failed(error)));
            break;
        }
    }
}

pub(crate) async fn run<L: Send + 'static>(
    prepare: impl FnOnce() -> Result<(CommandBuilder, L), String> + Send + 'static,
    local: bool,
    input: &mut mpsc::UnboundedReceiver<Vec<u8>>,
    resize: &mut mpsc::UnboundedReceiver<(u16, u16)>,
    events: &mut mpsc::Sender<TerminalEvent>,
) -> Result<(), String> {
    let runtime = tokio::runtime::Handle::current();
    let (guard, closing) = std::sync::mpsc::channel::<()>();
    let mut process = tokio::task::spawn_blocking(move || {
        let (command, lease) = prepare()?;
        if closing.try_recv() == Err(std::sync::mpsc::TryRecvError::Disconnected) {
            return Err("Terminal closed.".into());
        }
        spawn(command, local, &runtime, lease)
    })
    .await
    .map_err(|_| "Terminal startup failed.".to_owned())??;
    drop(guard);
    if local && events.send(TerminalEvent::Connected).await.is_err() {
        return Ok(());
    }
    let startup_timeout = tokio::time::sleep(std::time::Duration::from_secs(40));
    tokio::pin!(startup_timeout);
    let mut connected = local;
    loop {
        tokio::select! {
            biased;
            size = resize.next() => match size {
                Some((cols, rows)) => { let _ = process.input.send(Input::Resize(cols, rows)); }
                None => return Ok(()),
            },
            bytes = input.next() => match bytes {
                Some(bytes) => { let _ = process.input.send(Input::Bytes(bytes)); }
                None => return Ok(()),
            },
            _ = &mut startup_timeout, if !connected => {
                return Err("kubectl produced no output within 40s. Check the cluster connection and try again.".into());
            }
            event = process.events.next() => match event {
                Some(Event::Output(bytes)) => {
                    if !connected {
                        connected = true;
                        let _ = events.send(TerminalEvent::Connected).await;
                    }
                    if events.send(TerminalEvent::Output(bytes)).await.is_err() { return Ok(()); }
                }
                Some(Event::Finished(Ok(status))) if local => {
                    let _ = events.send(TerminalEvent::Exited(status.exit_code())).await;
                    return Ok(());
                }
                Some(Event::Finished(Ok(status))) if status.success() => {
                    let _ = events.send(TerminalEvent::Closed).await;
                    return Ok(());
                }
                Some(Event::Finished(Ok(status))) => {
                    return Err(format!("kubectl exited with status {}. See the terminal output for details; this container may not include the requested shell or command.", status.exit_code()));
                }
                Some(Event::Finished(Err(error)) | Event::Failed(error)) => return Err(error),
                None => return Err("The terminal closed unexpectedly.".into()),
            },
        }
    }
}

#[cfg(unix)]
fn wait_readable(fd: &std::os::fd::OwnedFd, output: &mpsc::Sender<Event>) -> bool {
    use std::os::fd::AsRawFd;
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while !output.is_closed() {
        // SAFETY: one valid pollfd, backed by our own live descriptor.
        match unsafe { libc::poll(&mut poll, 1, 500) } {
            0 => continue,
            -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {
                continue;
            }
            -1 => return false,
            _ => return true,
        }
    }
    false
}

#[cfg(unix)]
struct Group {
    leader: libc::pid_t,
    master: std::sync::Arc<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
impl Group {
    fn new(child: &dyn portable_pty::Child, master: &dyn MasterPty) -> std::io::Result<Self> {
        use std::os::fd::BorrowedFd;
        let leader = child
            .process_id()
            .filter(|id| *id > 1)
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let fd = master.as_raw_fd().ok_or(std::io::ErrorKind::InvalidInput)?;
        // SAFETY: the master outlives this borrow. Own a separate descriptor
        // so cancellation can query the foreground group even during a write.
        let master = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?;
        Ok(Self {
            leader: leader as _,
            master: std::sync::Arc::new(master),
        })
    }

    fn stop(&self) {
        use std::os::fd::AsRawFd;
        // SAFETY: portable-pty calls setsid in the child. The session leader
        // hasn't been reaped, and only its foreground job and group are signalled.
        unsafe {
            let job = libc::tcgetpgrp(self.master.as_raw_fd());
            let signal = |sig| {
                if job > 1 && job != self.leader && libc::getsid(job) == self.leader {
                    libc::killpg(job, sig);
                }
                libc::killpg(self.leader, sig);
            };
            signal(libc::SIGHUP);
            std::thread::sleep(Duration::from_millis(100));
            signal(libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
struct Group(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl Group {
    fn new(child: &dyn portable_pty::Child, _: &dyn MasterPty) -> std::io::Result<Self> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::System::JobObjects::*;
        let process = child
            .as_raw_handle()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        // SAFETY: the process handle is borrowed from the live child. The job
        // handle is newly allocated and owned exclusively by this guard.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let owned = std::os::windows::io::OwnedHandle::from_raw_handle(job);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            ) == 0
                || AssignProcessToJobObject(job, process) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self(owned))
        }
    }

    fn stop(&self) {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: self owns the live job handle for the duration of the call.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0.as_raw_handle(), 1);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[tokio::test(flavor = "multi_thread")]
    async fn pty_forwards_input_resize_and_final_output() {
        let mut command = CommandBuilder::new("/bin/sh");
        command.args([
            "-c",
            "printf 'READY\\n'; IFS= read -r line; printf 'GOT:%s\\n' \"$line\"; stty size",
        ]);
        let runtime = tokio::runtime::Handle::current();
        let mut process = tokio::task::spawn_blocking(move || spawn(command, true, &runtime, ()))
            .await
            .unwrap()
            .unwrap();
        process.input.send(Input::Resize(120, 40)).unwrap();
        let mut output = String::new();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut sent = false;
            while let Some(event) = process.events.next().await {
                match event {
                    Event::Output(bytes) => {
                        output.push_str(&String::from_utf8_lossy(&bytes));
                        if !sent && output.contains("READY") {
                            process
                                .input
                                .send(Input::Bytes(b"beacon-test\n".to_vec()))
                                .unwrap();
                            sent = true;
                        }
                    }
                    Event::Finished(Ok(status)) => {
                        assert!(status.success());
                        break;
                    }
                    _ => panic!("PTY failed"),
                }
            }
        })
        .await
        .unwrap();
        assert!(output.contains("GOT:beacon-test"), "{output:?}");
        assert!(output.contains("40 120"), "{output:?}");
    }
}
