//! On-demand watches: what a view asks for, and how the events reach it.
//!
//! Beacon watches only what someone is looking at. A view subscribes to a
//! [`WatchKey`]; the first subscriber starts a watcher task, later ones attach
//! to the running one and are handed its current contents immediately. When the
//! last subscriber goes away the watch lingers briefly before shutting down,
//! because clicking from Pods to Deployments and back is a normal thing to do
//! and re-listing a large namespace for it is not.
//!
//! Everything a subscriber receives is a [`DeltaBatch`] coalesced over one
//! frame. That coalescing happens here, on the network side, and it is why a
//! 5,000-pod initial list does not stall the frame loop.

use std::{
    collections::HashMap,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use futures::{Stream, StreamExt as _, channel::mpsc};
use kube::{
    Api,
    api::{ApiResource, DynamicObject, ListParams},
    runtime::watcher::{self, Event},
};

use crate::{
    session::HealthState,
    store::{Delta, DeltaBatch, ObjectRef, ResourceStore, slim_for_resource, slim_with_payload},
};

/// How long deltas accumulate before being sent. One frame at 60Hz: long enough
/// to collapse a burst, short enough that nobody perceives the delay.
const BATCH_WINDOW: Duration = Duration::from_millis(16);

/// Flush early once a batch reaches this size, so a sustained flood does not
/// grow an unbounded buffer between ticks.
const BATCH_LIMIT: usize = 512;

/// How long a watch with no subscribers stays alive.
///
/// Long enough to cover a person clicking through a few resource kinds and
/// back; short enough that a cluster left open does not keep watching what
/// nobody is reading.
const LINGER: Duration = Duration::from_secs(30);

/// Objects fetched per page during the initial list. Bounds peak memory on a
/// cluster where one kind has tens of thousands of objects.
const PAGE_SIZE: u32 = 100;

/// What to watch: one kind, one scope, one filter.
///
/// This is the registry key, so two views asking for the same thing share a
/// single watch and a single copy of the objects.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WatchKey {
    pub resource: ApiResource,
    /// `None` means every namespace, and is the only option for a
    /// cluster-scoped kind.
    pub namespace: Option<String>,
    /// A label selector, as `kubectl -l` spells it.
    pub labels: Option<String>,
    /// A field selector, e.g. `involvedObject.uid=...` for one object's events.
    pub fields: Option<String>,
}

/// A read-only view of an existing watch. Inspecting it adds no subscriber
/// and does not extend the idle watch's lifetime.
#[derive(Debug, Clone)]
pub struct WatchSummary {
    pub key: WatchKey,
    pub subscribers: usize,
    /// None until the initial list has completed.
    pub objects: Option<usize>,
}

impl WatchKey {
    /// Every object of a kind, across all namespaces.
    pub fn all(resource: ApiResource) -> Self {
        Self {
            resource,
            namespace: None,
            labels: None,
            fields: None,
        }
    }

    /// Every object of a kind within one namespace.
    pub fn namespaced(resource: ApiResource, namespace: impl Into<String>) -> Self {
        Self {
            namespace: Some(namespace.into()),
            ..Self::all(resource)
        }
    }

    /// Scopes a key to a namespace, or to the whole cluster with `None` -- the
    /// shape the namespace picker produces.
    pub fn in_namespace(mut self, namespace: Option<String>) -> Self {
        self.namespace = namespace;
        self
    }

    pub fn with_labels(mut self, selector: impl Into<String>) -> Self {
        self.labels = Some(selector.into());
        self
    }

    pub fn with_fields(mut self, selector: impl Into<String>) -> Self {
        self.fields = Some(selector.into());
        self
    }

    /// Everything the cluster has said about one object.
    ///
    /// Keyed on the UID rather than the name: a Deployment's pods are created
    /// and destroyed under recycled names, and events about a previous
    /// occupant of a name are not events about this object.
    pub fn events_about(uid: &str, namespace: Option<String>) -> Self {
        Self {
            namespace,
            ..Self::all(crate::resources::event())
        }
        .with_fields(format!("involvedObject.uid={uid}"))
    }

    /// Scheduled Pods on one node, across every namespace.
    pub fn pods_on_node(node: &str) -> Self {
        Self::all(crate::resources::pod()).with_fields(format!("spec.nodeName={node}"))
    }

    /// What a log line says about this watch: `Pod`, or `Pod in kube-system`.
    pub fn describe(&self) -> String {
        if let Some(node) = self
            .fields
            .as_deref()
            .and_then(|fields| fields.strip_prefix("spec.nodeName="))
        {
            return format!("{} on node {node}", self.resource.kind);
        }
        match &self.namespace {
            Some(namespace) => format!("{} in {namespace}", self.resource.kind),
            None => self.resource.kind.clone(),
        }
    }

    fn api(&self, client: kube::Client) -> Api<DynamicObject> {
        match &self.namespace {
            Some(namespace) => Api::namespaced_with(client, namespace, &self.resource),
            None => Api::all_with(client, &self.resource),
        }
    }

    fn watcher_config(&self) -> watcher::Config {
        let mut config = watcher::Config::default().page_size(PAGE_SIZE);
        if let Some(labels) = &self.labels {
            config = config.labels(labels);
        }
        if let Some(fields) = &self.fields {
            config = config.fields(fields);
        }
        // Deliberately not `streaming_lists()`. It needs the WatchList feature
        // gate on the API server, and a cluster without it fails the list
        // outright rather than degrading, so turning it on wants a capability
        // probe first. See docs/DESIGN.md §4.3.
        config
    }
}

/// Read a complete snapshot using the same scope and selectors as its watch.
/// Used before subscribing so a related-resource pane can show list errors.
pub(crate) async fn snapshot(
    client: kube::Client,
    key: WatchKey,
) -> crate::Result<Vec<Arc<DynamicObject>>> {
    let api = key.api(client);
    let mut params = ListParams::default().limit(PAGE_SIZE);
    if let Some(labels) = &key.labels {
        params = params.labels(labels);
    }
    if let Some(fields) = &key.fields {
        params = params.fields(fields);
    }
    let mut objects = Vec::new();
    loop {
        let page = api.list(&params).await?;
        objects.extend(
            page.items
                .into_iter()
                .map(|object| Arc::new(slim_for_resource(object, &key.resource))),
        );
        match page.metadata.continue_.filter(|token| !token.is_empty()) {
            Some(token) => params = params.continue_token(&token),
            None => return Ok(objects),
        }
    }
}

/// A view's end of a watch.
///
/// Yields [`DeltaBatch`]es until the watch stops. A subscriber that joins a
/// watch which has already listed is handed its contents immediately, as a
/// [`Delta::Reset`]. While listing, it receives the cached partial contents
/// with a loading marker. Only Reset means "this is everything".
///
/// Dropping it releases the subscription; when it was the last one the watch
/// lingers for [`LINGER`] and then shuts down.
pub struct Subscription {
    key: WatchKey,
    id: u64,
    receiver: mpsc::UnboundedReceiver<DeltaBatch>,
    registry: Arc<Registry>,
}

impl Stream for Subscription {
    type Item = DeltaBatch;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.get_mut().receiver).poll_next(cx)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        Registry::release(&self.registry, &self.key, self.id);
    }
}

/// One running watch and everyone listening to it.
struct WatchHandle {
    /// The authoritative contents, so a late subscriber is caught up without
    /// waiting for the next event.
    store: Arc<Mutex<ResourceStore>>,
    /// Whether the initial list has completed. Until it has, an empty store
    /// means "not yet", not "nothing there".
    progress: Arc<Progress>,
    subscribers: Subscribers,
    /// Bumped on every new subscriber, so a pending shutdown can tell that
    /// somebody re-subscribed while it was sleeping.
    generation: u64,
    task: tokio::task::AbortHandle,
}

struct Progress {
    listed: AtomicBool,
    loading: AtomicBool,
    last_error: Mutex<Option<String>>,
}
impl Default for Progress {
    fn default() -> Self {
        Self {
            listed: AtomicBool::new(false),
            loading: AtomicBool::new(true),
            last_error: Mutex::new(None),
        }
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type Subscribers = Arc<Mutex<HashMap<u64, mpsc::UnboundedSender<DeltaBatch>>>>;

/// Every watch running against one cluster.
///
/// Held inside the cluster's session; dropping the session drops this, which
/// aborts every watch task it started.
pub(crate) struct Registry {
    client: kube::Client,
    runtime: tokio::runtime::Handle,
    health: Arc<HealthState>,
    watches: Mutex<HashMap<WatchKey, WatchHandle>>,
    next_subscriber_id: AtomicU64,
}

impl Registry {
    pub(crate) fn new(
        client: kube::Client,
        runtime: tokio::runtime::Handle,
        health: Arc<HealthState>,
    ) -> Self {
        Self {
            client,
            runtime,
            health,
            watches: Mutex::new(HashMap::new()),
            next_subscriber_id: AtomicU64::new(0),
        }
    }

    /// Attaches to a watch, starting it if nobody is watching yet.
    ///
    /// Never blocks and never awaits: it is called from the UI thread, and the
    /// caller gets a stream already primed with whatever the watch knows now.
    pub(crate) fn subscribe(self: &Arc<Self>, key: WatchKey) -> Subscription {
        let id = self.next_subscriber_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::unbounded();

        {
            let mut watches = self.lock_watches();
            let handle = match watches.get_mut(&key) {
                Some(handle) => {
                    handle.generation += 1;
                    handle
                }
                None => {
                    tracing::debug!(watch = %key.describe(), "starting watch");
                    let handle = self.start(&key);
                    watches.entry(key.clone()).or_insert(handle)
                }
            };

            // Catch up with partial lists too, without reporting them complete.
            //
            // The subscriber list is locked across the snapshot and the insert,
            // and `flush` holds the same lock across its send and its write to
            // the store. Without that, a flush landing in between would be
            // applied to the store after the snapshot was taken and sent to a
            // list this subscriber was not in yet -- lost, in both directions
            // at once. The lock order is subscribers, then store, in both.
            let mut subscribers = lock(&handle.subscribers);
            if handle.progress.listed.load(Ordering::Acquire) {
                let snapshot = lock(&handle.store).snapshot();
                let _ = sender.unbounded_send(vec![Delta::Reset(snapshot)]);
            } else {
                let mut batch = vec![Delta::Loading(
                    handle.progress.loading.load(Ordering::Acquire),
                )];
                if let Some(error) = handle
                    .progress
                    .last_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    batch.push(Delta::Error(error));
                }
                batch.extend(
                    lock(&handle.store)
                        .snapshot()
                        .into_iter()
                        .map(Delta::Upsert),
                );
                let _ = sender.unbounded_send(batch);
            }
            subscribers.insert(id, sender);
        }

        Subscription {
            key,
            id,
            receiver,
            registry: self.clone(),
        }
    }

    /// How many watches are running. The status bar shows it; the tests assert
    /// on it.
    /// Manual disconnection stops even watches in the idle grace period.
    pub(crate) fn stop_all(&self) {
        self.lock_watches().clear();
    }

    pub(crate) fn active(&self) -> usize {
        self.lock_watches().len()
    }

    /// Snapshots an already-listed, healthy watch without hitting the API server.
    /// When a namespaced snapshot is requested with no selectors and a healthy
    /// cluster-wide watch for that resource already exists, filters its store.
    pub(crate) fn cached_objects(&self, key: &WatchKey) -> Option<Vec<Arc<DynamicObject>>> {
        let watches = self.lock_watches();
        let healthy = |handle: &WatchHandle| {
            handle.progress.listed.load(Ordering::Acquire)
                && handle
                    .progress
                    .last_error
                    .lock()
                    .expect("watch lock")
                    .is_none()
        };
        if let Some(handle) = watches.get(key)
            && healthy(handle)
        {
            let store = lock(&handle.store);
            return Some(store.iter().map(|(_, obj)| obj.clone()).collect());
        }
        if let Some(namespace) = &key.namespace
            && key.labels.is_none()
            && key.fields.is_none()
        {
            let all_key = WatchKey::all(key.resource.clone());
            if let Some(handle) = watches.get(&all_key)
                && healthy(handle)
            {
                let store = lock(&handle.store);
                return Some(
                    store
                        .iter()
                        .filter(|(_, obj)| obj.metadata.namespace.as_deref() == Some(namespace))
                        .map(|(_, obj)| obj.clone())
                        .collect(),
                );
            }
        }
        None
    }

    pub(crate) fn summaries(&self) -> Vec<WatchSummary> {
        let mut summaries: Vec<_> = self
            .lock_watches()
            .iter()
            .map(|(key, handle)| {
                // Keep the same lock order as subscribe and flush.
                let subscribers = lock(&handle.subscribers);
                WatchSummary {
                    key: key.clone(),
                    subscribers: subscribers.len(),
                    objects: handle
                        .progress
                        .listed
                        .load(Ordering::Acquire)
                        .then(|| lock(&handle.store).len()),
                }
            })
            .collect();
        summaries.sort_by(|a, b| {
            a.key
                .resource
                .kind
                .cmp(&b.key.resource.kind)
                .then_with(|| a.key.resource.api_version.cmp(&b.key.resource.api_version))
                .then_with(|| a.key.namespace.cmp(&b.key.namespace))
                .then_with(|| a.key.labels.cmp(&b.key.labels))
                .then_with(|| a.key.fields.cmp(&b.key.fields))
        });
        summaries
    }

    fn start(&self, key: &WatchKey) -> WatchHandle {
        let store = Arc::new(Mutex::new(ResourceStore::new()));
        let subscribers: Subscribers = Arc::new(Mutex::new(HashMap::new()));
        let progress = Arc::new(Progress::default());

        let task = self.runtime.spawn(run(
            key.clone(),
            key.api(self.client.clone()),
            store.clone(),
            subscribers.clone(),
            progress.clone(),
            self.health.clone(),
        ));

        WatchHandle {
            store,
            progress,
            subscribers,
            generation: 0,
            task: task.abort_handle(),
        }
    }

    /// Drops one subscriber, and schedules the watch's shutdown if it was the
    /// last one.
    fn release(self: &Arc<Self>, key: &WatchKey, id: u64) {
        let generation = {
            let mut watches = self.lock_watches();
            let Some(handle) = watches.get_mut(key) else {
                return;
            };

            let mut subscribers = lock(&handle.subscribers);
            subscribers.remove(&id);
            if !subscribers.is_empty() {
                return;
            }
            // A failing watch with no cached objects (e.g. 403 Forbidden) has
            // nothing worth keeping warm; drop it immediately so session health
            // recovers instead of lingering Degraded for 30s.
            let failing_empty = lock(&handle.store).is_empty()
                && handle
                    .progress
                    .last_error
                    .lock()
                    .expect("watch lock")
                    .is_some();
            if failing_empty {
                drop(subscribers);
                tracing::debug!(watch = %key.describe(), "stopping failed idle watch immediately");
                watches.remove(key);
                return;
            }
            handle.generation
        };

        tracing::debug!(watch = %key.describe(), linger = ?LINGER, "watch is idle");

        let key = key.clone();
        let registry: Weak<Self> = Arc::downgrade(self);
        self.runtime.spawn(async move {
            tokio::time::sleep(LINGER).await;

            let Some(registry) = registry.upgrade() else {
                return;
            };
            let mut watches = registry.lock_watches();

            let still_idle = watches.get(&key).is_some_and(|handle| {
                handle.generation == generation && lock(&handle.subscribers).is_empty()
            });

            if still_idle {
                tracing::debug!(watch = %key.describe(), "stopping idle watch");
                // `WatchHandle`'s Drop aborts the task.
                watches.remove(&key);
            }
        });
    }

    fn lock_watches(&self) -> MutexGuard<'_, HashMap<WatchKey, WatchHandle>> {
        self.watches.lock().expect("watch registry lock")
    }
}

fn lock<T>(value: &Arc<Mutex<T>>) -> MutexGuard<'_, T> {
    value.lock().expect("watch lock")
}

/// Turns a watcher's event stream into coalesced batches.
///
/// Kept separate from the task loop because this is where the subtle part
/// lives: initial objects are published as they arrive, but the final Reset
/// must still remove objects absent from a completed relist.
#[derive(Default)]
struct Coalescer {
    pending: DeltaBatch,
    /// `Some` while a relist is in progress.
    relisting: Option<Vec<Arc<DynamicObject>>>,
    reported_loading: Option<bool>,
    reported_error: Option<String>,
    slim_payload: bool,
}

impl Coalescer {
    fn for_resource(resource: &ApiResource) -> Self {
        Self {
            slim_payload: crate::data::is_keyed(&resource.group, &resource.kind),
            ..Self::default()
        }
    }

    /// Takes one event. Returns whether the batch should be flushed right away
    /// rather than at the next tick.
    fn ingest(&mut self, event: Event<DynamicObject>) -> bool {
        match event {
            Event::Init => {
                // Anything buffered describes the state this relist is about to
                // replace wholesale.
                self.pending.clear();
                self.relisting = Some(Vec::new());
                false
            }
            Event::InitApply(object) => {
                if self.reported_loading != Some(true) {
                    self.pending.push(Delta::Loading(true));
                    self.reported_loading = Some(true);
                }
                let object = Arc::new(slim_with_payload(object, self.slim_payload));
                self.relisting
                    .get_or_insert_with(Vec::new)
                    .push(object.clone());
                self.pending.push(Delta::Upsert(object));
                self.pending.len() >= PAGE_SIZE as usize
            }
            Event::InitDone => {
                let objects = self.relisting.take().unwrap_or_default();
                self.pending.push(Delta::Reset(objects));
                self.reported_loading = Some(false);
                self.reported_error = None;
                // The first screen should not wait for a tick.
                true
            }
            Event::Apply(object) => {
                self.pending.push(Delta::Upsert(Arc::new(slim_with_payload(
                    object,
                    self.slim_payload,
                ))));
                self.pending.len() >= BATCH_LIMIT
            }
            Event::Delete(object) => {
                self.pending.push(Delta::Remove(ObjectRef::of(&object)));
                self.pending.len() >= BATCH_LIMIT
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn failed(&mut self, error: String) {
        if self.reported_error.as_deref() != Some(error.as_str()) {
            self.pending.push(Delta::Error(error.clone()));
            self.reported_error = Some(error);
        }
        if self.relisting.take().is_some() && self.reported_loading != Some(false) {
            self.pending.push(Delta::Loading(false));
            self.reported_loading = Some(false);
        }
    }

    fn take(&mut self) -> DeltaBatch {
        std::mem::take(&mut self.pending)
    }
}

/// The watcher task: one per [`WatchKey`], for as long as somebody wants it.
async fn run(
    key: WatchKey,
    api: Api<DynamicObject>,
    store: Arc<Mutex<ResourceStore>>,
    subscribers: Subscribers,
    progress: Arc<Progress>,
    health: Arc<HealthState>,
) {
    let mut reporter = HealthState::reporter(&health, key.describe());
    let config = key.watcher_config();
    let make_stream = || watcher::watcher(api.clone(), config.clone());
    let mut stream = std::pin::pin!(make_stream());
    let mut backoff = watcher::DefaultBackoff::default();

    let mut coalescer = Coalescer::for_resource(&key.resource);
    let mut ticker = tokio::time::interval(BATCH_WINDOW);
    // The default behaviour is to catch up on missed ticks in a burst, which
    // would flush an empty batch several times over after any stall.
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let (flush_now, retry_after) = tokio::select! {
            event = stream.next() => match event {
                Some(Ok(event)) => {
                    // Init is emitted before the first request. Wait for the
                    // complete snapshot before reporting that data is fresh.
                    if matches!(event, Event::InitDone) {
                        reporter.healthy();
                    }
                    (coalescer.ingest(event), None)
                }
                Some(Err(error)) => {
                    reporter.failed(&error);
                    coalescer.failed(watch_error_message(&error));
                    (
                        true,
                        Some(backoff.next().expect("default watcher backoff retries indefinitely")),
                    )
                }
                None => break,
            },
            _ = ticker.tick(), if !coalescer.is_empty() => (true, None),
        };

        if flush_now {
            let batch = coalescer.take();
            flush(&store, &subscribers, &progress, batch);
        }

        if let Some(delay) = retry_after {
            // kube may retry with the previous resourceVersion after a failed
            // request. A fresh list also lets a quiet resource recover without
            // waiting for an object to change.
            stream.set(make_stream());
            tokio::time::sleep(delay).await;
        }
    }

    tracing::debug!(watch = %key.describe(), "watch stream ended");
}

fn watch_error_message(error: &watcher::Error) -> String {
    match error {
        watcher::Error::InitialListFailed(kube::Error::Api(status))
        | watcher::Error::WatchStartFailed(kube::Error::Api(status))
        | watcher::Error::WatchFailed(kube::Error::Api(status)) => {
            crate::Error::Api(kube::Error::Api(status.clone())).user_message()
        }
        watcher::Error::WatchError(status) => {
            crate::Error::Api(kube::Error::Api(status.clone())).user_message()
        }
        other => other.to_string(),
    }
}

fn flush(
    store: &Arc<Mutex<ResourceStore>>,
    subscribers: &Subscribers,
    progress: &Progress,
    batch: DeltaBatch,
) {
    if batch.is_empty() {
        return;
    }

    // Held across both: see `Registry::subscribe`. A subscriber whose receiver
    // is gone is dropped here; the subscriber list is what actually ends the
    // watch, so this is also how an abandoned one stops counting.
    let mut subscribers = lock(subscribers);
    // Progress and cached contents change under the same lock used by
    // subscribe, so a joining view cannot mistake a partial list for a reset.
    for delta in &batch {
        match delta {
            Delta::Loading(value) => {
                progress.loading.store(*value, Ordering::Release);
                if *value {
                    progress.listed.store(false, Ordering::Release);
                }
            }
            Delta::Error(message) => {
                progress.loading.store(false, Ordering::Release);
                *progress
                    .last_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(message.clone());
            }
            Delta::Reset(_) => {
                progress.listed.store(true, Ordering::Release);
                progress.loading.store(false, Ordering::Release);
                *progress
                    .last_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
            }
            _ => {}
        }
    }
    subscribers.retain(|_, sender| sender.unbounded_send(batch.clone()).is_ok());
    // Sent before applying, so the batch is moved into the store rather than
    // cloned one more time.
    lock(store).apply_batch(batch);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources;

    async fn api_server(
        responses: Vec<(&'static str, serde_json::Value)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    header.push(socket.read_u8().await.unwrap());
                    assert!(header.len() < 8192);
                }
                requests.push(String::from_utf8(header).unwrap());
                let body = body.to_string();
                socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await.unwrap();
                socket.write_all(body.as_bytes()).await.unwrap();
            }
            requests
        });
        (format!("http://{address}"), server)
    }

    #[tokio::test]
    async fn node_pod_snapshots_preserve_namespaces_and_selectors_across_pages() {
        use serde_json::json;
        let page = |namespace, token| {
            json!({
                "apiVersion": "v1", "kind": "PodList", "metadata": {"continue": token},
                "items": [{"apiVersion":"v1", "kind":"Pod", "metadata": {
                    "name":"same-name", "namespace":namespace,
                    "managedFields": [{"manager":"controller"}]
                }, "spec":{"nodeName":"worker-a"}}]
            })
        };
        let (url, server) = api_server(vec![
            ("200 OK", page("default", "next/page")),
            ("200 OK", page("kube-system", "")),
        ])
        .await;
        let client = kube::Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        let key = WatchKey::pods_on_node("worker-a").with_labels("app=web");
        assert!(key.namespace.is_none());
        assert_eq!(key.describe(), "Pod on node worker-a");
        let objects = tokio::time::timeout(Duration::from_secs(10), snapshot(client, key))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(objects.len(), 2);
        assert_eq!(objects[0].metadata.namespace.as_deref(), Some("default"));
        assert_eq!(
            objects[1].metadata.namespace.as_deref(),
            Some("kube-system")
        );
        assert!(
            objects
                .iter()
                .all(|object| object.metadata.managed_fields.is_none())
        );
        let requests = server.await.unwrap();
        for (index, request) in requests.iter().enumerate() {
            let uri = request.split_whitespace().nth(1).unwrap();
            let url = url::Url::parse(&format!("http://mock{uri}")).unwrap();
            assert_eq!(url.path(), "/api/v1/pods");
            let query: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
            assert_eq!(
                query.get("fieldSelector").map(|value| value.as_ref()),
                Some("spec.nodeName=worker-a")
            );
            assert_eq!(
                query.get("labelSelector").map(|value| value.as_ref()),
                Some("app=web")
            );
            assert_eq!(query.get("limit").map(|value| value.as_ref()), Some("100"));
            assert_eq!(
                query.get("continue").map(|value| value.as_ref()),
                if index == 0 { None } else { Some("next/page") }
            );
        }
    }

    #[tokio::test]
    async fn a_denied_node_pod_list_returns_the_api_error_instead_of_an_empty_list() {
        let (url, server) = api_server(vec![(
            "403 Forbidden",
            serde_json::json!({
                "apiVersion":"v1", "kind":"Status", "status":"Failure",
                "message":"pods is forbidden", "reason":"Forbidden", "code":403
            }),
        )])
        .await;
        let client = kube::Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        let error = tokio::time::timeout(
            Duration::from_secs(10),
            snapshot(client, WatchKey::pods_on_node("worker-a")),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(error.user_message(), "pods is forbidden (HTTP 403)");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn expired_watch_relists_and_recovers_even_without_resource_changes() {
        use serde_json::json;

        let list = |version, name| {
            json!({
                "apiVersion": "v1", "kind": "PodList",
                "metadata": {"resourceVersion": version},
                "items": [{"apiVersion": "v1", "kind": "Pod", "metadata": {
                    "name": name, "namespace": "default", "resourceVersion": version
                }}]
            })
        };
        let (url, server) = api_server(vec![
            ("200 OK", list("1", "old")),
            (
                "410 Gone",
                json!({"apiVersion": "v1", "kind": "Status", "status": "Failure",
                    "reason": "Expired", "message": "too old resource version", "code": 410}),
            ),
            ("200 OK", list("2", "current")),
        ])
        .await;
        let session =
            crate::ClusterSession::for_testing(crate::ClusterId::new("fixture"), url, vec![]);
        let mut status = session.health();
        let mut subscription = session.subscribe(WatchKey::namespaced(resources::pod(), "default"));

        tokio::time::timeout(Duration::from_secs(5), async {
            status
                .wait_for(|health| health.label() == "Degraded")
                .await
                .unwrap();
            let requests = server.await.unwrap();
            assert!(requests[1].contains("watch=true"));
            assert!(requests[1].contains("resourceVersion=1"));
            assert!(
                !requests[2].contains("watch=true"),
                "expired version must trigger a list"
            );

            loop {
                let batch = subscription
                    .next()
                    .await
                    .expect("subscription is still active");
                if names(&batch).iter().any(|delta| delta == "reset[current]") {
                    break;
                }
            }
            assert_eq!(*status.borrow(), crate::Health::Connected);
        })
        .await
        .unwrap();
        session.disconnect();
    }

    #[tokio::test]
    async fn manual_disconnect_stops_watches_with_live_subscribers_immediately() {
        let config = kube::Config::new("http://127.0.0.1:9".parse().unwrap());
        let client = kube::Client::try_from(config).unwrap();
        let registry = Registry::new(
            client,
            tokio::runtime::Handle::current(),
            Arc::new(HealthState::new(crate::Health::Connected)),
        );
        let (sender, mut receiver) = mpsc::unbounded();
        let task = tokio::spawn(std::future::pending::<()>());
        registry.lock_watches().insert(
            WatchKey::namespaced(resources::pod(), "default"),
            WatchHandle {
                store: Arc::new(Mutex::new(ResourceStore::new())),
                progress: Arc::default(),
                subscribers: Arc::new(Mutex::new(HashMap::from([(0, sender)]))),
                generation: 0,
                task: task.abort_handle(),
            },
        );
        assert_eq!(registry.active(), 1);
        registry.stop_all();
        assert_eq!(registry.active(), 0);
        assert!(receiver.next().await.is_none());
        assert!(task.await.unwrap_err().is_cancelled());
    }

    fn pod(name: &str) -> DynamicObject {
        DynamicObject::new(name, &resources::pod()).within("default")
    }

    fn names(batch: &DeltaBatch) -> Vec<String> {
        batch
            .iter()
            .map(|delta| match delta {
                Delta::Loading(loading) => format!("loading:{loading}"),
                Delta::Error(error) => format!("error:{error}"),
                Delta::Reset(objects) => format!(
                    "reset[{}]",
                    objects
                        .iter()
                        .filter_map(|o| o.metadata.name.clone())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                Delta::Upsert(object) => {
                    format!(
                        "upsert:{}",
                        object.metadata.name.clone().unwrap_or_default()
                    )
                }
                Delta::Remove(key) => format!("remove:{}", key.name),
            })
            .collect()
    }

    #[test]
    fn a_relist_publishes_partial_objects_before_its_final_reset() {
        let mut coalescer = Coalescer::default();

        assert!(!coalescer.ingest(Event::Init));
        assert!(!coalescer.ingest(Event::InitApply(pod("api"))));
        assert!(!coalescer.ingest(Event::InitApply(pod("web"))));
        assert_eq!(
            names(&coalescer.take()),
            ["loading:true", "upsert:api", "upsert:web"]
        );

        assert!(coalescer.ingest(Event::InitDone), "flushes immediately");
        assert_eq!(names(&coalescer.take()), ["reset[api,web]"]);
    }

    /// A watch that desyncs relists from scratch. Deltas buffered against the
    /// old contents would be applied on top of the fresh list and resurrect
    /// objects that are gone.
    #[test]
    fn a_relist_discards_what_was_buffered_before_it() {
        let mut coalescer = Coalescer::default();
        coalescer.ingest(Event::Apply(pod("stale")));

        coalescer.ingest(Event::Init);
        coalescer.ingest(Event::InitApply(pod("api")));
        coalescer.ingest(Event::InitDone);

        assert_eq!(
            names(&coalescer.take()),
            ["loading:true", "upsert:api", "reset[api]"]
        );
    }

    #[test]
    fn failed_partial_lists_keep_rows_until_a_complete_relist_prunes_them() {
        let mut coalescer = Coalescer::default();
        let mut store = ResourceStore::new();
        store.apply(Delta::Reset(vec![Arc::new(pod("old"))]));
        coalescer.ingest(Event::Init);
        coalescer.ingest(Event::InitApply(pod("partial")));
        store.apply_batch(coalescer.take());
        assert_eq!(store.len(), 2);
        coalescer.failed("forbidden".into());
        assert_eq!(
            names(&coalescer.take()),
            ["error:forbidden", "loading:false"]
        );
        coalescer.ingest(Event::Init);
        coalescer.failed("forbidden".into());
        assert!(
            coalescer.is_empty(),
            "repeated failures do not flood subscribers"
        );
        coalescer.ingest(Event::Init);
        coalescer.ingest(Event::InitApply(pod("current")));
        store.apply_batch(coalescer.take());
        assert_eq!(store.len(), 3, "old rows stay usable until reconciliation");
        coalescer.ingest(Event::InitDone);
        store.apply_batch(coalescer.take());
        assert_eq!(store.len(), 1);
        assert!(
            store
                .get(&ObjectRef::new(Some("default".into()), "current"))
                .is_some()
        );
    }

    #[tokio::test]
    async fn first_page_and_late_subscribers_are_usable_before_the_next_page_arrives() {
        use crate::test_support::Fixture;
        use serde_json::json;
        let fixture = Fixture::start((0..3).map(|i| json!({
            "apiVersion":"v1","kind":"Pod", "metadata":{
                "name":format!("pod-{i}"),"namespace":"default", "uid":format!("uid-{i}"),"resourceVersion":"1"
            }
        })).collect()).await;
        let gate = fixture.paginate("pods", 2);
        let client =
            kube::Client::try_from(kube::Config::new(fixture.url.parse().unwrap())).unwrap();
        let registry = Arc::new(Registry::new(
            client,
            tokio::runtime::Handle::current(),
            Arc::new(HealthState::new(crate::Health::Connected)),
        ));
        let key = WatchKey::namespaced(resources::pod(), "default");
        let mut first = registry.subscribe(key.clone());
        let mut store = ResourceStore::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(batch) = first.next().await {
                assert!(
                    !batch.iter().any(|delta| matches!(delta, Delta::Reset(_))),
                    "second page is still blocked"
                );
                store.apply_batch(batch);
                if store.len() == 2 {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(store.len(), 2);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !gate.waiting() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(registry.summaries()[0].objects, None);
        let mut late = registry.subscribe(key.clone());
        let batch = late.next().await.unwrap();
        assert_eq!(
            names(&batch)
                .iter()
                .filter(|name| name.starts_with("upsert:"))
                .count(),
            2
        );
        assert!(matches!(batch.first(), Some(Delta::Loading(true))));
        assert!(!batch.iter().any(|delta| matches!(delta, Delta::Reset(_))));
        gate.release();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(batch) = first.next().await {
                let complete = batch.iter().any(|delta| matches!(delta, Delta::Reset(_)));
                store.apply_batch(batch);
                if complete {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(store.len(), 3);
        assert_eq!(registry.summaries()[0].objects, Some(3));
        let mut warm = registry.subscribe(key);
        assert!(
            matches!(warm.next().await.unwrap().first(), Some(Delta::Reset(objects)) if objects.len() == 3)
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while fixture.watchers() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        fixture.put(json!({"apiVersion":"v1","kind":"Pod", "metadata":{"name":"pod-0","namespace":"default", "uid":"uid-0", "resourceVersion":"2"},"status":{"phase":"Running"}}));
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(batch) = first.next().await {
                store.apply_batch(batch);
                if store
                    .get(&ObjectRef::new(Some("default".into()), "pod-0"))
                    .is_some_and(|object| object.metadata.resource_version.as_deref() == Some("2"))
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            store.len(),
            3,
            "watch updates replace rows instead of duplicating them"
        );
        registry.stop_all();
        assert!(
            fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|(request, _)| request.contains("continue=2"))
        );
    }

    #[test]
    fn steady_state_events_accumulate_until_a_tick() {
        let mut coalescer = Coalescer::default();

        assert!(!coalescer.ingest(Event::Apply(pod("api"))));
        assert!(!coalescer.ingest(Event::Delete(pod("web"))));

        assert_eq!(names(&coalescer.take()), ["upsert:api", "remove:web"]);
        assert!(coalescer.is_empty());
    }

    /// A flood must not grow the buffer without bound between ticks.
    #[test]
    fn a_full_batch_asks_to_be_flushed() {
        let mut coalescer = Coalescer::default();

        for index in 0..BATCH_LIMIT - 1 {
            assert!(!coalescer.ingest(Event::Apply(pod(&format!("pod-{index}")))));
        }
        assert!(coalescer.ingest(Event::Apply(pod("last"))));
    }

    /// An empty relist is how "the namespace has nothing in it" arrives, and it
    /// has to clear the table rather than leave it as it was.
    #[test]
    fn an_empty_relist_still_resets() {
        let mut coalescer = Coalescer::default();
        coalescer.ingest(Event::Apply(pod("stale")));

        coalescer.ingest(Event::Init);
        assert!(coalescer.ingest(Event::InitDone));

        assert_eq!(names(&coalescer.take()), ["reset[]"]);
    }

    /// Events are found by UID because names are recycled: a new pod with a
    /// dead pod's name must not inherit its events.
    #[test]
    fn events_are_scoped_to_one_object() {
        let key = WatchKey::events_about("abc-123", Some("kube-system".into()));
        assert_eq!(key.resource.kind, "Event");
        assert_eq!(key.fields.as_deref(), Some("involvedObject.uid=abc-123"));
        assert_eq!(key.namespace.as_deref(), Some("kube-system"));

        // A cluster-scoped object's events live in no namespace.
        let key = WatchKey::events_about("abc-123", None);
        assert!(key.namespace.is_none());
    }

    #[test]
    fn watch_keys_describe_their_scope() {
        assert_eq!(WatchKey::all(resources::pod()).describe(), "Pod");
        assert_eq!(
            WatchKey::namespaced(resources::pod(), "kube-system").describe(),
            "Pod in kube-system"
        );
    }

    /// The registry keys on the whole tuple: the same kind in two namespaces is
    /// two watches, and the same kind with two selectors is two watches.
    #[test]
    fn watch_keys_distinguish_scope_and_selector() {
        let all = WatchKey::all(resources::pod());
        assert_ne!(all, WatchKey::namespaced(resources::pod(), "default"));
        assert_ne!(all, all.clone().with_labels("app=api"));
        assert_ne!(all, all.clone().with_fields("spec.nodeName=node-1"));
        assert_eq!(all, WatchKey::all(resources::pod()));
    }
}
