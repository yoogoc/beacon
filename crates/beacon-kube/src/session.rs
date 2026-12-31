//! One connected cluster.
//!
//! A [`ClusterSession`] is everything that happens against a single kubeconfig
//! context: the client, the health of the connection, and the watches that are
//! currently running. Several sessions run side by side without knowing about
//! each other, and dropping one stops all of its work -- which is what makes
//! switching contexts safe rather than a slow leak.

mod startup;
#[cfg(test)]
mod startup_tests;

use futures::{StreamExt, stream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use kube::{
    Api, Client,
    api::{ApiResource, DynamicObject},
    config::{Config, KubeConfigOptions},
    runtime::watcher,
};
use serde_json::Value;
use tokio::sync::watch as watch_channel;

use crate::{
    ClusterId, Error, Result,
    access::{Access, Rules, review as review_rules},
    discovery::{Discovery, Kind, PrinterColumns, fetch_printer_columns},
    exec,
    forward::{Forward, ForwardId, Forwards},
    helm::{self, Release},
    logs::{LogEvent, LogOptions},
    metrics::{self, Metrics},
    ops::{self, Applied, DeleteTarget, Operation},
    watch::{Registry, Subscription, WatchKey},
};

/// What the status bar shows about a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// The client exists but has not proved it can reach the API server yet.
    Connecting,
    Connected,
    /// Reachable, but something is failing -- an expired token, a kind we are
    /// not allowed to watch, a flapping network.
    Degraded {
        reason: String,
    },
}

impl Health {
    /// A word for the status bar.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::Degraded { .. } => "Degraded",
        }
    }

    /// The detail behind the label, if there is one.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Degraded { reason } => Some(reason),
            _ => None,
        }
    }
}

type SchemaCache = std::collections::HashMap<
    kube::core::GroupVersionKind,
    (std::time::Instant, Arc<crate::schema::Schema>),
>;
type OpenApiGroupCache = std::collections::HashMap<
    String,
    (
        std::time::Instant,
        Arc<serde_json::Map<String, serde_json::Value>>,
    ),
>;

pub struct ClusterSession {
    id: ClusterId,
    /// The API server URL, which is what distinguishes two contexts that have
    /// confusingly similar names.
    server: String,
    /// The exact Kubernetes git version returned during connection, including vendor suffixes.
    version: String,
    client: Client,
    /// Writes surface 429/503/504 to the operation owner, which can distinguish
    /// a safe eviction retry from an ambiguous generated-name POST.
    write_client: Client,
    connection: crate::connection::ConnectionOptions,
    transport: crate::connection::Transport,
    pub(crate) local_config: Option<Arc<kube::config::Kubeconfig>>,
    pub(crate) disconnected: watch_channel::Sender<bool>,
    #[cfg(any(test, feature = "test-support"))]
    files_program: Option<std::path::PathBuf>,
    #[cfg(any(test, feature = "test-support"))]
    helm_program: Option<std::path::PathBuf>,
    runtime: tokio::runtime::Handle,
    discovery: Discovery,
    /// Filled in one kind at a time, as somebody opens them.
    printer_columns: Mutex<PrinterColumns>,
    schemas: Mutex<SchemaCache>,
    openapi_v3_index: Mutex<Option<(std::time::Instant, Arc<serde_json::Value>)>>,
    openapi_v3_groups: Mutex<OpenApiGroupCache>,
    /// Filled in one namespace at a time, as somebody looks at one.
    access: Mutex<Access>,
    /// Port forwards outlive whatever view started them, so they live here.
    forwards: Forwards,
    registry: Arc<Registry>,
    health: Arc<HealthState>,
}

impl ClusterSession {
    /// Isolated API fixture: never reads the user's kubeconfig or credentials.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_testing(id: ClusterId, server: String, kinds: Vec<crate::Kind>) -> Self {
        let runtime = tokio::runtime::Handle::current();
        let mut client_config = Config::new(server.parse().expect("fixture URL"));
        let client = Client::try_from(client_config.clone()).expect("fixture client");
        client_config.default_retry = false;
        let write_client = Client::try_from(client_config).expect("fixture write client");
        let health = Arc::new(HealthState::new(Health::Connected));
        let registry = Arc::new(Registry::new(
            client.clone(),
            runtime.clone(),
            health.clone(),
        ));
        let config = serde_json::from_value(serde_json::json!({"apiVersion":"v1","kind":"Config","clusters":[{"name":"fixture","cluster":{"server":server}}],"contexts":[{"name":id.context_name(),"context":{"cluster":"fixture","user":"fixture"}}],"users":[{"name":"fixture","user":{}}],"current-context":id.context_name()})).expect("fixture kubeconfig");
        let local_config = crate::sources::export::select(&config, id.context_name())
            .ok()
            .map(Arc::new);
        let transport = crate::connection::Transport::new(
            config,
            id.context_name(),
            crate::connection::Proxy::Direct,
        )
        .expect("isolated fixture transport");
        Self {
            id,
            server,
            version: "v1.37.0-fixture".into(),
            client,
            write_client,
            connection: crate::connection::ConnectionOptions::default(),
            transport,
            local_config,
            disconnected: watch_channel::channel(false).0,
            #[cfg(any(test, feature = "test-support"))]
            files_program: None,
            #[cfg(any(test, feature = "test-support"))]
            helm_program: None,
            runtime,
            discovery: Discovery::from_kinds(kinds),
            printer_columns: Mutex::new(PrinterColumns::default()),
            schemas: Mutex::default(),
            openapi_v3_index: Mutex::default(),
            openapi_v3_groups: Mutex::default(),
            access: Mutex::new(Access::default()),
            forwards: Forwards::default(),
            registry,
            health,
        }
    }

    /// Configures metrics on an isolated API fixture, without kubeconfig access.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_metrics_source(mut self, metrics: crate::connection::MetricsSource) -> Self {
        self.connection.metrics = metrics;
        self.connection.proxy = crate::connection::Proxy::Direct;
        self
    }
    /// Builds a client for a kubeconfig context and proves it can reach the
    /// API server.
    ///
    /// Must be awaited on the tokio runtime -- it authenticates, which for an
    /// `exec` context means running a subprocess, and it then makes a request.
    /// The runtime it runs on is the one every watch will use.
    pub async fn connect(id: ClusterId) -> Result<Self> {
        Self::connect_with(id, crate::connection::ConnectionOptions::default()).await
    }

    pub async fn connect_with(
        id: ClusterId,
        connection: crate::connection::ConnectionOptions,
    ) -> Result<Self> {
        let config =
            kube::config::Kubeconfig::read().map_err(|error| Error::connect(&id, &error))?;
        let context = id.context_name().to_string();
        Self::connect_config(id, context, config, connection).await
    }

    /// Uses the selected source snapshot for both the API client and kubectl.
    pub async fn connect_config(
        id: ClusterId,
        context: String,
        mut config_copy: kube::config::Kubeconfig,
        connection: crate::connection::ConnectionOptions,
    ) -> Result<Self> {
        connection.validate().map_err(|diagnosis| Error::Connect {
            context: id.to_string(),
            diagnosis,
        })?;
        let options = KubeConfigOptions {
            context: Some(context.clone()),
            ..Default::default()
        };

        let shell_path = crate::shell_env::path().await;
        crate::connection::apply_shell_path(&mut config_copy, &context, shell_path.as_deref());
        connection
            .proxy
            .prepare_kubeconfig(&mut config_copy, &context)
            .map_err(|diagnosis| Error::Connect {
                context: id.to_string(),
                diagnosis,
            })?;
        let local_config = crate::sources::export::select(&config_copy, &context)
            .ok()
            .map(Arc::new);
        let transport = crate::connection::Transport::new(
            config_copy.clone(),
            &context,
            connection.proxy.clone(),
        )
        .map_err(|diagnosis| Error::Connect {
            context: id.to_string(),
            diagnosis,
        })?;
        let mut config = Config::from_custom_kubeconfig(config_copy, &options)
            .await
            .map_err(|error| Error::connect(&id, &error))?;
        connection
            .proxy
            .apply(&mut config)
            .map_err(|diagnosis| Error::Connect {
                context: id.to_string(),
                diagnosis,
            })?;
        let server = config.cluster_url.to_string();

        let client =
            Client::try_from(config.clone()).map_err(|error| Error::connect(&id, &error))?;
        config.default_retry = false;
        let write_client = Client::try_from(config).map_err(|error| Error::connect(&id, &error))?;

        // Connecting has to mean something. Without this the first failure
        // surfaces as an empty table, attributed to the resource kind rather
        // than to the credentials or the network.
        let version = startup::read(&id, "version", || client.apiserver_version()).await?;

        // Part of connecting, not of opening the first view: a window that
        // cannot say what the cluster contains is not connected in any sense
        // the user cares about.
        let discovery = startup::read(&id, "discovery", || Discovery::load(&client)).await?;

        tracing::info!(
            context = %id,
            %server,
            version = %version.git_version,
            "connected"
        );

        let health = Arc::new(HealthState::new(Health::Connected));
        let runtime = tokio::runtime::Handle::current();
        let registry = Arc::new(Registry::new(
            client.clone(),
            runtime.clone(),
            health.clone(),
        ));

        Ok(Self {
            id,
            server,
            version: version.git_version,
            client,
            write_client,
            connection,
            transport,
            local_config,
            disconnected: watch_channel::channel(false).0,
            #[cfg(any(test, feature = "test-support"))]
            files_program: None,
            #[cfg(any(test, feature = "test-support"))]
            helm_program: None,
            runtime,
            discovery,
            printer_columns: Mutex::new(PrinterColumns::default()),
            schemas: Mutex::default(),
            openapi_v3_index: Mutex::default(),
            openapi_v3_groups: Mutex::default(),
            access: Mutex::new(Access::default()),
            forwards: Forwards::default(),
            registry,
            health,
        })
    }

    /// What this user may do in a namespace, cached with a TTL.
    ///
    /// `None` is the cluster scope. Never fails: a cluster that will not answer
    /// yields a permissive answer rather than a disabled interface, without
    /// permanently caching transient network errors. See [`crate::access`].
    pub async fn rules(self: Arc<Self>, namespace: Option<String>) -> Arc<Rules> {
        if let Some(known) = self
            .access
            .lock()
            .expect("access cache")
            .get(namespace.as_deref())
        {
            return known.clone();
        }

        match review_rules(&self.client, namespace.as_deref()).await {
            Ok(rules) => {
                let rules = Arc::new(rules);
                self.access
                    .lock()
                    .expect("access cache")
                    .insert(namespace, rules.clone());
                rules
            }
            Err(error) => {
                tracing::debug!(
                    namespace = ?namespace,
                    %error,
                    "could not read permissions; returning permissive fallback without caching"
                );
                Arc::new(Rules::incomplete())
            }
        }
    }

    /// Drops cached RBAC rules for one namespace (or all scopes when `None`).
    pub fn invalidate_rules(&self, namespace: Option<&str>) {
        self.access
            .lock()
            .expect("access cache")
            .invalidate(namespace);
    }

    /// Creates one manifest, checking permissions in its actual namespace.
    /// A dry run performs the same server validation without saving the object.
    pub async fn create(
        self: Arc<Self>,
        kind: Kind,
        manifest: Value,
        dry_run: bool,
    ) -> Result<DynamicObject> {
        let object = ops::prepare_create(&kind, manifest)?;
        let rules = self.clone().rules(object.metadata.namespace.clone()).await;
        if !kind.supports(crate::access::verbs::CREATE)
            || !rules.allows(
                crate::access::verbs::CREATE,
                &kind.resource.group,
                &kind.resource.plural,
            )
        {
            return Err(Error::CreateDenied {
                resource: kind.display_name(),
                scope: object
                    .metadata
                    .namespace
                    .clone()
                    .map(|namespace| format!("namespace {namespace}"))
                    .unwrap_or_else(|| "this cluster".into()),
            });
        }
        ops::create(&self.write_client, &kind.resource, &object, dry_run).await
    }

    /// Runs one write operation.
    ///
    /// Applying returns what the API server said, including a refusal; the
    /// others succeed or fail.
    pub async fn run(
        self: Arc<Self>,
        operation: Operation,
        resource: ApiResource,
        namespace: Option<String>,
        name: String,
        object: Option<Value>,
        force: bool,
    ) -> Result<Applied> {
        let namespace = namespace.as_deref();
        match operation {
            Operation::Workflow { action } => {
                let kind = self
                    .discovery()
                    .kinds()
                    .iter()
                    .find(|kind| kind.resource == resource)
                    .cloned()
                    .ok_or_else(|| Error::Manifest("Workflow source kind is unavailable".into()))?;
                let source = crate::workflow_ops::load(
                    self.clone(),
                    kind.clone(),
                    crate::ObjectRef {
                        namespace: namespace.map(str::to_owned),
                        name,
                    },
                    None,
                    action,
                )
                .await?;
                let plan = crate::workflow_ops::prepare(
                    self.clone(),
                    kind,
                    source,
                    action,
                    Default::default(),
                )
                .await?;
                Ok(Applied::Ok(Box::new(
                    crate::workflow_ops::execute(self, &plan).await?,
                )))
            }
            Operation::NodeCordon { .. } | Operation::NodeDrain => {
                if !resource.group.is_empty() || resource.kind != "Node" || namespace.is_some() {
                    return Err(Error::Manifest(
                        "Node maintenance requires a cluster-scoped Node".into(),
                    ));
                }
                let draining = operation == Operation::NodeDrain;
                let plan =
                    crate::node_maintenance::prepare(self.clone(), name, None, draining).await?;
                if let Operation::NodeCordon { unschedulable } = operation {
                    return Ok(Applied::Ok(Box::new(
                        crate::node_maintenance::cordon(self, &plan, unschedulable).await?,
                    )));
                }
                let (sender, _) = futures::channel::mpsc::unbounded();
                let node = plan.node.clone();
                let report = crate::node_maintenance::drain(
                    self.clone(),
                    plan,
                    Default::default(),
                    Default::default(),
                    sender,
                )
                .await?;
                if !report.complete() {
                    return Err(Error::Manifest(report.summary()));
                }
                Ok(Applied::Ok(Box::new(
                    self.get_object(resource, None, node).await?,
                )))
            }
            Operation::RunJob | Operation::CronJobSuspend { .. } => {
                let kind = self
                    .discovery()
                    .kinds()
                    .iter()
                    .find(|kind| kind.resource == resource)
                    .cloned()
                    .ok_or_else(|| Error::Manifest("source kind is unavailable".into()))?;
                let plan = crate::jobs::prepare(
                    self.clone(),
                    kind,
                    crate::ObjectRef {
                        namespace: namespace.map(str::to_owned),
                        name,
                    },
                    None,
                    operation,
                )
                .await?;
                Ok(Applied::Ok(Box::new(
                    crate::jobs::execute(self, &plan).await?,
                )))
            }
            Operation::Delete => {
                ops::delete(&self.client, &resource, namespace, &name).await?;
                Ok(Applied::Ok(Box::new(DynamicObject::new(&name, &resource))))
            }
            Operation::Restart => {
                let now = k8s_openapi::jiff::Timestamp::now().to_string();
                ops::restart(&self.client, &resource, namespace, &name, &now).await?;
                Ok(Applied::Ok(Box::new(DynamicObject::new(&name, &resource))))
            }
            Operation::Scale { replicas } => {
                ops::scale(&self.client, &resource, namespace, &name, replicas).await?;
                Ok(Applied::Ok(Box::new(DynamicObject::new(&name, &resource))))
            }
            Operation::Apply => {
                let object = object.ok_or_else(|| Error::Connect {
                    context: self.id.to_string(),
                    diagnosis: "apply needs an object".to_string(),
                })?;
                ops::apply(
                    &self.write_client,
                    &resource,
                    namespace,
                    &name,
                    &object,
                    force,
                    false,
                )
                .await
            }
        }
    }

    /// Delete selected objects with UID preconditions, reporting each result
    /// independently so one refusal does not hide the others.
    pub async fn delete_many(
        self: Arc<Self>,
        resource: ApiResource,
        targets: Vec<DeleteTarget>,
    ) -> Vec<(DeleteTarget, Result<()>)> {
        stream::iter(targets)
            .map(|target| {
                let client = self.client.clone();
                let resource = resource.clone();
                async move {
                    let result = ops::delete_with_uid(&client, &resource, &target).await;
                    (target, result)
                }
            })
            .buffer_unordered(8)
            .collect()
            .await
    }

    /// Per-namespace, per-name permission checks and one independent result per Deployment.
    pub async fn restart_many(
        self: Arc<Self>,
        resource: ApiResource,
        targets: Vec<DeleteTarget>,
    ) -> Vec<(DeleteTarget, Result<DynamicObject>)> {
        let now = k8s_openapi::jiff::Timestamp::now().to_string();
        stream::iter(targets).map(|target| {
            let session = self.clone();
            let resource = resource.clone();
            let now = now.clone();
            async move {
                let operation = async {
                    let rules = session.clone().rules(target.reference.namespace.clone()).await;
                    for verb in ["get", "patch"] {
                        if !rules.allows_named(verb, &resource.group, &resource.plural, &target.reference.name) {
                            return Err(Error::Manifest(format!("Forbidden: cannot {verb} resource \"{}\" in API group \"{}\" in the namespace \"{}\".", resource.plural, resource.group, target.reference.namespace.as_deref().unwrap_or_default())));
                        }
                    }
                    ops::restart_selected(&session.write_client, &resource, &target, &now).await
                };
                let result = tokio::time::timeout(std::time::Duration::from_secs(30), operation).await
                    .unwrap_or_else(|_| Err(Error::Manifest("Restart request timed out. Refresh the Deployment before retrying.".into())));
                (target, result)
            }
        }).buffer_unordered(4).collect().await
    }

    /// Executes the exact reviewed edit, without automatic mutation retries.
    pub async fn save_patch(
        self: Arc<Self>,
        resource: ApiResource,
        plan: crate::edit::Plan,
    ) -> Result<Applied> {
        plan.execute(&self.write_client, &resource).await
    }

    /// Triggers an Argo CD normal or hard refresh by patching the Application annotation.
    pub async fn refresh_argocd_application(
        self: Arc<Self>,
        resource: ApiResource,
        target: crate::ObjectRef,
        mode: crate::argocd::RefreshMode,
    ) -> Result<DynamicObject> {
        crate::argocd::refresh_application(&self.write_client, &resource, &target, mode).await
    }

    /// Triggers an Argo CD Sync operation by patching `.operation.sync` on the Application.
    pub async fn sync_argocd_application(
        self: Arc<Self>,
        resource: ApiResource,
        target: crate::ObjectRef,
        options: crate::argocd::SyncOptions,
    ) -> Result<DynamicObject> {
        crate::argocd::sync_application(&self.write_client, &resource, &target, &options).await
    }

    /// Opens a port forward. `local_port` of 0 asks for any free port.
    ///
    /// The forward belongs to the session, so it survives navigating away from
    /// the pod and switching to another cluster and back.
    pub async fn forward(
        self: Arc<Self>,
        namespace: String,
        pod: String,
        remote_port: u16,
        local_port: u16,
    ) -> Result<Forward> {
        self.forwards
            .open(
                self.client.clone(),
                &self.runtime,
                namespace,
                pod,
                remote_port,
                local_port,
            )
            .await
    }

    pub fn forwards(&self) -> Vec<Forward> {
        self.forwards.list()
    }

    /// Opens a persistent loopback listener for a logical Pod, Service or Deployment.
    pub async fn forward_target(
        self: Arc<Self>,
        target: crate::forward::Target,
        local_port: u16,
    ) -> Result<Forward> {
        self.forwards
            .open_target(self.client.clone(), &self.runtime, target, local_port)
            .await
    }

    pub fn close_forward(&self, id: ForwardId) {
        self.forwards.close(id);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_file_test_program(mut self, program: std::path::PathBuf) -> Self {
        self.files_program = Some(program);
        self
    }
    pub(crate) fn file_program(&self) -> &std::ffi::OsStr {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(program) = &self.files_program {
            return program.as_os_str();
        }
        std::ffi::OsStr::new("kubectl")
    }
    pub(crate) fn file_transport(&self) -> &crate::connection::Transport {
        &self.transport
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_helm_test_program(mut self, program: std::path::PathBuf) -> Self {
        self.helm_program = Some(program);
        self
    }

    pub(crate) fn helm_program(&self) -> std::path::PathBuf {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(program) = &self.helm_program {
            return program.clone();
        }
        if let Some(paths) = std::env::var_os("PATH") {
            for path in std::env::split_paths(&paths) {
                let program = path.join(if cfg!(windows) { "helm.exe" } else { "helm" });
                if program.is_file() {
                    return program;
                }
            }
        }
        for path in ["/opt/homebrew/bin/helm", "/usr/local/bin/helm"] {
            let path = std::path::PathBuf::from(path);
            if path.is_file() {
                return path;
            }
        }
        std::path::PathBuf::from("helm")
    }

    /// Runs a one-shot command in a container.
    pub async fn exec(
        self: Arc<Self>,
        namespace: String,
        pod: String,
        container: Option<String>,
        command: Vec<String>,
    ) -> Result<exec::Output> {
        exec::run_with_transport(
            &self.client,
            self.id.context_name(),
            &namespace,
            &pod,
            container.as_deref(),
            &command,
            &self.transport,
        )
        .await
    }

    pub fn local_terminal(
        &self,
        command: String,
        namespace: String,
        directory: std::path::PathBuf,
    ) -> (
        crate::Terminal,
        impl futures::Stream<Item = crate::TerminalEvent> + use<>,
    ) {
        crate::local_terminal::open(self, &self.runtime, command, namespace, directory)
    }

    pub fn terminal(
        &self,
        namespace: String,
        pod: String,
        container: Option<String>,
        command: Vec<String>,
    ) -> (
        crate::terminal::Terminal,
        impl futures::Stream<Item = crate::terminal::TerminalEvent> + use<>,
    ) {
        crate::terminal::attach_with_transport(
            self.client.clone(),
            &self.runtime,
            crate::terminal::Target {
                context: self.id.context_name().to_owned(),
                namespace,
                pod,
                container,
            },
            command,
            self.transport.clone(),
        )
    }

    /// CPU and memory for everything metrics-server knows about.
    ///
    /// Not cached: usage is the one thing here that is only interesting when
    /// it is current. The caller refreshes it on a timer.
    pub async fn metrics(self: Arc<Self>) -> Metrics {
        self.metrics_for(None).await
    }

    /// Reads metrics tailored to the active resource table so viewing Pods does
    /// not also list NodeMetrics (and single-namespace Pod tables query only
    /// that namespace), and viewing Nodes skips PodMetrics.
    pub async fn metrics_for(self: Arc<Self>, scope: Option<crate::MetricsScope>) -> Metrics {
        match &self.connection.metrics {
            crate::connection::MetricsSource::Kubernetes => match scope {
                Some(crate::MetricsScope::Pods(namespace)) => {
                    metrics::fetch_pods(&self.client, namespace.as_deref()).await
                }
                Some(crate::MetricsScope::Nodes) => metrics::fetch_nodes(&self.client).await,
                None => metrics::fetch(&self.client).await,
            },
            crate::connection::MetricsSource::Disabled => Metrics::default(),
            crate::connection::MetricsSource::Prometheus(config) => {
                match metrics::fetch_prometheus(&self.connection.proxy, config).await {
                    Ok(metrics) => metrics,
                    Err(error) => {
                        tracing::warn!(context=%self.id, %error, "metrics source failed");
                        Metrics::default()
                    }
                }
            }
        }
    }

    /// The dashboard reports missing metrics explicitly, unlike quiet table columns.
    pub async fn metrics_report(&self) -> metrics::Report {
        match &self.connection.metrics {
            crate::connection::MetricsSource::Kubernetes => {
                metrics::fetch_report(&self.client).await
            }
            crate::connection::MetricsSource::Disabled => metrics::Report {
                error: Some("Metrics are disabled in cluster settings.".into()),
                ..Default::default()
            },
            crate::connection::MetricsSource::Prometheus(config) => {
                match metrics::fetch_prometheus(&self.connection.proxy, config).await {
                    Ok(metrics) => metrics::Report {
                        metrics,
                        error: None,
                    },
                    Err(error) => metrics::Report {
                        error: Some(error),
                        ..Default::default()
                    },
                }
            }
        }
    }

    pub fn connection_options(&self) -> &crate::connection::ConnectionOptions {
        &self.connection
    }

    /// Helm releases, newest revision of each.
    pub async fn helm_releases(self: Arc<Self>, namespace: Option<String>) -> Result<Vec<Release>> {
        helm::list(&self.client, namespace.as_deref()).await
    }

    /// Follows a pod's logs. The returned stream is a channel, safe to poll
    /// from the foreground thread.
    pub fn follow_logs(
        &self,
        namespace: String,
        pod: String,
        options: LogOptions,
    ) -> impl futures::Stream<Item = LogEvent> + use<> {
        crate::logs::follow(self.client.clone(), namespace, pod, options, &self.runtime)
    }

    /// Show this Pod's recent tail while backfilling older lines independently.
    pub fn follow_recent_logs(
        &self,
        namespace: String,
        pod: String,
        options: LogOptions,
    ) -> impl futures::Stream<Item = LogEvent> + use<> {
        crate::logs::spawn_follow(
            self.client.clone(),
            namespace,
            pod,
            options,
            &self.runtime,
            true,
        )
    }

    /// Save the selected container's complete available log snapshot.
    pub async fn download_logs(
        self: Arc<Self>,
        namespace: String,
        pod: String,
        options: LogOptions,
        path: std::path::PathBuf,
    ) -> Result<u64, String> {
        crate::logs::download(self.client.clone(), namespace, pod, options, path).await
    }

    pub(crate) fn cached_openapi_v3_index(&self, reload: bool) -> Option<Arc<serde_json::Value>> {
        if reload {
            return None;
        }
        let guard = self
            .openapi_v3_index
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|(fetched, _)| fetched.elapsed() < std::time::Duration::from_secs(300))
            .map(|(_, index)| index.clone())
    }

    pub(crate) fn cache_openapi_v3_index(&self, index: Arc<serde_json::Value>) {
        *self
            .openapi_v3_index
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(), index));
    }

    pub(crate) fn cached_openapi_v3_group(
        &self,
        group_path: &str,
    ) -> Option<Arc<serde_json::Map<String, serde_json::Value>>> {
        let guard = self
            .openapi_v3_groups
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard
            .get(group_path)
            .filter(|(fetched, _)| fetched.elapsed() < std::time::Duration::from_secs(300))
            .map(|(_, defs)| defs.clone())
    }

    pub(crate) fn cache_openapi_v3_group(
        &self,
        group_path: String,
        definitions: Arc<serde_json::Map<String, serde_json::Value>>,
    ) {
        self.openapi_v3_groups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(group_path, (std::time::Instant::now(), definitions));
    }

    /// The underlying client, for the operations in [`crate::ops`].
    /// Schemas are scoped to this connected server and API version. A short
    /// cache avoids reloading large OpenAPI documents for every object of a kind.
    pub async fn schema(
        &self,
        resource: &ApiResource,
        reload: bool,
    ) -> std::result::Result<Arc<crate::schema::Schema>, String> {
        let gvk =
            kube::core::GroupVersionKind::gvk(&resource.group, &resource.version, &resource.kind);
        if !reload
            && let Some((fetched, schema)) = self.schemas.lock().expect("schema cache").get(&gvk)
            && fetched.elapsed() < std::time::Duration::from_secs(300)
        {
            return Ok(schema.clone());
        }
        let schema = crate::schema::load_with_reload(self, resource, reload).await?;
        self.schemas
            .lock()
            .expect("schema cache")
            .insert(gvk, (std::time::Instant::now(), schema.clone()));
        Ok(schema)
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub(crate) fn write_client(&self) -> &Client {
        &self.write_client
    }

    /// Everything this cluster can show.
    pub fn discovery(&self) -> &Discovery {
        &self.discovery
    }

    /// Reads one object in full.
    ///
    /// The store deliberately holds slimmed objects -- `managedFields` alone is
    /// often larger than everything else -- so anything that wants the real
    /// manifest, which in practice means the YAML pane, has to ask for it
    /// again. One object at a time is cheap; keeping every object whole is not.
    pub async fn get_object(
        self: Arc<Self>,
        resource: ApiResource,
        namespace: Option<String>,
        name: String,
    ) -> Result<DynamicObject> {
        let api: Api<DynamicObject> = match &namespace {
            Some(namespace) => Api::namespaced_with(self.client.clone(), namespace, &resource),
            None => Api::all_with(self.client.clone(), &resource),
        };
        Ok(api.get(&name).await?)
    }

    /// A paginated snapshot with the exact same selectors as a subscription.
    pub async fn list_objects(self: Arc<Self>, key: WatchKey) -> Result<Vec<Arc<DynamicObject>>> {
        crate::watch::snapshot(self.client.clone(), key).await
    }

    /// Returns a snapshot from an already-listed, healthy watch when available.
    pub fn cached_objects(&self, key: &WatchKey) -> Option<Vec<Arc<DynamicObject>>> {
        self.registry.cached_objects(key)
    }

    /// The `additionalPrinterColumns` a kind publishes for itself.
    ///
    /// Read from the CRD the first time a kind is opened and remembered after
    /// that, including the very common answer of "there are none".
    pub async fn printer_columns(self: Arc<Self>, resource: ApiResource) -> Option<Arc<Value>> {
        let gvk =
            kube::core::GroupVersionKind::gvk(&resource.group, &resource.version, &resource.kind);

        // Scoped so that no lock is held across the request below.
        if let Some(known) = self
            .printer_columns
            .lock()
            .expect("printer column cache")
            .get(&gvk)
        {
            return known.cloned();
        }

        let columns = fetch_printer_columns(&self.client, &resource).await;
        self.printer_columns
            .lock()
            .expect("printer column cache")
            .insert(gvk, columns.clone());
        columns
    }

    pub fn id(&self) -> &ClusterId {
        &self.id
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Observes the connection's health. The current value is available
    /// immediately; `changed()` waits for the next one.
    pub fn health(&self) -> watch_channel::Receiver<Health> {
        self.health.sender.subscribe()
    }

    /// Starts receiving one kind's objects. See [`Subscription`].
    pub fn subscribe(&self, key: WatchKey) -> Subscription {
        self.registry.subscribe(key)
    }

    /// End the session's persistent network work even if an in-flight read
    /// still holds an Arc. A reconnect must build a fresh session.
    pub fn disconnect(&self) {
        self.disconnected.send_replace(true);
        self.registry.stop_all();
        self.forwards.stop_all();
    }

    /// How many watches this session is running. Shown in the status bar, and
    /// the thing to assert on when checking that a context switch cleaned up.
    pub fn active_watches(&self) -> usize {
        self.registry.active()
    }

    /// Details behind the status bar count, without creating any watches.
    pub fn watches(&self) -> Vec<crate::watch::WatchSummary> {
        self.registry.summaries()
    }
}

impl Drop for ClusterSession {
    fn drop(&mut self) {
        // Dropping the registry drops every `WatchHandle`, and each of those
        // aborts its task. Nothing outlives the session it belongs to.
        tracing::info!(
            context = %self.id,
            watches = self.registry.active(),
            "disconnecting"
        );
    }
}

/// The health of one session, as reported by everything running under it.
///
/// A session is degraded while any of its watches is failing, and recovers when
/// the last of them does. Counting rather than latching matters because a watch
/// that fails for its own reasons -- a kind the user cannot list -- must not
/// leave the whole cluster looking broken once the user navigates away from it.
pub(crate) struct HealthState {
    sender: watch_channel::Sender<Health>,
    failing: AtomicUsize,
}

impl HealthState {
    pub(crate) fn new(initial: Health) -> Self {
        Self {
            sender: watch_channel::Sender::new(initial),
            failing: AtomicUsize::new(0),
        }
    }

    /// A reporter for one watch. `what` is the watch's description, which is
    /// what the user sees as the reason.
    pub(crate) fn reporter(state: &Arc<Self>, what: String) -> WatchReporter {
        WatchReporter {
            state: state.clone(),
            what,
            failing: false,
        }
    }

    fn enter_failure(&self, reason: String) {
        self.failing.fetch_add(1, Ordering::SeqCst);
        self.sender.send_replace(Health::Degraded { reason });
    }

    fn leave_failure(&self) {
        if self.failing.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.sender.send_replace(Health::Connected);
        }
    }
}

/// One watch's view of the session's health.
///
/// Holds whether *this* watch is currently failing, so that a watch retrying in
/// a tight loop counts once rather than once per attempt.
pub(crate) struct WatchReporter {
    state: Arc<HealthState>,
    what: String,
    failing: bool,
}

impl WatchReporter {
    pub(crate) fn healthy(&mut self) {
        if std::mem::replace(&mut self.failing, false) {
            tracing::info!(watch = %self.what, "watch recovered");
            self.state.leave_failure();
        }
    }

    pub(crate) fn failed(&mut self, error: &watcher::Error) {
        if self.failing {
            // Already counted. `watcher` retries continuously, so this is the
            // common path while a cluster is unreachable.
            tracing::debug!(watch = %self.what, %error, "watch still failing");
            return;
        }

        tracing::warn!(watch = %self.what, %error, "watch failed");
        self.failing = true;
        self.state.enter_failure(format!("{}: {error}", self.what));
    }
}

impl Drop for WatchReporter {
    fn drop(&mut self) {
        // A watch can be aborted mid-failure. Without this the session would
        // stay degraded because of a watch that no longer exists.
        if self.failing {
            self.state.leave_failure();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Arc<HealthState> {
        Arc::new(HealthState::new(Health::Connected))
    }

    fn error() -> watcher::Error {
        watcher::Error::NoResourceVersion
    }

    #[test]
    fn one_failing_watch_degrades_the_session() {
        let state = state();
        let health = state.sender.subscribe();
        let mut pods = HealthState::reporter(&state, "Pod".into());

        pods.failed(&error());
        assert_eq!(health.borrow().label(), "Degraded");
        assert!(health.borrow().reason().unwrap().starts_with("Pod: "));

        pods.healthy();
        assert_eq!(*health.borrow(), Health::Connected);
    }

    /// A watch retrying in a loop reports every attempt. Counting each one
    /// would leave the session permanently degraded after it recovered.
    #[test]
    fn repeated_failures_from_one_watch_count_once() {
        let state = state();
        let health = state.sender.subscribe();
        let mut pods = HealthState::reporter(&state, "Pod".into());

        pods.failed(&error());
        pods.failed(&error());
        pods.failed(&error());
        pods.healthy();

        assert_eq!(*health.borrow(), Health::Connected);
    }

    /// The session recovers only once every failing watch has.
    #[test]
    fn the_session_recovers_with_the_last_watch() {
        let state = state();
        let health = state.sender.subscribe();
        let mut pods = HealthState::reporter(&state, "Pod".into());
        let mut nodes = HealthState::reporter(&state, "Node".into());

        pods.failed(&error());
        nodes.failed(&error());

        pods.healthy();
        assert_eq!(health.borrow().label(), "Degraded");

        nodes.healthy();
        assert_eq!(*health.borrow(), Health::Connected);
    }

    /// Navigating away aborts a watch wherever it happens to be, including in
    /// the middle of failing.
    #[test]
    fn dropping_a_failing_watch_clears_its_failure() {
        let state = state();
        let health = state.sender.subscribe();

        let mut pods = HealthState::reporter(&state, "Pod".into());
        pods.failed(&error());
        assert_eq!(health.borrow().label(), "Degraded");

        drop(pods);
        assert_eq!(*health.borrow(), Health::Connected);
    }
}
