//! Following a pod's logs.
//!
//! Two things make this different from a watch. The stream is bytes, not
//! objects, so there is nothing to coalesce on except lines. And it is
//! unbounded: a pod that logs a megabyte a second will fill any buffer given
//! long enough, so the buffer has to have a ceiling and has to say when it
//! starts dropping.
//!
//! The ceiling is a ring: oldest lines go first, because for a log the recent
//! end is the one being read. How many were dropped is kept, so the pane can
//! say so rather than silently showing a window into the middle of something.

mod recent;

use std::{
    collections::VecDeque,
    path::PathBuf,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use futures::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, SinkExt as _, Stream, StreamExt as _,
    TryStreamExt as _, channel::mpsc,
};
use k8s_openapi::api::core::v1::Pod;
use kube::{Api, api::LogParams};

/// The most lines kept. Beyond this, reading is scrolling, not reading.
const MAX_LINES: usize = 50_000;

/// And a byte ceiling, because fifty thousand lines of JSON is not the same
/// amount of memory as fifty thousand lines of `INFO ok`.
const MAX_BYTES: usize = 10 * 1024 * 1024;

/// How long lines accumulate before being sent, matching the watch batching:
/// a chatty pod would otherwise be one channel message and one render per line.
const BATCH_WINDOW: std::time::Duration = std::time::Duration::from_millis(16);

/// Flush early once this many lines are waiting.
const BATCH_LIMIT: usize = 2_000;

/// Bounded event channel capacity between the Tokio reader and the UI loop so
/// a bursty container applies backpressure instead of growing memory unbounded.
const CHANNEL_CAPACITY: usize = 64;

/// Pending containers can take minutes to start; keep the pane open without
/// flooding pods/log, or adding a pods/get permission requirement.
const START_RETRY: Duration = Duration::from_secs(2);

/// What to follow.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogOptions {
    /// `None` means the pod's only container, or its default one.
    pub container: Option<String>,
    /// The logs of the previous instance, which is the only place the reason a
    /// container is crash-looping is written down.
    pub previous: bool,
    pub timestamps: bool,
    /// Inclusive server timestamp bounds. Kubernetes accepts the lower bound;
    /// the upper bound is enforced locally because pods/log has no untilTime.
    pub since_time: Option<k8s_openapi::jiff::Timestamp>,
    pub until_time: Option<k8s_openapi::jiff::Timestamp>,
}

impl LogOptions {
    fn to_params(&self) -> LogParams {
        LogParams {
            container: self.container.clone(),
            // Reading logs without following them is reading a snapshot of
            // something that is still happening.
            follow: !self.previous && self.until_time.is_none(),
            previous: self.previous,
            timestamps: self.timestamps || self.since_time.is_some() || self.until_time.is_some(),
            since_time: self.since_time,
            // Enough to see how something got where it is, without pulling a
            // week of history to show the last minute.
            tail_lines: (self.since_time.is_none() && self.until_time.is_none()).then_some(2_000),
            ..Default::default()
        }
    }

    fn download_params(&self) -> LogParams {
        LogParams {
            follow: false,
            tail_lines: None,
            ..self.to_params()
        }
    }
}

/// Download the available snapshot, independently of the bounded display buffer.
pub async fn download(
    client: kube::Client,
    namespace: String,
    pod: String,
    options: LogOptions,
    path: PathBuf,
) -> Result<u64, String> {
    let api: Api<Pod> = Api::namespaced(client, &namespace);
    let stream = api
        .log_stream(&pod, &options.download_params())
        .await
        .map_err(|error| crate::Error::Api(error).user_message())?;
    if let Some(until) = options.until_time {
        let filtered = futures::io::BufReader::new(stream)
            .lines()
            .try_filter(move |line| futures::future::ready(within_until(line, until)))
            .map_ok(|line| format!("{line}\n").into_bytes())
            .into_async_read();
        save_stream(filtered, path).await
    } else {
        save_stream(stream, path).await
    }
}

fn within_until(line: &str, until: k8s_openapi::jiff::Timestamp) -> bool {
    line.split_whitespace()
        .next()
        .and_then(|time| time.parse::<k8s_openapi::jiff::Timestamp>().ok())
        .is_some_and(|time| time <= until)
}

/// Keep the destination intact until the entire response has been saved.
/// A cancelled or failed download drops the temporary file beside it.
async fn save_stream(mut stream: impl AsyncRead + Unpin, path: PathBuf) -> Result<u64, String> {
    use tokio::io::AsyncWriteExt as _;

    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();
    let temp = tokio::task::spawn_blocking(move || tempfile::NamedTempFile::new_in(directory))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    let (file, temp) = temp.into_parts();
    let mut output = tokio::fs::File::from_std(file);
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    loop {
        let count = stream
            .read(&mut buffer)
            .await
            .map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .await
            .map_err(|error| error.to_string())?;
        total += count as u64;
    }
    output.flush().await.map_err(|error| error.to_string())?;
    output.sync_all().await.map_err(|error| error.to_string())?;
    drop(output);
    // Commit with one rename on the network runtime. No await after it: once
    // the destination has changed, the caller must receive a successful result.
    temp.persist(path).map_err(|error| error.to_string())?;
    Ok(total)
}

/// What a subscriber receives.
#[derive(Debug)]
pub enum LogEvent {
    /// Kubernetes has no logs yet because this container has not started.
    Waiting,
    /// The log request succeeded, even if the container has not logged a line.
    Opened,
    Lines(Vec<String>),
    /// Older lines in chronological order, to insert above the current view.
    History {
        lines: Vec<String>,
        discarded: usize,
    },
    /// The live stream remains usable when its optional history request fails.
    HistoryFailed(String),
    /// The stream ended. A followed stream ends when the container does.
    Closed,
    Failed(String),
}

struct Events {
    receiver: mpsc::Receiver<LogEvent>,
    task: tokio::task::JoinHandle<()>,
}

impl Stream for Events {
    type Item = LogEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.receiver).poll_next(cx)
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        // Closing the pane or changing containers also cancels a pending
        // retry/request, including an idle stream that never sends a line.
        self.task.abort();
    }
}

fn waiting_to_start(error: &kube::Error) -> bool {
    // Kubelet uses these messages for ContainerCreating, PodInitializing,
    // image pull waits and missing status. Other 400s (e.g. a bad container
    // name), authorization failures and missing Pods must remain errors.
    matches!(error, kube::Error::Api(error)
        if error.code == 400
            && error.message.starts_with("container ")
            && error.message.contains(" is waiting to start"))
}

/// Lines held for display, oldest dropped first.
#[derive(Debug, Default)]
pub struct LogBuffer {
    lines: VecDeque<String>,
    bytes: usize,
    dropped: usize,
    first_sequence: i64,
}

impl LogBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, line: String) {
        self.bytes += line.len();
        self.lines.push_back(line);
        self.trim();
    }

    pub fn extend(&mut self, lines: impl IntoIterator<Item = String>) {
        for line in lines {
            self.push(line);
        }
    }

    fn trim(&mut self) {
        while self.lines.len() > MAX_LINES || (self.bytes > MAX_BYTES && self.lines.len() > 1) {
            if let Some(dropped) = self.lines.pop_front() {
                self.bytes -= dropped.len();
                self.dropped += 1;
                self.first_sequence += 1;
            }
        }
    }

    /// Add the nearest older lines first. Already displayed lines always have priority.
    pub fn prepend(&mut self, lines: Vec<String>, discarded: usize) {
        let mut older = lines.into_iter().rev();
        while let Some(line) = older.next() {
            if self.dropped > 0 || self.len() >= MAX_LINES || self.bytes + line.len() > MAX_BYTES {
                self.dropped += 1 + older.len();
                break;
            }
            self.bytes += line.len();
            self.first_sequence -= 1;
            self.lines.push_front(line);
        }
        self.dropped += discarded;
    }

    /// Stable position of the oldest retained line. History precedes sequence zero.
    pub fn first_sequence(&self) -> i64 {
        self.first_sequence
    }

    pub fn lines(&self) -> impl DoubleEndedIterator<Item = &str> + ExactSizeIterator {
        self.lines.iter().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// How many lines fell off the front. Non-zero means what is shown starts
    /// mid-stream, which the pane says out loud.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.bytes = 0;
        self.dropped = 0;
        self.first_sequence = 0;
    }

    /// Everything held, for the clipboard or a file.
    pub fn to_text(&self) -> String {
        self.lines
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Follows one container's logs.
///
/// The returned stream is a channel, so it can be polled from the foreground
/// thread; the request itself runs on whichever runtime `spawn` is given.
pub fn follow(
    client: kube::Client,
    namespace: String,
    pod: String,
    options: LogOptions,
    runtime: &tokio::runtime::Handle,
) -> impl Stream<Item = LogEvent> + use<> {
    spawn_follow(client, namespace, pod, options, runtime, false)
}

pub(crate) fn spawn_follow(
    client: kube::Client,
    namespace: String,
    pod: String,
    options: LogOptions,
    runtime: &tokio::runtime::Handle,
    recent_first: bool,
) -> impl Stream<Item = LogEvent> + use<> {
    let (mut sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);

    let task = runtime.spawn(async move {
        let api: Api<Pod> = Api::namespaced(client, &namespace);

        let mut params = options.to_params();
        let show_timestamps = params.timestamps;
        let range_start = options
            .until_time
            .and_then(|until| {
                k8s_openapi::jiff::Timestamp::from_second(until.as_second() - 60).ok()
            })
            .filter(|start| recent_first && options.since_time.is_none_or(|since| since < *start));
        if let Some(start) = range_start {
            // pods/log only supports sinceTime. Read near the selected end first.
            params.since_time = Some(start);
        }
        let preview_tail = recent_first && options.until_time.is_none();
        if preview_tail {
            params.tail_lines = Some(recent::PREVIEW_LINES as i64);
            params.timestamps = true;
        }
        let mut waiting = false;
        let stream = loop {
            match api.log_stream(&pod, &params).await {
                Ok(stream) => break stream,
                Err(error) if !options.previous && waiting_to_start(&error) => {
                    if !waiting && sender.send(LogEvent::Waiting).await.is_err() {
                        return;
                    }
                    waiting = true;
                    tokio::time::sleep(START_RETRY).await;
                }
                Err(error) => {
                    let _ = sender.send(LogEvent::Failed(error.to_string())).await;
                    return;
                }
            }
        };
        if sender.send(LogEvent::Opened).await.is_err() {
            return;
        }

        if recent_first && let Some(until) = options.until_time {
            let end = recent::load_range(
                stream,
                &api,
                &pod,
                &options,
                until,
                range_start,
                &mut sender,
            )
            .await;
            let _ = sender.send(end).await;
            return;
        }

        let (anchor_tx, anchor_rx) = tokio::sync::oneshot::channel();
        let mut read_sender = sender.clone();
        let mut backfill_sender = sender.clone();
        let read = async {
            let mut preview = preview_tail.then(|| recent::Preview::new(anchor_tx));
            let mut lines = stream.lines();
            let mut pending = Vec::new();
            let mut ticker = tokio::time::interval(BATCH_WINDOW);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let flush = tokio::select! {
                    line = lines.next() => match line {
                        Some(Ok(line)) => {
                            if options.until_time.is_none_or(|until| within_until(&line, until)) {
                                let ready = preview.as_mut().is_some_and(|p| p.observe(&line));
                                pending.push(if preview_tail && !show_timestamps {
                                    recent::without_timestamp(line)
                                } else {
                                    line
                                });
                                ready || pending.len() >= BATCH_LIMIT
                            } else {
                                false
                            }
                        }
                        None => break,
                        Some(Err(error)) => {
                            if !pending.is_empty() {
                                let _ = read_sender.send(LogEvent::Lines(pending)).await;
                            }
                            return LogEvent::Failed(error.to_string());
                        }
                    },
                    _ = ticker.tick(), if !pending.is_empty() => true,
                };
                if flush
                    && read_sender
                        .send(LogEvent::Lines(std::mem::take(&mut pending)))
                        .await
                        .is_err()
                {
                    break;
                }
                if let Some(preview) = preview.take_if(|p| p.ready()) {
                    preview.start_history();
                }
            }
            if !pending.is_empty() {
                let _ = read_sender.send(LogEvent::Lines(pending)).await;
            }
            LogEvent::Closed
        };
        let backfill = async {
            if let Ok(anchor) = anchor_rx.await
                && let Err(error) =
                    recent::load_history(&api, &pod, &options, anchor, &mut backfill_sender).await
            {
                let _ = backfill_sender.send(LogEvent::HistoryFailed(error)).await;
            }
        };
        let (end, ()) = tokio::join!(read, backfill);
        let _ = sender.send(end).await;
    });

    Events { receiver, task }
}

#[cfg(test)]
mod startup_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn line(index: usize) -> String {
        format!("line {index}")
    }

    #[test]
    fn a_buffer_keeps_what_it_is_given() {
        let mut buffer = LogBuffer::new();
        buffer.extend((0..3).map(line));

        assert_eq!(buffer.len(), 3);
        assert_eq!(buffer.dropped(), 0);
        assert_eq!(buffer.to_text(), "line 0\nline 1\nline 2");
    }

    /// The recent end is the one being read, so the old end is what goes.
    #[test]
    fn a_full_buffer_drops_the_oldest_lines() {
        let mut buffer = LogBuffer::new();
        buffer.extend((0..MAX_LINES + 10).map(line));

        assert_eq!(buffer.len(), MAX_LINES);
        assert_eq!(buffer.dropped(), 10);
        assert_eq!(buffer.lines().next(), Some("line 10"));
        assert_eq!(
            buffer.lines().next_back(),
            Some(format!("line {}", MAX_LINES + 9).as_str())
        );
    }

    /// Fifty thousand lines of JSON is not the same memory as fifty thousand
    /// lines of `ok`, so the byte ceiling bites first for the former.
    #[test]
    fn a_heavy_buffer_is_bounded_by_bytes_not_lines() {
        let mut buffer = LogBuffer::new();
        let fat = "x".repeat(64 * 1024);

        for _ in 0..500 {
            buffer.push(fat.clone());
        }

        assert!(buffer.len() < 500, "trimmed: {} lines", buffer.len());
        assert!(buffer.bytes <= MAX_BYTES + fat.len());
        assert!(buffer.dropped() > 0);
    }

    #[test]
    fn history_cannot_displace_recent_lines_or_bridge_an_evicted_gap() {
        let mut buffer = LogBuffer::new();
        buffer.push("new".into());
        buffer.prepend(
            vec!["too early".into(), "x".repeat(MAX_BYTES), "near".into()],
            0,
        );
        assert_eq!(buffer.to_text(), "near\nnew");
        assert_eq!((buffer.first_sequence(), buffer.dropped()), (-1, 2));
        buffer.prepend(vec!["earlier".into()], 3);
        assert_eq!(buffer.to_text(), "near\nnew");
        assert_eq!(buffer.dropped(), 6);
    }

    /// A single line larger than the whole ceiling must still be shown, not
    /// trimmed into nothing.
    #[test]
    fn one_enormous_line_survives() {
        let mut buffer = LogBuffer::new();
        buffer.push("y".repeat(MAX_BYTES * 2));

        assert_eq!(buffer.len(), 1);
        assert_eq!(buffer.dropped(), 0);
    }

    #[test]
    fn clearing_forgets_the_drops_too() {
        let mut buffer = LogBuffer::new();
        buffer.extend((0..MAX_LINES + 5).map(line));
        assert!(buffer.dropped() > 0);

        buffer.clear();
        assert!(buffer.is_empty());
        assert_eq!(buffer.dropped(), 0);
    }

    /// Previous logs are a finished thing; following them would hang waiting
    /// for a container that already exited.
    #[test]
    fn previous_logs_are_not_followed() {
        let live = LogOptions::default().to_params();
        assert!(live.follow);
        assert!(!live.previous);

        let previous = LogOptions {
            previous: true,
            ..Default::default()
        }
        .to_params();
        assert!(!previous.follow);
        assert!(previous.previous);
    }

    #[test]
    fn options_reach_the_request() {
        let params = LogOptions {
            container: Some("sidecar".into()),
            previous: false,
            timestamps: true,
            ..Default::default()
        }
        .to_params();

        assert_eq!(params.container.as_deref(), Some("sidecar"));
        assert!(params.timestamps);
        assert!(params.tail_lines.is_some(), "a bounded first screen");
    }

    #[test]
    fn time_queries_remove_the_initial_tail_and_use_server_timestamps() {
        let since = "2026-10-13T10:00:00Z".parse().unwrap();
        let until = "2026-10-13T11:00:00Z".parse().unwrap();
        let options = LogOptions {
            since_time: Some(since),
            until_time: Some(until),
            ..Default::default()
        };
        let params = options.to_params();
        assert_eq!(params.since_time, Some(since));
        assert!(params.tail_lines.is_none());
        assert!(params.timestamps);
        assert!(!params.follow, "a finished range is a snapshot");
        assert!(within_until("2026-10-13T11:00:00Z equal", until));
        assert!(!within_until("2026-10-13T11:00:00.001Z late", until));
        assert!(!within_until("missing timestamp", until));
    }

    #[tokio::test]
    async fn range_download_fetches_since_time_and_excludes_later_lines() {
        let text =
            "2026-10-13T10:00:00Z {\"msg\":\"keep\"}\n2026-10-13T11:01:00Z level=info msg=late\n";
        let (client, server) = log_server(text.into(), "200 OK").await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("range.log");
        download(
            client,
            "default".into(),
            "demo".into(),
            LogOptions {
                since_time: Some("2026-10-13T09:00:00Z".parse().unwrap()),
                until_time: Some("2026-10-13T11:00:00Z".parse().unwrap()),
                ..Default::default()
            },
            path.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "2026-10-13T10:00:00Z {\"msg\":\"keep\"}\n"
        );
        let request = server.await.unwrap();
        let uri = request.split_whitespace().nth(1).unwrap();
        let url = url::Url::parse(&format!("http://mock{uri}")).unwrap();
        let query: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
        assert_eq!(
            query.get("sinceTime").map(|value| value.as_ref()),
            Some("2026-10-13T09:00:00Z")
        );
        assert!(!query.contains_key("tailLines"));
        assert!(!query.contains_key("untilTime"));
    }

    async fn log_server(
        body: String,
        status: &'static str,
    ) -> (kube::Client, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(socket.read_u8().await.unwrap());
                assert!(header.len() < 8192);
            }
            socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await.unwrap();
            socket.write_all(body.as_bytes()).await.unwrap();
            String::from_utf8(header).unwrap()
        });
        let client = kube::Client::try_from(kube::Config::new(
            format!("http://{address}").parse().unwrap(),
        ))
        .unwrap();
        (client, server)
    }

    #[tokio::test]
    async fn download_requests_the_selected_snapshot_without_a_tail_limit() {
        let text: String = (0..5005)
            .map(|index| format!("line {index} 中文\r\n"))
            .collect();
        let (client, server) = log_server(text.clone(), "200 OK").await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sidecar.log");
        std::fs::write(&path, "older download").unwrap();
        let options = LogOptions {
            container: Some("sidecar".into()),
            previous: true,
            timestamps: true,
            ..Default::default()
        };
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            download(
                client,
                "default".into(),
                "demo".into(),
                options,
                path.clone(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(bytes, text.len() as u64);
        assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        let request = server.await.unwrap();
        let uri = request.split_whitespace().nth(1).unwrap();
        let url = url::Url::parse(&format!("http://mock{uri}")).unwrap();
        assert_eq!(url.path(), "/api/v1/namespaces/default/pods/demo/log");
        let query: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
        assert_eq!(
            query.get("container").map(|value| value.as_ref()),
            Some("sidecar")
        );
        assert_eq!(
            query.get("previous").map(|value| value.as_ref()),
            Some("true")
        );
        assert_eq!(
            query.get("timestamps").map(|value| value.as_ref()),
            Some("true")
        );
        assert!(!query.contains_key("tailLines"));
        assert_ne!(
            query.get("follow").map(|value| value.as_ref()),
            Some("true")
        );
    }

    #[tokio::test]
    async fn downloads_are_not_truncated_to_the_display_buffer_size() {
        let text = "x\n".repeat(MAX_BYTES / 2 + 100);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("complete.log");
        let bytes = save_stream(futures::io::Cursor::new(text.as_bytes()), path.clone())
            .await
            .unwrap();
        assert_eq!(bytes, text.len() as u64);
        assert_eq!(std::fs::read(path).unwrap(), text.as_bytes());
    }

    #[tokio::test]
    async fn forbidden_log_requests_preserve_the_existing_file() {
        let body = r#"{"apiVersion":"v1","kind":"Status","status":"Failure","message":"pods/log is forbidden","reason":"Forbidden","code":403}"#;
        let (client, server) = log_server(body.into(), "403 Forbidden").await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("keep.log");
        std::fs::write(&path, "existing").unwrap();
        let error = download(
            client,
            "default".into(),
            "demo".into(),
            LogOptions::default(),
            path.clone(),
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("forbidden") && error.contains("403"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), "existing");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_broken_response_removes_the_partial_file_and_keeps_the_destination() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("keep.log");
        std::fs::write(&path, "existing").unwrap();
        let stream = futures::stream::iter([
            Ok(b"partial log\n".to_vec()),
            Err(std::io::Error::other("response interrupted")),
        ])
        .into_async_read();
        assert!(save_stream(stream, path.clone()).await.is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "existing");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn cancelling_a_download_removes_its_temporary_file() {
        use std::task::Poll;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("keep.log");
        std::fs::write(&path, "existing").unwrap();
        let (ready, waiting) = tokio::sync::oneshot::channel();
        let mut ready = Some(ready);
        let mut sent = false;
        let stream = futures::stream::poll_fn(move |_| {
            if !sent {
                sent = true;
                Poll::Ready(Some(Ok::<_, std::io::Error>(b"partial log\n".to_vec())))
            } else {
                if let Some(ready) = ready.take() {
                    let _ = ready.send(());
                }
                Poll::Pending
            }
        })
        .into_async_read();
        let downloading = tokio::spawn(save_stream(stream, path.clone()));
        tokio::time::timeout(std::time::Duration::from_secs(10), waiting)
            .await
            .unwrap()
            .unwrap();
        downloading.abort();
        assert!(downloading.await.unwrap_err().is_cancelled());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "existing");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
