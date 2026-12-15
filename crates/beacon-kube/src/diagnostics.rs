//! On-demand cluster health diagnostics.
//!
//! Scans the selected namespace scope (or the whole cluster) with bounded
//! concurrency, reusing healthy live watch caches when available and degrading
//! gracefully when RBAC denies individual resource kinds. Every finding is
//! deterministic, backed by factual evidence from Kubernetes objects, and
//! points directly to the offending object and most relevant detail tab.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use futures::{StreamExt as _, stream};
use k8s_openapi::jiff::Timestamp;
use serde_json::Value;

use crate::{
    ClusterSession, DynamicObject, ObjectRef, WatchKey,
    config_refs::{self, ConfigurationKind},
};

/// Maximum concurrent list requests issued during a diagnostic scan.
const SCAN_CONCURRENCY: usize = 6;
/// Per-request timeout so one stalled API group cannot block the entire scan.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Grace window for newly created workloads and PVCs before flagging unavailability.
const WORKLOAD_GRACE_SECS: i64 = 60;
/// Grace window for newly created Pending pods with no explicit scheduling failure.
const POD_PENDING_GRACE_SECS: i64 = 120;

const UNHEALTHY_WAITING_REASONS: &[&str] = &[
    "CrashLoopBackOff",
    "ImagePullBackOff",
    "ErrImagePull",
    "CreateContainerConfigError",
    "CreateContainerError",
    "InvalidImageName",
    "RunContainerError",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Critical,
    Warning,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Config,
    Network,
    Workload,
    Storage,
    Rbac,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetTab {
    Overview,
    Configuration,
    Network,
    Events,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkipReason {
    Forbidden,
    Unavailable,
    Timeout,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedResource {
    pub group: String,
    pub kind: String,
    pub reason: SkipReason,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    MissingConfigRef {
        config_kind: ConfigurationKind,
        name: String,
        via: String,
        field: String,
    },
    MissingConfigKey {
        config_kind: ConfigurationKind,
        name: String,
        key: String,
        via: String,
        field: String,
    },
    ServiceWithoutReadyEndpoints {
        selector: String,
        total_endpoints: usize,
    },
    IngressMissingService {
        route: String,
        service: String,
    },
    IngressPortMismatch {
        route: String,
        service: String,
        port: String,
    },
    IngressMissingTlsSecret {
        secret: String,
        hosts: String,
    },
    PodContainerProblem {
        reason: String,
        container: String,
        restarts: i64,
    },
    PodPending {
        reason: String,
        message: Option<String>,
    },
    WorkloadUnavailable {
        ready: i64,
        desired: i64,
    },
    PvcMissingStorageClass {
        storage_class: String,
    },
    PvcPending {
        storage_class: Option<String>,
    },
    MissingServiceAccount {
        service_account: String,
    },
    BrokenRoleRef {
        role_kind: String,
        role_name: String,
    },
}

impl Issue {
    /// Concise English summary for headless consumers, logs, and tests.
    pub fn summary(&self) -> String {
        match self {
            Self::MissingConfigRef {
                config_kind, name, ..
            } => format!("Missing {} {name}", config_kind.name()),
            Self::MissingConfigKey {
                config_kind,
                name,
                key,
                ..
            } => format!("Missing key {key} in {} {name}", config_kind.name()),
            Self::ServiceWithoutReadyEndpoints { .. } => {
                "Service has no ready endpoints".to_string()
            }
            Self::IngressMissingService { service, .. } => {
                format!("Ingress references missing Service {service}")
            }
            Self::IngressPortMismatch { service, port, .. } => {
                format!("Ingress backend port {port} does not match Service {service}")
            }
            Self::IngressMissingTlsSecret { secret, .. } => {
                format!("Ingress references missing TLS Secret {secret}")
            }
            Self::PodContainerProblem {
                reason, container, ..
            } => format!("Container {container} in {reason}"),
            Self::PodPending { reason, .. } => format!("Pod pending ({reason})"),
            Self::WorkloadUnavailable { ready, desired } => {
                format!("Replicas unavailable ({ready}/{desired} ready)")
            }
            Self::PvcMissingStorageClass { storage_class } => {
                format!("PVC references missing StorageClass {storage_class}")
            }
            Self::PvcPending { .. } => "PVC is pending".to_string(),
            Self::MissingServiceAccount { service_account } => {
                format!("Missing ServiceAccount {service_account}")
            }
            Self::BrokenRoleRef {
                role_kind,
                role_name,
            } => format!("Binding references missing {role_kind} {role_name}"),
        }
    }

    /// Verbatim Kubernetes evidence (names, JSON paths, selectors, or reasons).
    pub fn evidence(&self) -> String {
        match self {
            Self::MissingConfigRef { via, field, .. }
            | Self::MissingConfigKey { via, field, .. } => format!("{via} · {field}"),
            Self::ServiceWithoutReadyEndpoints {
                selector,
                total_endpoints,
            } => {
                if *total_endpoints == 0 {
                    format!("selector: {selector}")
                } else {
                    format!("selector: {selector} · 0/{total_endpoints} ready")
                }
            }
            Self::IngressMissingService { route, service } => format!("{route} → {service}"),
            Self::IngressPortMismatch {
                route,
                service,
                port,
            } => format!("{route} → {service}:{port}"),
            Self::IngressMissingTlsSecret { secret, hosts } => {
                if hosts.is_empty() {
                    secret.clone()
                } else {
                    format!("{hosts} · {secret}")
                }
            }
            Self::PodContainerProblem {
                reason,
                container,
                restarts,
            } => {
                if *restarts > 0 {
                    format!("{container} · {reason} · restarts={restarts}")
                } else {
                    format!("{container} · {reason}")
                }
            }
            Self::PodPending { reason, message } => match message {
                Some(message) if !message.is_empty() => format!("{reason}: {message}"),
                _ => reason.clone(),
            },
            Self::WorkloadUnavailable { ready, desired } => format!("{ready}/{desired}"),
            Self::PvcMissingStorageClass { storage_class } => storage_class.clone(),
            Self::PvcPending { storage_class } => storage_class.clone().unwrap_or_default(),
            Self::MissingServiceAccount { service_account } => service_account.clone(),
            Self::BrokenRoleRef {
                role_kind,
                role_name,
            } => format!("{role_kind}/{role_name}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub id: String,
    pub severity: Severity,
    pub category: Category,
    pub issue: Issue,
    pub resource_group: String,
    pub resource_kind: String,
    pub target: ObjectRef,
    pub target_tab: TargetTab,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub skipped: Vec<SkippedResource>,
    pub scanned_objects: usize,
    pub scanned_at: Timestamp,
}

impl Report {
    pub fn count_by_severity(&self, severity: Severity) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .count()
    }

    pub fn count_by_category(&self, category: Category) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.category == category)
            .count()
    }
}

/// Resource snapshots collected for a diagnostic pass.
/// `None` means the resource kind was skipped (403, unavailable, or error), so
/// rules that require checking absence against that collection stay silent.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub pods: Option<Vec<Arc<DynamicObject>>>,
    pub deployments: Option<Vec<Arc<DynamicObject>>>,
    pub stateful_sets: Option<Vec<Arc<DynamicObject>>>,
    pub daemon_sets: Option<Vec<Arc<DynamicObject>>>,
    pub jobs: Option<Vec<Arc<DynamicObject>>>,
    pub cron_jobs: Option<Vec<Arc<DynamicObject>>>,
    pub config_maps: Option<Vec<Arc<DynamicObject>>>,
    pub secrets: Option<Vec<Arc<DynamicObject>>>,
    pub services: Option<Vec<Arc<DynamicObject>>>,
    pub endpoint_slices: Option<Vec<Arc<DynamicObject>>>,
    pub ingresses: Option<Vec<Arc<DynamicObject>>>,
    pub pvcs: Option<Vec<Arc<DynamicObject>>>,
    pub storage_classes: Option<Vec<Arc<DynamicObject>>>,
    pub service_accounts: Option<Vec<Arc<DynamicObject>>>,
    pub roles: Option<Vec<Arc<DynamicObject>>>,
    pub role_bindings: Option<Vec<Arc<DynamicObject>>>,
    pub cluster_roles: Option<Vec<Arc<DynamicObject>>>,
    pub cluster_role_bindings: Option<Vec<Arc<DynamicObject>>>,
    pub skipped: Vec<SkippedResource>,
}

#[derive(Clone, Copy)]
struct ResourceSpec {
    group: &'static str,
    kind: &'static str,
    cluster_scoped: bool,
    cluster_wide_only: bool,
}

const RESOURCES: &[ResourceSpec] = &[
    ResourceSpec {
        group: "",
        kind: "Pod",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "apps",
        kind: "Deployment",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "apps",
        kind: "StatefulSet",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "apps",
        kind: "DaemonSet",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "batch",
        kind: "Job",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "batch",
        kind: "CronJob",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "",
        kind: "ConfigMap",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "",
        kind: "Secret",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "",
        kind: "Service",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "discovery.k8s.io",
        kind: "EndpointSlice",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "networking.k8s.io",
        kind: "Ingress",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "",
        kind: "PersistentVolumeClaim",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "storage.k8s.io",
        kind: "StorageClass",
        cluster_scoped: true,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "",
        kind: "ServiceAccount",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "rbac.authorization.k8s.io",
        kind: "Role",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "rbac.authorization.k8s.io",
        kind: "RoleBinding",
        cluster_scoped: false,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "rbac.authorization.k8s.io",
        kind: "ClusterRole",
        cluster_scoped: true,
        cluster_wide_only: false,
    },
    ResourceSpec {
        group: "rbac.authorization.k8s.io",
        kind: "ClusterRoleBinding",
        cluster_scoped: true,
        cluster_wide_only: true,
    },
];

/// Runs an on-demand diagnostic scan for `namespaces` (empty = all namespaces).
/// When `force_refresh` is false, healthy live watch caches are reused to avoid
/// redundant list traffic against the API server.
pub async fn scan(
    session: Arc<ClusterSession>,
    namespaces: Vec<String>,
    force_refresh: bool,
) -> Report {
    let cluster_wide = namespaces.is_empty();
    let specs: Vec<ResourceSpec> = RESOURCES
        .iter()
        .copied()
        .filter(|spec| cluster_wide || !spec.cluster_wide_only)
        .collect();

    let fetched: Vec<_> = stream::iter(specs)
        .map(|spec| {
            let session = session.clone();
            let namespaces = namespaces.clone();
            async move {
                let result = fetch_resource(session, spec, &namespaces, force_refresh).await;
                (spec, result)
            }
        })
        .buffer_unordered(SCAN_CONCURRENCY)
        .collect()
        .await;

    let mut snapshot = Snapshot::default();
    for (spec, result) in fetched {
        match result {
            Ok(objects) => match (spec.group, spec.kind) {
                ("", "Pod") => snapshot.pods = Some(objects),
                ("apps", "Deployment") => snapshot.deployments = Some(objects),
                ("apps", "StatefulSet") => snapshot.stateful_sets = Some(objects),
                ("apps", "DaemonSet") => snapshot.daemon_sets = Some(objects),
                ("batch", "Job") => snapshot.jobs = Some(objects),
                ("batch", "CronJob") => snapshot.cron_jobs = Some(objects),
                ("", "ConfigMap") => snapshot.config_maps = Some(objects),
                ("", "Secret") => snapshot.secrets = Some(objects),
                ("", "Service") => snapshot.services = Some(objects),
                ("discovery.k8s.io", "EndpointSlice") => snapshot.endpoint_slices = Some(objects),
                ("networking.k8s.io", "Ingress") => snapshot.ingresses = Some(objects),
                ("", "PersistentVolumeClaim") => snapshot.pvcs = Some(objects),
                ("storage.k8s.io", "StorageClass") => snapshot.storage_classes = Some(objects),
                ("", "ServiceAccount") => snapshot.service_accounts = Some(objects),
                ("rbac.authorization.k8s.io", "Role") => snapshot.roles = Some(objects),
                ("rbac.authorization.k8s.io", "RoleBinding") => {
                    snapshot.role_bindings = Some(objects)
                }
                ("rbac.authorization.k8s.io", "ClusterRole") => {
                    snapshot.cluster_roles = Some(objects)
                }
                ("rbac.authorization.k8s.io", "ClusterRoleBinding") => {
                    snapshot.cluster_role_bindings = Some(objects)
                }
                _ => {}
            },
            Err(skipped) => snapshot.skipped.push(skipped),
        }
    }

    snapshot.skipped.sort_by(|a, b| {
        a.reason
            .cmp(&b.reason)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.group.cmp(&b.group))
    });

    analyze(&snapshot, Timestamp::now())
}

async fn fetch_resource(
    session: Arc<ClusterSession>,
    spec: ResourceSpec,
    namespaces: &[String],
    force_refresh: bool,
) -> Result<Vec<Arc<DynamicObject>>, SkippedResource> {
    let Some(kind) = session
        .discovery()
        .kinds()
        .iter()
        .find(|k| {
            k.resource.group == spec.group && k.resource.kind == spec.kind && k.supports("list")
        })
        .cloned()
    else {
        return Err(SkippedResource {
            group: spec.group.into(),
            kind: spec.kind.into(),
            reason: SkipReason::Unavailable,
            message: format!("{} is not served by this cluster.", spec.kind),
        });
    };

    let scopes: Vec<Option<String>> = if spec.cluster_scoped || namespaces.is_empty() {
        vec![None]
    } else {
        namespaces.iter().cloned().map(Some).collect()
    };

    let mut all_objects = Vec::new();
    for namespace in scopes {
        let key = WatchKey::all(kind.resource.clone()).in_namespace(namespace);
        if !force_refresh && let Some(cached) = session.cached_objects(&key) {
            all_objects.extend(cached);
            continue;
        }
        match tokio::time::timeout(REQUEST_TIMEOUT, session.clone().list_objects(key)).await {
            Ok(Ok(objects)) => all_objects.extend(objects),
            Ok(Err(error)) => {
                let reason = if error.is_forbidden() {
                    SkipReason::Forbidden
                } else {
                    SkipReason::Failed
                };
                return Err(SkippedResource {
                    group: spec.group.into(),
                    kind: spec.kind.into(),
                    reason,
                    message: error.user_message(),
                });
            }
            Err(_) => {
                return Err(SkippedResource {
                    group: spec.group.into(),
                    kind: spec.kind.into(),
                    reason: SkipReason::Timeout,
                    message: format!("Listing {} timed out.", spec.kind),
                });
            }
        }
    }
    Ok(all_objects)
}

/// Pure, deterministic diagnostic analysis over a collected [`Snapshot`].
pub fn analyze(snapshot: &Snapshot, now: Timestamp) -> Report {
    let mut findings = Vec::new();

    let config_maps = snapshot.config_maps.as_deref().map(index_by_ref);
    let secrets = snapshot.secrets.as_deref().map(index_by_ref);
    let services = snapshot.services.as_deref().map(index_by_ref);
    let storage_classes = snapshot.storage_classes.as_deref().map(index_names);
    let service_accounts = snapshot.service_accounts.as_deref().map(index_by_ref);
    let roles = snapshot.roles.as_deref().map(index_by_ref);
    let cluster_roles = snapshot.cluster_roles.as_deref().map(index_names);

    check_config_and_service_accounts(
        snapshot,
        config_maps.as_ref(),
        secrets.as_ref(),
        service_accounts.as_ref(),
        &mut findings,
    );
    check_services(
        snapshot.services.as_deref(),
        snapshot.endpoint_slices.as_deref(),
        &mut findings,
    );
    check_ingresses(
        snapshot.ingresses.as_deref(),
        services.as_ref(),
        secrets.as_ref(),
        &mut findings,
    );
    check_pods(snapshot.pods.as_deref(), now, &mut findings);
    check_workloads(snapshot, now, &mut findings);
    check_pvcs(
        snapshot.pvcs.as_deref(),
        storage_classes.as_ref(),
        now,
        &mut findings,
    );
    check_rbac_bindings(
        snapshot.role_bindings.as_deref(),
        snapshot.cluster_role_bindings.as_deref(),
        roles.as_ref(),
        cluster_roles.as_ref(),
        &mut findings,
    );

    findings.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.category.cmp(&b.category))
            .then_with(|| a.target.namespace.cmp(&b.target.namespace))
            .then_with(|| a.target.name.cmp(&b.target.name))
            .then_with(|| a.resource_kind.cmp(&b.resource_kind))
            .then_with(|| a.id.cmp(&b.id))
    });

    let scanned_objects = [
        snapshot.pods.as_deref(),
        snapshot.deployments.as_deref(),
        snapshot.stateful_sets.as_deref(),
        snapshot.daemon_sets.as_deref(),
        snapshot.jobs.as_deref(),
        snapshot.cron_jobs.as_deref(),
        snapshot.config_maps.as_deref(),
        snapshot.secrets.as_deref(),
        snapshot.services.as_deref(),
        snapshot.endpoint_slices.as_deref(),
        snapshot.ingresses.as_deref(),
        snapshot.pvcs.as_deref(),
        snapshot.storage_classes.as_deref(),
        snapshot.service_accounts.as_deref(),
        snapshot.roles.as_deref(),
        snapshot.role_bindings.as_deref(),
        snapshot.cluster_roles.as_deref(),
        snapshot.cluster_role_bindings.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(<[Arc<DynamicObject>]>::len)
    .sum();

    Report {
        findings,
        skipped: snapshot.skipped.clone(),
        scanned_objects,
        scanned_at: now,
    }
}

fn index_by_ref(objects: &[Arc<DynamicObject>]) -> HashMap<ObjectRef, &Arc<DynamicObject>> {
    objects
        .iter()
        .map(|object| (ObjectRef::of(object), object))
        .collect()
}

fn index_names(objects: &[Arc<DynamicObject>]) -> HashSet<String> {
    objects
        .iter()
        .filter_map(|object| object.metadata.name.clone())
        .collect()
}

fn age_secs(object: &DynamicObject, now: Timestamp) -> Option<i64> {
    let created = object.metadata.creation_timestamp.as_ref()?.0;
    Some(now.duration_since(created).as_secs())
}

fn has_controller_owner(object: &DynamicObject) -> bool {
    object
        .metadata
        .owner_references
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|owner| owner.controller == Some(true))
}

fn check_config_and_service_accounts(
    snapshot: &Snapshot,
    config_maps: Option<&HashMap<ObjectRef, &Arc<DynamicObject>>>,
    secrets: Option<&HashMap<ObjectRef, &Arc<DynamicObject>>>,
    service_accounts: Option<&HashMap<ObjectRef, &Arc<DynamicObject>>>,
    findings: &mut Vec<Finding>,
) {
    let consumer_groups = [
        ("apps", "Deployment", snapshot.deployments.as_deref()),
        ("apps", "StatefulSet", snapshot.stateful_sets.as_deref()),
        ("apps", "DaemonSet", snapshot.daemon_sets.as_deref()),
        ("batch", "Job", snapshot.jobs.as_deref()),
        ("batch", "CronJob", snapshot.cron_jobs.as_deref()),
        ("", "Pod", snapshot.pods.as_deref()),
    ];

    for (group, kind, objects) in consumer_groups {
        let Some(objects) = objects else {
            continue;
        };
        for object in objects {
            if kind == "Pod"
                && (has_controller_owner(object)
                    || object.metadata.deletion_timestamp.is_some()
                    || matches!(
                        object.data.pointer("/status/phase").and_then(Value::as_str),
                        Some("Succeeded")
                    ))
            {
                continue;
            }
            let target = ObjectRef::of(object);
            let mut seen_refs = BTreeSet::new();
            for reference in config_refs::references(group, kind, object) {
                if reference.optional {
                    continue;
                }
                let catalog = match reference.kind {
                    ConfigurationKind::ConfigMap => config_maps,
                    ConfigurationKind::Secret => secrets,
                };
                let Some(catalog) = catalog else {
                    continue;
                };
                let dedup = (
                    reference.kind,
                    reference.name.clone(),
                    reference.key.clone(),
                    reference.field.clone(),
                );
                if !seen_refs.insert(dedup) {
                    continue;
                }
                let ref_target = reference.target(target.namespace.clone());
                match catalog.get(&ref_target) {
                    None => findings.push(Finding {
                        id: format!(
                            "config-missing:{kind}:{target}:{}:{}:{}",
                            reference.kind.name(),
                            reference.name,
                            reference.field
                        ),
                        severity: Severity::Critical,
                        category: Category::Config,
                        issue: Issue::MissingConfigRef {
                            config_kind: reference.kind,
                            name: reference.name,
                            via: reference.via,
                            field: reference.field,
                        },
                        resource_group: group.into(),
                        resource_kind: kind.into(),
                        target: target.clone(),
                        target_tab: TargetTab::Configuration,
                    }),
                    Some(found) if reference.missing_key(found) => {
                        if let Some(key) = reference.key {
                            findings.push(Finding {
                                id: format!(
                                    "config-key-missing:{kind}:{target}:{}:{}:{key}:{}",
                                    reference.kind.name(),
                                    reference.name,
                                    reference.field
                                ),
                                severity: Severity::Critical,
                                category: Category::Config,
                                issue: Issue::MissingConfigKey {
                                    config_kind: reference.kind,
                                    name: reference.name,
                                    key,
                                    via: reference.via,
                                    field: reference.field,
                                },
                                resource_group: group.into(),
                                resource_kind: kind.into(),
                                target: target.clone(),
                                target_tab: TargetTab::Configuration,
                            });
                        }
                    }
                    Some(_) => {}
                }
            }

            if let Some(service_accounts) = service_accounts
                && let Some(sa_name) = pod_service_account_name(group, kind, object)
            {
                let sa_ref = ObjectRef::new(target.namespace.clone(), sa_name);
                if !service_accounts.contains_key(&sa_ref) {
                    findings.push(Finding {
                        id: format!("rbac-missing-sa:{kind}:{target}:{sa_name}"),
                        severity: Severity::Critical,
                        category: Category::Rbac,
                        issue: Issue::MissingServiceAccount {
                            service_account: sa_name.to_owned(),
                        },
                        resource_group: group.into(),
                        resource_kind: kind.into(),
                        target: target.clone(),
                        target_tab: TargetTab::Overview,
                    });
                }
            }
        }
    }
}

fn pod_service_account_name<'a>(
    group: &str,
    kind: &str,
    object: &'a DynamicObject,
) -> Option<&'a str> {
    let spec = match (group, kind) {
        ("", "Pod") => object.data.get("spec")?,
        ("batch", "CronJob") => object
            .data
            .pointer("/spec/jobTemplate/spec/template/spec")?,
        _ => object.data.pointer("/spec/template/spec")?,
    };
    spec.get("serviceAccountName")
        .or_else(|| spec.get("serviceAccount"))
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
}

fn check_services(
    services: Option<&[Arc<DynamicObject>]>,
    endpoint_slices: Option<&[Arc<DynamicObject>]>,
    findings: &mut Vec<Finding>,
) {
    let (Some(services), Some(slices)) = (services, endpoint_slices) else {
        return;
    };

    // Index EndpointSlices by (namespace, service-name) for O(N + M) lookup.
    let mut slices_by_service: HashMap<(Option<&str>, &str), Vec<&Arc<DynamicObject>>> =
        HashMap::new();
    for slice in slices {
        let Some(svc_name) = slice
            .metadata
            .labels
            .as_ref()
            .and_then(|labels| labels.get("kubernetes.io/service-name"))
            .map(String::as_str)
        else {
            continue;
        };
        slices_by_service
            .entry((slice.metadata.namespace.as_deref(), svc_name))
            .or_default()
            .push(slice);
    }

    for service in services {
        if service.data.pointer("/spec/type").and_then(Value::as_str) == Some("ExternalName") {
            continue;
        }
        let Some(selector) = service
            .data
            .pointer("/spec/selector")
            .and_then(Value::as_object)
            .filter(|selector| !selector.is_empty())
        else {
            continue;
        };
        let Some(name) = service.metadata.name.as_deref() else {
            continue;
        };
        let attached = slices_by_service
            .get(&(service.metadata.namespace.as_deref(), name))
            .map(Vec::as_slice)
            .unwrap_or_default();

        let mut total_endpoints = 0usize;
        let mut ready_endpoints = 0usize;
        for slice in attached {
            let owned_by_other = slice
                .metadata
                .owner_references
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|owner| {
                    owner.kind == "Service"
                        && owner.api_version == "v1"
                        && Some(&owner.uid) != service.metadata.uid.as_ref()
                });
            if owned_by_other {
                continue;
            }
            for endpoint in slice
                .data
                .get("endpoints")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let addresses = endpoint
                    .get("addresses")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                if addresses == 0 {
                    continue;
                }
                total_endpoints += addresses;
                if endpoint.pointer("/conditions/ready") != Some(&Value::Bool(false)) {
                    ready_endpoints += addresses;
                }
            }
        }

        if ready_endpoints == 0 {
            let selector_text = selector
                .iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(",");
            let target = ObjectRef::of(service);
            findings.push(Finding {
                id: format!("net-service-no-endpoints:{target}"),
                severity: Severity::Warning,
                category: Category::Network,
                issue: Issue::ServiceWithoutReadyEndpoints {
                    selector: selector_text,
                    total_endpoints,
                },
                resource_group: String::new(),
                resource_kind: "Service".into(),
                target,
                target_tab: TargetTab::Network,
            });
        }
    }
}

fn check_ingresses(
    ingresses: Option<&[Arc<DynamicObject>]>,
    services: Option<&HashMap<ObjectRef, &Arc<DynamicObject>>>,
    secrets: Option<&HashMap<ObjectRef, &Arc<DynamicObject>>>,
    findings: &mut Vec<Finding>,
) {
    let Some(ingresses) = ingresses else {
        return;
    };

    for ingress in ingresses {
        let target = ObjectRef::of(ingress);
        if let Some(services) = services {
            let mut backends = Vec::new();
            let mut collect = |backend: &Value, route: String| {
                if let Some(service_name) = backend.pointer("/service/name").and_then(Value::as_str)
                {
                    backends.push((
                        route,
                        service_name.to_owned(),
                        backend
                            .pointer("/service/port")
                            .cloned()
                            .unwrap_or(Value::Null),
                    ));
                }
            };
            if let Some(default_backend) = ingress.data.pointer("/spec/defaultBackend") {
                collect(default_backend, "default".into());
            }
            for rule in ingress
                .data
                .pointer("/spec/rules")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let host = rule["host"].as_str().unwrap_or("*");
                for path in rule
                    .pointer("/http/paths")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let route = format!("{host}{}", path["path"].as_str().unwrap_or("/"));
                    collect(&path["backend"], route);
                }
            }

            for (route, service_name, backend_port) in backends {
                let service_ref = ObjectRef::new(target.namespace.clone(), &service_name);
                match services.get(&service_ref) {
                    None => findings.push(Finding {
                        id: format!("net-ingress-missing-svc:{target}:{route}:{service_name}"),
                        severity: Severity::Critical,
                        category: Category::Network,
                        issue: Issue::IngressMissingService {
                            route,
                            service: service_name,
                        },
                        resource_group: "networking.k8s.io".into(),
                        resource_kind: "Ingress".into(),
                        target: target.clone(),
                        target_tab: TargetTab::Network,
                    }),
                    Some(service) if !backend_port.is_null() => {
                        let ports = service
                            .data
                            .pointer("/spec/ports")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        let matches_port = ports.iter().any(|port| {
                            backend_port["name"]
                                .as_str()
                                .is_some_and(|name| port["name"] == name)
                                || backend_port["number"]
                                    .as_i64()
                                    .is_some_and(|number| port["port"] == number)
                        });
                        if !matches_port {
                            let port_label = backend_port["name"]
                                .as_str()
                                .map(str::to_owned)
                                .or_else(|| backend_port["number"].as_i64().map(|n| n.to_string()))
                                .unwrap_or_else(|| "?".into());
                            findings.push(Finding {
                                id: format!(
                                    "net-ingress-port-mismatch:{target}:{route}:{service_name}:{port_label}"
                                ),
                                severity: Severity::Critical,
                                category: Category::Network,
                                issue: Issue::IngressPortMismatch {
                                    route,
                                    service: service_name,
                                    port: port_label,
                                },
                                resource_group: "networking.k8s.io".into(),
                                resource_kind: "Ingress".into(),
                                target: target.clone(),
                                target_tab: TargetTab::Network,
                            });
                        }
                    }
                    Some(_) => {}
                }
            }
        }

        if let Some(secrets) = secrets {
            let mut seen_secrets = BTreeSet::new();
            for tls in ingress
                .data
                .pointer("/spec/tls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(secret_name) = tls
                    .get("secretName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if !seen_secrets.insert(secret_name.to_owned()) {
                    continue;
                }
                let secret_ref = ObjectRef::new(target.namespace.clone(), secret_name);
                if !secrets.contains_key(&secret_ref) {
                    let hosts = tls
                        .get("hosts")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ");
                    findings.push(Finding {
                        id: format!("net-ingress-missing-tls:{target}:{secret_name}"),
                        severity: Severity::Warning,
                        category: Category::Network,
                        issue: Issue::IngressMissingTlsSecret {
                            secret: secret_name.to_owned(),
                            hosts,
                        },
                        resource_group: "networking.k8s.io".into(),
                        resource_kind: "Ingress".into(),
                        target: target.clone(),
                        target_tab: TargetTab::Network,
                    });
                }
            }
        }
    }
}

fn check_pods(pods: Option<&[Arc<DynamicObject>]>, now: Timestamp, findings: &mut Vec<Finding>) {
    let Some(pods) = pods else {
        return;
    };

    for pod in pods {
        if pod.metadata.deletion_timestamp.is_some() {
            continue;
        }
        let phase = pod
            .data
            .pointer("/status/phase")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if phase == "Succeeded" {
            continue;
        }
        let target = ObjectRef::of(pod);
        let mut reported_container = false;

        for pointer in ["/status/initContainerStatuses", "/status/containerStatuses"] {
            for status in pod
                .data
                .pointer(pointer)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let container = status["name"].as_str().unwrap_or("container").to_owned();
                let restarts = status["restartCount"].as_i64().unwrap_or(0);
                let ready = status["ready"].as_bool().unwrap_or(false);

                let waiting_reason = status
                    .pointer("/state/waiting/reason")
                    .and_then(Value::as_str)
                    .filter(|r| UNHEALTHY_WAITING_REASONS.contains(r));

                let terminated_reason = status.pointer("/state/terminated").and_then(|term| {
                    let exit_code = term["exitCode"].as_i64().unwrap_or(0);
                    let reason = term["reason"].as_str().unwrap_or_default();
                    if reason == "OOMKilled" {
                        Some("OOMKilled".to_string())
                    } else if exit_code != 0 {
                        Some(if reason.is_empty() {
                            format!("Error (exit {exit_code})")
                        } else {
                            reason.to_owned()
                        })
                    } else {
                        None
                    }
                });

                let last_oom = (!ready
                    && restarts > 0
                    && status
                        .pointer("/lastState/terminated/reason")
                        .and_then(Value::as_str)
                        == Some("OOMKilled"))
                .then(|| "OOMKilled".to_string());

                if let Some(reason) = waiting_reason
                    .map(str::to_owned)
                    .or(terminated_reason)
                    .or(last_oom)
                {
                    reported_container = true;
                    findings.push(Finding {
                        id: format!("workload-pod-container:{target}:{container}:{reason}"),
                        severity: Severity::Critical,
                        category: Category::Workload,
                        issue: Issue::PodContainerProblem {
                            reason,
                            container,
                            restarts,
                        },
                        resource_group: String::new(),
                        resource_kind: "Pod".into(),
                        target: target.clone(),
                        target_tab: TargetTab::Events,
                    });
                    break;
                }
            }
            if reported_container {
                break;
            }
        }

        if !reported_container && phase == "Pending" {
            let scheduling_failure = pod
                .data
                .pointer("/status/conditions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|c| c["type"] == "PodScheduled" && c["status"] == "False")
                .and_then(|c| {
                    let reason = c["reason"].as_str().filter(|s| !s.is_empty())?;
                    let message = c["message"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    Some((reason.to_owned(), message))
                });

            let old_enough = age_secs(pod, now).is_none_or(|age| age >= POD_PENDING_GRACE_SECS);
            if let Some((reason, message)) = scheduling_failure {
                findings.push(Finding {
                    id: format!("workload-pod-pending:{target}:{reason}"),
                    severity: Severity::Warning,
                    category: Category::Workload,
                    issue: Issue::PodPending { reason, message },
                    resource_group: String::new(),
                    resource_kind: "Pod".into(),
                    target,
                    target_tab: TargetTab::Events,
                });
            } else if old_enough {
                findings.push(Finding {
                    id: format!("workload-pod-pending:{target}"),
                    severity: Severity::Warning,
                    category: Category::Workload,
                    issue: Issue::PodPending {
                        reason: "Pending".into(),
                        message: None,
                    },
                    resource_group: String::new(),
                    resource_kind: "Pod".into(),
                    target,
                    target_tab: TargetTab::Events,
                });
            }
        }
    }
}

fn check_workloads(snapshot: &Snapshot, now: Timestamp, findings: &mut Vec<Finding>) {
    if let Some(deployments) = snapshot.deployments.as_deref() {
        for deploy in deployments {
            if deploy.data.pointer("/spec/paused").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let desired = deploy
                .data
                .pointer("/spec/replicas")
                .and_then(Value::as_i64)
                .unwrap_or(1);
            if desired <= 0 {
                continue;
            }
            let ready = deploy
                .data
                .pointer("/status/availableReplicas")
                .or_else(|| deploy.data.pointer("/status/readyReplicas"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if ready >= desired {
                continue;
            }
            let explicit_failure = deploy
                .data
                .pointer("/status/conditions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|c| {
                    (c["type"] == "Progressing" && c["status"] == "False")
                        || (c["type"] == "ReplicaFailure" && c["status"] == "True")
                        || (c["type"] == "Available" && c["status"] == "False")
                });
            let old_enough = age_secs(deploy, now).is_none_or(|age| age >= WORKLOAD_GRACE_SECS);
            if explicit_failure || old_enough {
                let target = ObjectRef::of(deploy);
                findings.push(Finding {
                    id: format!("workload-unavailable:Deployment:{target}"),
                    severity: if ready == 0 {
                        Severity::Critical
                    } else {
                        Severity::Warning
                    },
                    category: Category::Workload,
                    issue: Issue::WorkloadUnavailable { ready, desired },
                    resource_group: "apps".into(),
                    resource_kind: "Deployment".into(),
                    target,
                    target_tab: TargetTab::Overview,
                });
            }
        }
    }

    if let Some(stateful_sets) = snapshot.stateful_sets.as_deref() {
        for sts in stateful_sets {
            let desired = sts
                .data
                .pointer("/spec/replicas")
                .and_then(Value::as_i64)
                .unwrap_or(1);
            if desired <= 0 {
                continue;
            }
            let ready = sts
                .data
                .pointer("/status/readyReplicas")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if ready < desired && age_secs(sts, now).is_none_or(|age| age >= WORKLOAD_GRACE_SECS) {
                let target = ObjectRef::of(sts);
                findings.push(Finding {
                    id: format!("workload-unavailable:StatefulSet:{target}"),
                    severity: if ready == 0 {
                        Severity::Critical
                    } else {
                        Severity::Warning
                    },
                    category: Category::Workload,
                    issue: Issue::WorkloadUnavailable { ready, desired },
                    resource_group: "apps".into(),
                    resource_kind: "StatefulSet".into(),
                    target,
                    target_tab: TargetTab::Overview,
                });
            }
        }
    }

    if let Some(daemon_sets) = snapshot.daemon_sets.as_deref() {
        for ds in daemon_sets {
            let desired = ds
                .data
                .pointer("/status/desiredNumberScheduled")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if desired <= 0 {
                continue;
            }
            let ready = ds
                .data
                .pointer("/status/numberReady")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if ready < desired && age_secs(ds, now).is_none_or(|age| age >= WORKLOAD_GRACE_SECS) {
                let target = ObjectRef::of(ds);
                findings.push(Finding {
                    id: format!("workload-unavailable:DaemonSet:{target}"),
                    severity: if ready == 0 {
                        Severity::Critical
                    } else {
                        Severity::Warning
                    },
                    category: Category::Workload,
                    issue: Issue::WorkloadUnavailable { ready, desired },
                    resource_group: "apps".into(),
                    resource_kind: "DaemonSet".into(),
                    target,
                    target_tab: TargetTab::Overview,
                });
            }
        }
    }
}

fn check_pvcs(
    pvcs: Option<&[Arc<DynamicObject>]>,
    storage_classes: Option<&HashSet<String>>,
    now: Timestamp,
    findings: &mut Vec<Finding>,
) {
    let Some(pvcs) = pvcs else {
        return;
    };

    for pvc in pvcs {
        if pvc.data.pointer("/status/phase").and_then(Value::as_str) != Some("Pending") {
            continue;
        }
        let target = ObjectRef::of(pvc);
        let storage_class = pvc
            .data
            .pointer("/spec/storageClassName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if let (Some(sc), Some(classes)) = (&storage_class, storage_classes)
            && !classes.contains(sc)
        {
            findings.push(Finding {
                id: format!("storage-pvc-missing-sc:{target}:{sc}"),
                severity: Severity::Critical,
                category: Category::Storage,
                issue: Issue::PvcMissingStorageClass {
                    storage_class: sc.clone(),
                },
                resource_group: String::new(),
                resource_kind: "PersistentVolumeClaim".into(),
                target,
                target_tab: TargetTab::Events,
            });
            continue;
        }

        if age_secs(pvc, now).is_none_or(|age| age >= WORKLOAD_GRACE_SECS) {
            findings.push(Finding {
                id: format!("storage-pvc-pending:{target}"),
                severity: Severity::Warning,
                category: Category::Storage,
                issue: Issue::PvcPending { storage_class },
                resource_group: String::new(),
                resource_kind: "PersistentVolumeClaim".into(),
                target,
                target_tab: TargetTab::Events,
            });
        }
    }
}

fn check_rbac_bindings(
    role_bindings: Option<&[Arc<DynamicObject>]>,
    cluster_role_bindings: Option<&[Arc<DynamicObject>]>,
    roles: Option<&HashMap<ObjectRef, &Arc<DynamicObject>>>,
    cluster_roles: Option<&HashSet<String>>,
    findings: &mut Vec<Finding>,
) {
    if let Some(bindings) = role_bindings {
        for binding in bindings {
            let target = ObjectRef::of(binding);
            let role_kind = binding
                .data
                .pointer("/roleRef/kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let role_name = binding
                .data
                .pointer("/roleRef/name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if role_name.is_empty() {
                continue;
            }
            let missing = match role_kind {
                "Role" => roles.is_some_and(|map| {
                    !map.contains_key(&ObjectRef::new(target.namespace.clone(), role_name))
                }),
                "ClusterRole" => cluster_roles.is_some_and(|set| !set.contains(role_name)),
                _ => false,
            };
            if missing {
                findings.push(Finding {
                    id: format!(
                        "rbac-broken-role-ref:RoleBinding:{target}:{role_kind}:{role_name}"
                    ),
                    severity: Severity::Warning,
                    category: Category::Rbac,
                    issue: Issue::BrokenRoleRef {
                        role_kind: role_kind.to_owned(),
                        role_name: role_name.to_owned(),
                    },
                    resource_group: "rbac.authorization.k8s.io".into(),
                    resource_kind: "RoleBinding".into(),
                    target,
                    target_tab: TargetTab::Overview,
                });
            }
        }
    }

    if let (Some(bindings), Some(cluster_roles)) = (cluster_role_bindings, cluster_roles) {
        for binding in bindings {
            let target = ObjectRef::of(binding);
            let role_kind = binding
                .data
                .pointer("/roleRef/kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let role_name = binding
                .data
                .pointer("/roleRef/name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if role_kind == "ClusterRole"
                && !role_name.is_empty()
                && !cluster_roles.contains(role_name)
            {
                findings.push(Finding {
                    id: format!("rbac-broken-role-ref:ClusterRoleBinding:{target}:{role_name}"),
                    severity: Severity::Warning,
                    category: Category::Rbac,
                    issue: Issue::BrokenRoleRef {
                        role_kind: role_kind.to_owned(),
                        role_name: role_name.to_owned(),
                    },
                    resource_group: "rbac.authorization.k8s.io".into(),
                    resource_kind: "ClusterRoleBinding".into(),
                    target,
                    target_tab: TargetTab::Overview,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{OwnerReference, Time};
    use kube::{api::ApiResource, core::GroupVersionKind};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn resource(group: &str, version: &str, kind: &str, plural: &str) -> ApiResource {
        ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk(group, version, kind), plural)
    }

    fn object(
        group: &str,
        version: &str,
        kind: &str,
        plural: &str,
        ns: Option<&str>,
        name: &str,
        data: Value,
    ) -> Arc<DynamicObject> {
        let mut obj = DynamicObject::new(name, &resource(group, version, kind, plural)).data(data);
        if let Some(ns) = ns {
            obj = obj.within(ns);
        }
        obj.metadata.uid = Some(format!("uid-{kind}-{name}"));
        obj.metadata.creation_timestamp = Some(Time("2026-04-08T11:00:00Z".parse().unwrap()));
        Arc::new(obj)
    }

    fn now() -> Timestamp {
        "2026-04-08T12:00:00Z".parse().unwrap()
    }

    #[test]
    fn detects_missing_configmap_and_missing_secret_key_while_ignoring_optional_refs() {
        let deploy = object(
            "apps",
            "v1",
            "Deployment",
            "deployments",
            Some("default"),
            "api",
            json!({
                "spec": {
                    "replicas": 1,
                    "template": {
                        "spec": {
                            "containers": [{
                                "name": "api",
                                "envFrom": [
                                    { "configMapRef": { "name": "missing-cm" } },
                                    { "configMapRef": { "name": "optional-cm", "optional": true } }
                                ],
                                "env": [{
                                    "name": "DB_PASS",
                                    "valueFrom": {
                                        "secretKeyRef": { "name": "db-secret", "key": "password" }
                                    }
                                }]
                            }]
                        }
                    }
                },
                "status": { "availableReplicas": 1 }
            }),
        );
        let secret = object(
            "",
            "v1",
            "Secret",
            "secrets",
            Some("default"),
            "db-secret",
            json!({ "data": { "username": "YWRtaW4=" } }),
        );
        let snapshot = Snapshot {
            deployments: Some(vec![deploy]),
            config_maps: Some(vec![]),
            secrets: Some(vec![secret]),
            ..Default::default()
        };

        let report = analyze(&snapshot, now());
        assert_eq!(report.findings.len(), 2);
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::MissingConfigRef { config_kind: ConfigurationKind::ConfigMap, name, .. }
            if name == "missing-cm"
        ) && f.target_tab == TargetTab::Configuration));
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::MissingConfigKey { config_kind: ConfigurationKind::Secret, name, key, .. }
            if name == "db-secret" && key == "password"
        )));
    }

    #[test]
    fn skipped_secrets_never_produce_false_positive_missing_secret_findings() {
        let deploy = object(
            "apps",
            "v1",
            "Deployment",
            "deployments",
            Some("default"),
            "api",
            json!({
                "spec": {
                    "replicas": 1,
                    "template": {
                        "spec": {
                            "containers": [{
                                "name": "api",
                                "envFrom": [{ "secretRef": { "name": "unreadable-secret" } }]
                            }]
                        }
                    }
                },
                "status": { "availableReplicas": 1 }
            }),
        );
        let snapshot = Snapshot {
            deployments: Some(vec![deploy]),
            secrets: None,
            skipped: vec![SkippedResource {
                group: String::new(),
                kind: "Secret".into(),
                reason: SkipReason::Forbidden,
                message: "Forbidden".into(),
            }],
            ..Default::default()
        };

        let report = analyze(&snapshot, now());
        assert!(report.findings.is_empty());
        assert_eq!(report.skipped.len(), 1);
    }

    #[test]
    fn detects_unbacked_service_and_broken_ingress_backends_and_tls() {
        let healthy_svc = object(
            "",
            "v1",
            "Service",
            "services",
            Some("prod"),
            "web",
            json!({
                "spec": {
                    "selector": { "app": "web" },
                    "ports": [{ "name": "http", "port": 80 }]
                }
            }),
        );
        let orphan_svc = object(
            "",
            "v1",
            "Service",
            "services",
            Some("prod"),
            "payments",
            json!({
                "spec": {
                    "selector": { "app": "payments" },
                    "ports": [{ "name": "http", "port": 8080 }]
                }
            }),
        );
        let external_svc = object(
            "",
            "v1",
            "Service",
            "services",
            Some("prod"),
            "external-db",
            json!({ "spec": { "type": "ExternalName", "externalName": "db.example.com" } }),
        );
        let mut ready_slice = (*object(
            "discovery.k8s.io",
            "v1",
            "EndpointSlice",
            "endpointslices",
            Some("prod"),
            "web-abc",
            json!({
                "endpoints": [{ "addresses": ["10.0.0.1"], "conditions": { "ready": true } }]
            }),
        ))
        .clone();
        ready_slice.metadata.labels = Some(BTreeMap::from([(
            "kubernetes.io/service-name".into(),
            "web".into(),
        )]));

        let mut unready_slice = (*object(
            "discovery.k8s.io",
            "v1",
            "EndpointSlice",
            "endpointslices",
            Some("prod"),
            "payments-abc",
            json!({
                "endpoints": [{ "addresses": ["10.0.0.2"], "conditions": { "ready": false } }]
            }),
        ))
        .clone();
        unready_slice.metadata.labels = Some(BTreeMap::from([(
            "kubernetes.io/service-name".into(),
            "payments".into(),
        )]));

        let ingress = object(
            "networking.k8s.io",
            "v1",
            "Ingress",
            "ingresses",
            Some("prod"),
            "edge",
            json!({
                "spec": {
                    "tls": [{ "hosts": ["app.example.com"], "secretName": "missing-tls" }],
                    "rules": [{
                        "host": "app.example.com",
                        "http": {
                            "paths": [
                                {
                                    "path": "/web",
                                    "backend": { "service": { "name": "web", "port": { "number": 8080 } } }
                                },
                                {
                                    "path": "/ghost",
                                    "backend": { "service": { "name": "ghost", "port": { "number": 80 } } }
                                }
                            ]
                        }
                    }]
                }
            }),
        );

        let snapshot = Snapshot {
            services: Some(vec![healthy_svc, orphan_svc, external_svc]),
            endpoint_slices: Some(vec![Arc::new(ready_slice), Arc::new(unready_slice)]),
            ingresses: Some(vec![ingress]),
            secrets: Some(vec![]),
            ..Default::default()
        };

        let report = analyze(&snapshot, now());
        assert_eq!(report.findings.len(), 4);
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::ServiceWithoutReadyEndpoints {
                total_endpoints: 1,
                ..
            }
        ) && f.target.name == "payments"
            && f.target_tab == TargetTab::Network));
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::IngressMissingService { service, .. } if service == "ghost"
        )));
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::IngressPortMismatch { service, port, .. } if service == "web" && port == "8080"
        )));
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::IngressMissingTlsSecret { secret, .. } if secret == "missing-tls"
        )));
    }

    #[test]
    fn detects_pod_crashes_unschedulable_pending_and_unavailable_workloads() {
        let crashing_pod = object(
            "",
            "v1",
            "Pod",
            "pods",
            Some("default"),
            "crash-0",
            json!({
                "status": {
                    "phase": "Running",
                    "containerStatuses": [{
                        "name": "worker",
                        "ready": false,
                        "restartCount": 5,
                        "state": { "waiting": { "reason": "CrashLoopBackOff" } }
                    }]
                }
            }),
        );
        let mut fresh_pending = (*object(
            "",
            "v1",
            "Pod",
            "pods",
            Some("default"),
            "fresh-pending",
            json!({ "status": { "phase": "Pending" } }),
        ))
        .clone();
        fresh_pending.metadata.creation_timestamp =
            Some(Time("2026-04-08T11:59:45Z".parse().unwrap()));

        let mut unschedulable = (*object(
            "",
            "v1",
            "Pod",
            "pods",
            Some("default"),
            "stuck-0",
            json!({
                "status": {
                    "phase": "Pending",
                    "conditions": [{
                        "type": "PodScheduled",
                        "status": "False",
                        "reason": "Unschedulable",
                        "message": "0/3 nodes available: insufficient memory."
                    }]
                }
            }),
        ))
        .clone();
        unschedulable.metadata.creation_timestamp =
            Some(Time("2026-04-08T11:59:50Z".parse().unwrap()));

        let degraded_deploy = object(
            "apps",
            "v1",
            "Deployment",
            "deployments",
            Some("default"),
            "checkout",
            json!({
                "spec": { "replicas": 3 },
                "status": { "availableReplicas": 1 }
            }),
        );

        let snapshot = Snapshot {
            pods: Some(vec![
                crashing_pod,
                Arc::new(fresh_pending),
                Arc::new(unschedulable),
            ]),
            deployments: Some(vec![degraded_deploy]),
            ..Default::default()
        };

        let report = analyze(&snapshot, now());
        assert_eq!(report.findings.len(), 3);
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::PodContainerProblem { reason, restarts: 5, .. } if reason == "CrashLoopBackOff"
        ) && f.severity == Severity::Critical
            && f.target_tab == TargetTab::Events));
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::PodPending { reason, .. } if reason == "Unschedulable"
        ) && f.target.name == "stuck-0"));
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::WorkloadUnavailable {
                ready: 1,
                desired: 3
            }
        ) && f.severity == Severity::Warning));
    }

    #[test]
    fn detects_pvc_storage_and_rbac_binding_and_service_account_issues() {
        let pvc_bad_sc = object(
            "",
            "v1",
            "PersistentVolumeClaim",
            "persistentvolumeclaims",
            Some("default"),
            "data-0",
            json!({
                "spec": { "storageClassName": "missing-gp3" },
                "status": { "phase": "Pending" }
            }),
        );
        let pvc_pending = object(
            "",
            "v1",
            "PersistentVolumeClaim",
            "persistentvolumeclaims",
            Some("default"),
            "logs-0",
            json!({
                "spec": { "storageClassName": "standard" },
                "status": { "phase": "Pending" }
            }),
        );
        let sc = object(
            "storage.k8s.io",
            "v1",
            "StorageClass",
            "storageclasses",
            None,
            "standard",
            json!({}),
        );

        let mut controlled_pod = (*object(
            "",
            "v1",
            "Pod",
            "pods",
            Some("default"),
            "api-xyz",
            json!({ "spec": { "serviceAccountName": "ghost-sa" }, "status": { "phase": "Running" } }),
        ))
        .clone();
        controlled_pod.metadata.owner_references = Some(vec![OwnerReference {
            controller: Some(true),
            kind: "ReplicaSet".into(),
            name: "api-rs".into(),
            api_version: "apps/v1".into(),
            uid: "rs-1".into(),
            ..Default::default()
        }]);

        let deploy = object(
            "apps",
            "v1",
            "Deployment",
            "deployments",
            Some("default"),
            "api",
            json!({
                "spec": {
                    "replicas": 1,
                    "template": { "spec": { "serviceAccountName": "ghost-sa" } }
                },
                "status": { "availableReplicas": 1 }
            }),
        );
        let role_binding = object(
            "rbac.authorization.k8s.io",
            "v1",
            "RoleBinding",
            "rolebindings",
            Some("default"),
            "dev-access",
            json!({ "roleRef": { "kind": "Role", "name": "deleted-role" } }),
        );
        let cluster_role_binding = object(
            "rbac.authorization.k8s.io",
            "v1",
            "ClusterRoleBinding",
            "clusterrolebindings",
            None,
            "ops-access",
            json!({ "roleRef": { "kind": "ClusterRole", "name": "deleted-cluster-role" } }),
        );

        let snapshot = Snapshot {
            pods: Some(vec![Arc::new(controlled_pod)]),
            deployments: Some(vec![deploy]),
            pvcs: Some(vec![pvc_bad_sc, pvc_pending]),
            storage_classes: Some(vec![sc]),
            service_accounts: Some(vec![]),
            roles: Some(vec![]),
            role_bindings: Some(vec![role_binding]),
            cluster_roles: Some(vec![]),
            cluster_role_bindings: Some(vec![cluster_role_binding]),
            ..Default::default()
        };

        let report = analyze(&snapshot, now());
        assert_eq!(report.findings.len(), 5);
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::PvcMissingStorageClass { storage_class } if storage_class == "missing-gp3"
        ) && f.severity == Severity::Critical));
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::PvcPending { storage_class: Some(sc) } if sc == "standard"
        ) && f.severity == Severity::Warning));
        assert_eq!(
            report
                .findings
                .iter()
                .filter(|f| matches!(&f.issue, Issue::MissingServiceAccount { .. }))
                .count(),
            1,
            "controller-owned pod does not duplicate its Deployment's missing ServiceAccount"
        );
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::BrokenRoleRef { role_kind, role_name }
            if role_kind == "Role" && role_name == "deleted-role"
        )));
        assert!(report.findings.iter().any(|f| matches!(
            &f.issue,
            Issue::BrokenRoleRef { role_kind, role_name }
            if role_kind == "ClusterRole" && role_name == "deleted-cluster-role"
        )));
    }

    #[tokio::test]
    async fn scan_records_forbidden_resources_without_blocking_accessible_findings() {
        use crate::{ClusterId, Kind, test_support::Fixture};

        let fixture = Fixture::start(vec![json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {
                "name": "web",
                "namespace": "default",
                "uid": "deploy-web",
                "creationTimestamp": "2026-04-08T10:00:00Z"
            },
            "spec": {
                "replicas": 2,
                "template": {
                    "spec": {
                        "containers": [{
                            "name": "web",
                            "envFrom": [
                                { "configMapRef": { "name": "missing-cfg" } },
                                { "secretRef": { "name": "hidden-secret" } }
                            ]
                        }]
                    }
                }
            },
            "status": { "availableReplicas": 0 }
        })])
        .await;
        fixture.deny("secrets");

        let make_kind = |group: &str, name: &str, plural: &str, namespaced: bool| Kind {
            resource: ApiResource::from_gvk_with_plural(
                &GroupVersionKind::gvk(group, "v1", name),
                plural,
            ),
            namespaced,
            verbs: vec!["get".into(), "list".into(), "watch".into()],
        };
        let session = Arc::new(ClusterSession::for_testing(
            ClusterId::new("diag-test"),
            fixture.url.clone(),
            vec![
                make_kind("", "Pod", "pods", true),
                make_kind("apps", "Deployment", "deployments", true),
                make_kind("", "ConfigMap", "configmaps", true),
                make_kind("", "Secret", "secrets", true),
            ],
        ));

        let report = scan(session.clone(), vec!["default".into()], true).await;
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.kind == "Secret" && s.reason == SkipReason::Forbidden),
            "expected Secret to be skipped as Forbidden: {:?}",
            report.skipped
        );
        assert!(
            report.findings.iter().any(|f| matches!(
                &f.issue,
                Issue::MissingConfigRef { config_kind: ConfigurationKind::ConfigMap, name, .. }
                if name == "missing-cfg"
            )),
            "ConfigMap finding still reported when Secrets are forbidden: {:?}",
            report.findings
        );
        assert!(
            report.findings.iter().any(|f| matches!(
                &f.issue,
                Issue::WorkloadUnavailable {
                    ready: 0,
                    desired: 2
                }
            )),
            "Workload availability still reported: {:?}",
            report.findings
        );
        assert!(
            !report.findings.iter().any(|f| matches!(
                &f.issue,
                Issue::MissingConfigRef {
                    config_kind: ConfigurationKind::Secret,
                    ..
                }
            )),
            "forbidden Secrets must not produce false missing-secret findings"
        );

        // Start a watch on Deployments and confirm non-forced scan reuses the cache.
        let deploy_kind = session
            .discovery()
            .kinds()
            .iter()
            .find(|k| k.resource.kind == "Deployment")
            .unwrap()
            .resource
            .clone();
        let deploy_key = WatchKey::namespaced(deploy_kind.clone(), "default");
        let mut sub = session.subscribe(deploy_key.clone());
        while let Some(batch) = sub.next().await {
            if batch.iter().any(|d| matches!(d, crate::Delta::Reset(_))) {
                break;
            }
        }
        assert!(
            session.cached_objects(&deploy_key).is_some(),
            "listed watch should expose a cached snapshot"
        );
        let list_requests = || {
            fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(path, _)| path.contains("/deployments") && !path.contains("watch=true"))
                .count()
        };
        let before_requests = list_requests();
        let cached_report = scan(session.clone(), vec!["default".into()], false).await;
        let after_requests = list_requests();
        assert_eq!(
            before_requests, after_requests,
            "non-forced scan should reuse the live Deployment watch cache"
        );
        assert!(
            cached_report.findings.iter().any(|f| matches!(
                &f.issue,
                Issue::WorkloadUnavailable {
                    ready: 0,
                    desired: 2
                }
            )),
            "cached scan should still detect Deployment findings"
        );
        drop(sub);
    }
}
