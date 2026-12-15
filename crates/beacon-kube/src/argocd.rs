//! Argo CD GitOps representations and Kubernetes API operations.
//!
//! Works directly against `argoproj.io/v1alpha1` CRDs (`Application`,
//! `ApplicationSet`, `AppProject`) without requiring an Argo CD API token.

use std::sync::Arc;

use kube::{
    Api,
    api::{ApiResource, DynamicObject, Patch, PatchParams},
};
use serde_json::{Value, json};

use crate::{ClusterSession, Error, Kind, ObjectRef, Result, WatchKey, ops};

pub const GROUP: &str = "argoproj.io";
pub const KINDS: [&str; 3] = ["Application", "ApplicationSet", "AppProject"];
pub const REFRESH_ANNOTATION: &str = "argocd.argoproj.io/refresh";
pub const TRACKING_ANNOTATION: &str = "argocd.argoproj.io/tracking-id";
pub const ARGOCD_INSTANCE_LABEL: &str = "argocd.argoproj.io/instance";
pub const INSTANCE_LABEL: &str = "app.kubernetes.io/instance";
const LAST_APPLIED_ANNOTATION: &str = "kubectl.kubernetes.io/last-applied-configuration";

pub fn rank(group: &str, kind: &str) -> Option<u8> {
    (group == GROUP)
        .then(|| KINDS.iter().position(|candidate| *candidate == kind))
        .flatten()
        .map(|index| index as u8)
}

pub fn is_application(group: &str, kind: &str) -> bool {
    group == GROUP && kind == "Application"
}

/// Extensible GitOps provider tag (designed so Flux can plug into the same surface).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitOpsProvider {
    ArgoCd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackingSource {
    /// Unambiguous Argo CD tracking annotation or `argocd.argoproj.io/instance` label.
    Explicit,
    /// Shared `app.kubernetes.io/instance` label; confirm against cluster Applications.
    InstanceLabel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedBy {
    pub provider: GitOpsProvider,
    pub application_name: String,
    pub application_namespace: Option<String>,
    pub source: TrackingSource,
}

/// Inspects annotations and labels on any Kubernetes object to determine
/// whether it is tracked by an Argo CD `Application`.
pub fn managed_by(object: &DynamicObject) -> Option<ManagedBy> {
    if let Some(annotations) = &object.metadata.annotations
        && let Some(raw) = annotations
            .get(TRACKING_ANNOTATION)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
        && let Some((app_namespace, app_name)) = parse_tracking_id(raw)
    {
        return Some(ManagedBy {
            provider: GitOpsProvider::ArgoCd,
            application_name: app_name,
            application_namespace: app_namespace,
            source: TrackingSource::Explicit,
        });
    }

    if let Some(labels) = &object.metadata.labels {
        if let Some(name) = labels
            .get(ARGOCD_INSTANCE_LABEL)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
        {
            return Some(ManagedBy {
                provider: GitOpsProvider::ArgoCd,
                application_name: name.to_owned(),
                application_namespace: None,
                source: TrackingSource::Explicit,
            });
        }
        if let Some(name) = labels
            .get(INSTANCE_LABEL)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
        {
            return Some(ManagedBy {
                provider: GitOpsProvider::ArgoCd,
                application_name: name.to_owned(),
                application_namespace: None,
                source: TrackingSource::InstanceLabel,
            });
        }
    }

    None
}

/// Parses `<app-name>:<group>/<kind>:<namespace>/<name>` or
/// `<app-namespace>_<app-name>:<group>/<kind>:<namespace>/<name>`.
fn parse_tracking_id(raw: &str) -> Option<(Option<String>, String)> {
    let app_part = raw.split(':').next()?.trim();
    if app_part.is_empty() {
        return None;
    }
    if let Some((ns, name)) = app_part.split_once('_')
        && !ns.is_empty()
        && !name.is_empty()
    {
        return Some((Some(ns.to_owned()), name.to_owned()));
    }
    Some((None, app_part.to_owned()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStatus {
    Synced,
    OutOfSync,
    Unknown(String),
}

impl SyncStatus {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or_default() {
            "Synced" => Self::Synced,
            "OutOfSync" => Self::OutOfSync,
            other => Self::Unknown(if other.is_empty() {
                "Unknown".into()
            } else {
                other.to_owned()
            }),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Synced => "Synced",
            Self::OutOfSync => "OutOfSync",
            Self::Unknown(other) => other,
        }
    }

    pub fn is_out_of_sync(&self) -> bool {
        matches!(self, Self::OutOfSync)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthStatus {
    Healthy,
    Progressing,
    Degraded,
    Suspended,
    Missing,
    Unknown(String),
}

impl HealthStatus {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or_default() {
            "Healthy" => Self::Healthy,
            "Progressing" => Self::Progressing,
            "Degraded" => Self::Degraded,
            "Suspended" => Self::Suspended,
            "Missing" => Self::Missing,
            other => Self::Unknown(if other.is_empty() {
                "Unknown".into()
            } else {
                other.to_owned()
            }),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Healthy => "Healthy",
            Self::Progressing => "Progressing",
            Self::Degraded => "Degraded",
            Self::Suspended => "Suspended",
            Self::Missing => "Missing",
            Self::Unknown(other) => other,
        }
    }

    pub fn is_healthy(&self) -> bool {
        matches!(self, Self::Healthy)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSource {
    pub repo_url: String,
    pub target_revision: Option<String>,
    pub path: Option<String>,
    pub chart: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoSync {
    pub prune: bool,
    pub self_heal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationState {
    pub phase: String,
    pub message: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub revision: Option<String>,
}

impl OperationState {
    pub fn is_running(&self) -> bool {
        self.phase == "Running"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppCondition {
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedResource {
    pub group: String,
    pub version: String,
    pub kind: String,
    pub namespace: Option<String>,
    pub name: String,
    pub sync_status: SyncStatus,
    pub health_status: Option<HealthStatus>,
    pub health_message: Option<String>,
    pub requires_pruning: bool,
    pub hook: bool,
    pub sync_wave: Option<i64>,
}

impl ManagedResource {
    pub fn object_ref(&self) -> ObjectRef {
        ObjectRef::new(self.namespace.clone(), &self.name)
    }

    pub fn needs_attention(&self) -> bool {
        self.sync_status.is_out_of_sync()
            || self.requires_pruning
            || self
                .health_status
                .as_ref()
                .is_some_and(|health| !health.is_healthy())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationSummary {
    pub project: Option<String>,
    pub sync_status: SyncStatus,
    pub health_status: HealthStatus,
    pub health_message: Option<String>,
    pub revision: Option<String>,
    pub sources: Vec<AppSource>,
    pub destination_server: Option<String>,
    pub destination_name: Option<String>,
    pub destination_namespace: Option<String>,
    pub auto_sync: Option<AutoSync>,
    pub operation: Option<OperationState>,
    pub conditions: Vec<AppCondition>,
    pub resources: Vec<ManagedResource>,
}

impl ApplicationSummary {
    pub fn out_of_sync_count(&self) -> usize {
        self.resources
            .iter()
            .filter(|res| res.sync_status.is_out_of_sync() || res.requires_pruning)
            .count()
    }

    pub fn unhealthy_count(&self) -> usize {
        self.resources
            .iter()
            .filter(|res| {
                res.health_status
                    .as_ref()
                    .is_some_and(|health| !health.is_healthy())
            })
            .count()
    }

    pub fn short_revision(&self) -> Option<String> {
        let rev = self.revision.as_deref()?;
        if rev.len() > 7 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(rev[..7].to_owned())
        } else {
            Some(rev.to_owned())
        }
    }

    pub fn destination_label(&self) -> Option<String> {
        let cluster = self
            .destination_name
            .as_deref()
            .or(self.destination_server.as_deref());
        match (cluster, self.destination_namespace.as_deref()) {
            (Some(c), Some(ns)) => Some(format!("{c} / {ns}")),
            (Some(c), None) => Some(c.to_owned()),
            (None, Some(ns)) => Some(ns.to_owned()),
            (None, None) => None,
        }
    }
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_source(value: &Value) -> Option<AppSource> {
    let repo_url = non_empty_str(value.get("repoURL"))?;
    Some(AppSource {
        repo_url,
        target_revision: non_empty_str(value.get("targetRevision")),
        path: non_empty_str(value.get("path")),
        chart: non_empty_str(value.get("chart")),
    })
}

pub fn parse_application(object: &DynamicObject) -> ApplicationSummary {
    let data = &object.data;
    let project = non_empty_str(data.pointer("/spec/project"));
    let sync_status =
        SyncStatus::parse(data.pointer("/status/sync/status").and_then(Value::as_str));
    let health_status = HealthStatus::parse(
        data.pointer("/status/health/status")
            .and_then(Value::as_str),
    );
    let health_message = non_empty_str(data.pointer("/status/health/message"));
    let revision = non_empty_str(data.pointer("/status/sync/revision")).or_else(|| {
        data.pointer("/status/sync/revisions")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });

    let mut sources = Vec::new();
    if let Some(single) = data.pointer("/spec/source").and_then(parse_source) {
        sources.push(single);
    }
    if let Some(multi) = data.pointer("/spec/sources").and_then(Value::as_array) {
        for item in multi {
            if let Some(source) = parse_source(item) {
                sources.push(source);
            }
        }
    }

    let destination_server = non_empty_str(data.pointer("/spec/destination/server"));
    let destination_name = non_empty_str(data.pointer("/spec/destination/name"));
    let destination_namespace = non_empty_str(data.pointer("/spec/destination/namespace"));

    let auto_sync = data
        .pointer("/spec/syncPolicy/automated")
        .filter(|v| v.is_object())
        .map(|auto| AutoSync {
            prune: auto["prune"].as_bool().unwrap_or(false),
            self_heal: auto["selfHeal"].as_bool().unwrap_or(false),
        });

    let operation = data
        .pointer("/status/operationState")
        .filter(|v| v.is_object())
        .and_then(|op| {
            let phase = non_empty_str(op.get("phase"))?;
            Some(OperationState {
                phase,
                message: non_empty_str(op.get("message")),
                started_at: non_empty_str(op.get("startedAt")),
                finished_at: non_empty_str(op.get("finishedAt")),
                revision: non_empty_str(op.pointer("/syncResult/revision"))
                    .or_else(|| non_empty_str(op.pointer("/operation/sync/revision"))),
            })
        });

    let conditions = data
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|cond| {
            let kind = non_empty_str(cond.get("type"))?;
            let message = non_empty_str(cond.get("message")).unwrap_or_default();
            Some(AppCondition { kind, message })
        })
        .collect();

    let mut resources: Vec<ManagedResource> = data
        .pointer("/status/resources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|res| {
            let kind = non_empty_str(res.get("kind"))?;
            let name = non_empty_str(res.get("name"))?;
            let health_status = non_empty_str(res.pointer("/health/status"))
                .map(|raw| HealthStatus::parse(Some(&raw)));
            Some(ManagedResource {
                group: res
                    .get("group")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                version: res
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                kind,
                namespace: non_empty_str(res.get("namespace")),
                name,
                sync_status: SyncStatus::parse(res.get("status").and_then(Value::as_str)),
                health_status,
                health_message: non_empty_str(res.pointer("/health/message")),
                requires_pruning: res["requiresPruning"].as_bool().unwrap_or(false),
                hook: res["hook"].as_bool().unwrap_or(false),
                sync_wave: res.get("syncWave").and_then(Value::as_i64),
            })
        })
        .collect();

    resources.sort_by(|a, b| {
        b.needs_attention()
            .cmp(&a.needs_attention())
            .then_with(|| a.sync_wave.unwrap_or(0).cmp(&b.sync_wave.unwrap_or(0)))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.namespace.cmp(&b.namespace))
            .then_with(|| a.name.cmp(&b.name))
    });

    ApplicationSummary {
        project,
        sync_status,
        health_status,
        health_message,
        revision,
        sources,
        destination_server,
        destination_name,
        destination_namespace,
        auto_sync,
        operation,
        conditions,
        resources,
    }
}

/// Extracts `(last_applied_desired, live_normalized)` from a live Kubernetes
/// object so Beacon can render a client-side Desired vs Live diff without an
/// external Argo CD API token.
pub fn live_vs_last_applied(live: &DynamicObject) -> Option<(Value, Value)> {
    let last_applied_raw = live
        .metadata
        .annotations
        .as_ref()?
        .get(LAST_APPLIED_ANNOTATION)?;
    let desired: Value = serde_json::from_str(last_applied_raw).ok()?;
    let live_value = serde_json::to_value(live).ok()?;
    let mut cleaned_live = ops::prepare_apply(live_value);
    strip_annotation(&mut cleaned_live, LAST_APPLIED_ANNOTATION);
    let mut cleaned_desired = ops::prepare_apply(desired);
    strip_annotation(&mut cleaned_desired, LAST_APPLIED_ANNOTATION);
    Some((cleaned_desired, cleaned_live))
}

fn strip_annotation(value: &mut Value, key: &str) {
    if let Some(annotations) = value
        .pointer_mut("/metadata/annotations")
        .and_then(Value::as_object_mut)
    {
        annotations.remove(key);
        if annotations.is_empty()
            && let Some(meta) = value.get_mut("metadata").and_then(Value::as_object_mut)
        {
            meta.remove("annotations");
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    Normal,
    Hard,
}

impl RefreshMode {
    pub fn annotation_value(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Hard => "hard",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncOptions {
    pub prune: bool,
    pub dry_run: bool,
    pub force: bool,
    pub revision: Option<String>,
}

/// Builds a JSON Patch (RFC 6902) with UID + resourceVersion preconditions to
/// request an Argo CD Refresh or Hard Refresh via annotation.
pub fn refresh_patch(current: &DynamicObject, mode: RefreshMode) -> Result<Value> {
    let uid = current
        .metadata
        .uid
        .as_deref()
        .ok_or_else(|| Error::Manifest("Application is missing metadata.uid.".into()))?;
    let rv = current
        .metadata
        .resource_version
        .as_deref()
        .ok_or_else(|| {
            Error::Manifest("Application is missing metadata.resourceVersion.".into())
        })?;
    let mut ops = vec![
        json!({ "op": "test", "path": "/metadata/uid", "value": uid }),
        json!({ "op": "test", "path": "/metadata/resourceVersion", "value": rv }),
    ];
    if current.metadata.annotations.is_none() {
        ops.push(json!({
            "op": "add",
            "path": "/metadata/annotations",
            "value": { REFRESH_ANNOTATION: mode.annotation_value() }
        }));
    } else {
        ops.push(json!({
            "op": "add",
            "path": "/metadata/annotations/argocd.argoproj.io~1refresh",
            "value": mode.annotation_value()
        }));
    }
    Ok(Value::Array(ops))
}

/// Builds a JSON Patch (RFC 6902) with UID + resourceVersion preconditions to
/// trigger an Argo CD Sync operation via `.operation.sync`.
pub fn sync_patch(current: &DynamicObject, options: &SyncOptions) -> Result<Value> {
    if current
        .data
        .pointer("/status/operationState/phase")
        .and_then(Value::as_str)
        == Some("Running")
    {
        return Err(Error::EditConflict(
            "An Argo CD operation is already running on this Application.".into(),
        ));
    }
    let uid = current
        .metadata
        .uid
        .as_deref()
        .ok_or_else(|| Error::Manifest("Application is missing metadata.uid.".into()))?;
    let rv = current
        .metadata
        .resource_version
        .as_deref()
        .ok_or_else(|| {
            Error::Manifest("Application is missing metadata.resourceVersion.".into())
        })?;

    let mut sync = serde_json::Map::new();
    sync.insert("prune".into(), Value::Bool(options.prune));
    sync.insert("dryRun".into(), Value::Bool(options.dry_run));
    let revision = options
        .revision
        .clone()
        .or_else(|| non_empty_str(current.data.pointer("/spec/source/targetRevision")));
    if let Some(revision) = revision {
        sync.insert("revision".into(), Value::String(revision));
    }
    if options.force {
        sync.insert("syncStrategy".into(), json!({ "apply": { "force": true } }));
    }

    Ok(json!([
        { "op": "test", "path": "/metadata/uid", "value": uid },
        { "op": "test", "path": "/metadata/resourceVersion", "value": rv },
        {
            "op": "add",
            "path": "/operation",
            "value": {
                "initiatedBy": { "username": ops::FIELD_MANAGER },
                "sync": Value::Object(sync)
            }
        }
    ]))
}

pub(crate) async fn refresh_application(
    client: &kube::Client,
    resource: &ApiResource,
    target: &ObjectRef,
    mode: RefreshMode,
) -> Result<DynamicObject> {
    let api: Api<DynamicObject> = match &target.namespace {
        Some(ns) => Api::namespaced_with(client.clone(), ns, resource),
        None => Api::all_with(client.clone(), resource),
    };
    let current = api.get(&target.name).await?;
    let patch_value = refresh_patch(&current, mode)?;
    let patch: json_patch::Patch =
        serde_json::from_value(patch_value).map_err(|error| Error::Manifest(error.to_string()))?;
    let params = PatchParams::apply(ops::FIELD_MANAGER);
    Ok(api
        .patch(&target.name, &params, &Patch::Json::<Value>(patch))
        .await?)
}

pub(crate) async fn sync_application(
    client: &kube::Client,
    resource: &ApiResource,
    target: &ObjectRef,
    options: &SyncOptions,
) -> Result<DynamicObject> {
    let api: Api<DynamicObject> = match &target.namespace {
        Some(ns) => Api::namespaced_with(client.clone(), ns, resource),
        None => Api::all_with(client.clone(), resource),
    };
    let current = api.get(&target.name).await?;
    let patch_value = sync_patch(&current, options)?;
    let patch: json_patch::Patch =
        serde_json::from_value(patch_value).map_err(|error| Error::Manifest(error.to_string()))?;
    let params = PatchParams::apply(ops::FIELD_MANAGER);
    Ok(api
        .patch(&target.name, &params, &Patch::Json::<Value>(patch))
        .await?)
}

/// Resolves a tracked `ManagedBy` hint to an actual Argo CD `Application`
/// object in the cluster, preferring live watch caches before listing.
pub async fn resolve_application(
    session: Arc<ClusterSession>,
    managed: &ManagedBy,
) -> Option<(Arc<Kind>, ObjectRef)> {
    let app_kind = session
        .discovery()
        .kinds()
        .iter()
        .find(|kind| is_application(&kind.resource.group, &kind.resource.kind))
        .cloned()?;
    let app_kind = Arc::new(app_kind);

    let key = WatchKey::all(app_kind.resource.clone())
        .in_namespace(managed.application_namespace.clone());
    let apps = if let Some(cached) = session.cached_objects(&key) {
        cached
    } else if let Ok(listed) = session.clone().list_objects(key).await {
        listed
    } else {
        // If listing all Applications is forbidden but we have an explicit
        // Argo CD tracking-id with a known namespace (or standard `argocd`),
        // still let explicit annotations navigate optimistically.
        return (managed.source == TrackingSource::Explicit).then(|| {
            (
                app_kind,
                ObjectRef::new(
                    managed
                        .application_namespace
                        .clone()
                        .or_else(|| Some("argocd".into())),
                    &managed.application_name,
                ),
            )
        });
    };

    let matched = apps.iter().find(|app| {
        app.metadata.name.as_deref() == Some(managed.application_name.as_str())
            && managed
                .application_namespace
                .as_deref()
                .is_none_or(|ns| app.metadata.namespace.as_deref() == Some(ns))
    })?;
    Some((app_kind, ObjectRef::of(matched)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClusterId, test_support::Fixture};
    use kube::core::GroupVersionKind;
    use std::collections::BTreeMap;

    fn app_resource() -> ApiResource {
        ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk(GROUP, "v1alpha1", "Application"),
            "applications",
        )
    }

    fn sample_application() -> Value {
        json!({
            "apiVersion": "argoproj.io/v1alpha1",
            "kind": "Application",
            "metadata": {
                "name": "payments",
                "namespace": "argocd",
                "uid": "app-uid-1",
                "resourceVersion": "42"
            },
            "spec": {
                "project": "core",
                "source": {
                    "repoURL": "https://github.com/acme/gitops.git",
                    "targetRevision": "main",
                    "path": "apps/payments"
                },
                "destination": {
                    "server": "https://kubernetes.default.svc",
                    "namespace": "prod"
                },
                "syncPolicy": {
                    "automated": { "prune": true, "selfHeal": true }
                }
            },
            "status": {
                "sync": {
                    "status": "OutOfSync",
                    "revision": "abcdef1234567890"
                },
                "health": {
                    "status": "Degraded",
                    "message": "Deployment prod/payments is degraded"
                },
                "operationState": {
                    "phase": "Succeeded",
                    "message": "successfully synced (all tasks run)",
                    "startedAt": "2026-04-08T11:00:00Z",
                    "finishedAt": "2026-04-08T11:00:12Z",
                    "syncResult": { "revision": "abcdef1234567890" }
                },
                "resources": [
                    {
                        "group": "",
                        "version": "v1",
                        "kind": "Service",
                        "namespace": "prod",
                        "name": "payments",
                        "status": "Synced",
                        "health": { "status": "Healthy" }
                    },
                    {
                        "group": "apps",
                        "version": "v1",
                        "kind": "Deployment",
                        "namespace": "prod",
                        "name": "payments",
                        "status": "OutOfSync",
                        "health": { "status": "Degraded", "message": "0/2 ready" },
                        "syncWave": 1
                    },
                    {
                        "group": "",
                        "version": "v1",
                        "kind": "ConfigMap",
                        "namespace": "prod",
                        "name": "legacy-cfg",
                        "status": "OutOfSync",
                        "requiresPruning": true
                    }
                ]
            }
        })
    }

    #[test]
    fn parses_application_summary_and_sorts_attention_resources_first() {
        let obj: DynamicObject = serde_json::from_value(sample_application()).unwrap();
        let summary = parse_application(&obj);
        assert_eq!(summary.project.as_deref(), Some("core"));
        assert_eq!(summary.sync_status, SyncStatus::OutOfSync);
        assert_eq!(summary.health_status, HealthStatus::Degraded);
        assert_eq!(summary.short_revision().as_deref(), Some("abcdef1"));
        assert_eq!(summary.sources.len(), 1);
        assert_eq!(summary.sources[0].path.as_deref(), Some("apps/payments"));
        assert_eq!(
            summary.auto_sync,
            Some(AutoSync {
                prune: true,
                self_heal: true
            })
        );
        assert_eq!(summary.out_of_sync_count(), 2);
        assert_eq!(summary.unhealthy_count(), 1);
        // Attention items (OutOfSync / requiresPruning / Degraded) come before Synced+Healthy.
        assert!(summary.resources[0].needs_attention());
        assert!(summary.resources[1].needs_attention());
        assert!(!summary.resources[2].needs_attention());
        assert_eq!(summary.resources[2].kind, "Service");
    }

    #[test]
    fn parses_tracking_id_and_instance_labels() {
        let mut obj = DynamicObject::new("web", &crate::resources::pod()).within("prod");
        obj.metadata.annotations = Some(BTreeMap::from([(
            TRACKING_ANNOTATION.into(),
            "payments:apps/Deployment:prod/web".into(),
        )]));
        let tracked = managed_by(&obj).unwrap();
        assert_eq!(tracked.application_name, "payments");
        assert_eq!(tracked.application_namespace, None);
        assert_eq!(tracked.source, TrackingSource::Explicit);

        obj.metadata.annotations = Some(BTreeMap::from([(
            TRACKING_ANNOTATION.into(),
            "team-a_payments:apps/Deployment:prod/web".into(),
        )]));
        let namespaced = managed_by(&obj).unwrap();
        assert_eq!(namespaced.application_namespace.as_deref(), Some("team-a"));
        assert_eq!(namespaced.application_name, "payments");

        obj.metadata.annotations = None;
        obj.metadata.labels = Some(BTreeMap::from([(INSTANCE_LABEL.into(), "checkout".into())]));
        let labeled = managed_by(&obj).unwrap();
        assert_eq!(labeled.application_name, "checkout");
        assert_eq!(labeled.source, TrackingSource::InstanceLabel);
    }

    #[test]
    fn extracts_last_applied_vs_live_diff_cleanly() {
        let desired = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": { "name": "cfg", "namespace": "prod" },
            "data": { "mode": "desired" }
        });
        let live: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {
                "name": "cfg",
                "namespace": "prod",
                "resourceVersion": "99",
                "annotations": {
                    LAST_APPLIED_ANNOTATION: desired.to_string()
                }
            },
            "data": { "mode": "drifted" }
        }))
        .unwrap();
        let (before, after) = live_vs_last_applied(&live).unwrap();
        assert_eq!(before["data"]["mode"], "desired");
        assert_eq!(after["data"]["mode"], "drifted");
        assert!(after.pointer("/metadata/annotations").is_none());
    }

    #[test]
    fn sync_patch_rejects_already_running_operation() {
        let mut raw = sample_application();
        raw["status"]["operationState"]["phase"] = json!("Running");
        let obj: DynamicObject = serde_json::from_value(raw).unwrap();
        let err = sync_patch(&obj, &SyncOptions::default()).unwrap_err();
        assert!(matches!(err, Error::EditConflict(_)));
    }

    #[tokio::test]
    async fn refresh_and_sync_patch_application_and_resolve_reverse_tracking() {
        let fixture = Fixture::start(vec![sample_application()]).await;
        let app_kind = Kind {
            resource: app_resource(),
            namespaced: true,
            verbs: vec!["get".into(), "list".into(), "watch".into(), "patch".into()],
        };
        let session = Arc::new(ClusterSession::for_testing(
            ClusterId::new("argocd-test"),
            fixture.url.clone(),
            vec![app_kind.clone()],
        ));
        let target = ObjectRef::new(Some("argocd".into()), "payments");

        session
            .clone()
            .refresh_argocd_application(
                app_kind.resource.clone(),
                target.clone(),
                RefreshMode::Hard,
            )
            .await
            .unwrap();
        let after_refresh = fixture.object("Application", "payments");
        assert_eq!(
            after_refresh.pointer("/metadata/annotations/argocd.argoproj.io~1refresh"),
            Some(&json!("hard"))
        );

        session
            .clone()
            .sync_argocd_application(
                app_kind.resource.clone(),
                target.clone(),
                SyncOptions {
                    prune: true,
                    dry_run: false,
                    force: true,
                    revision: None,
                },
            )
            .await
            .unwrap();
        let after_sync = fixture.object("Application", "payments");
        assert_eq!(
            after_sync.pointer("/operation/sync/prune"),
            Some(&json!(true))
        );
        assert_eq!(
            after_sync.pointer("/operation/sync/syncStrategy/apply/force"),
            Some(&json!(true))
        );
        assert_eq!(
            after_sync.pointer("/operation/sync/revision"),
            Some(&json!("main"))
        );

        let managed = ManagedBy {
            provider: GitOpsProvider::ArgoCd,
            application_name: "payments".into(),
            application_namespace: None,
            source: TrackingSource::InstanceLabel,
        };
        let (resolved_kind, resolved_ref) = resolve_application(session, &managed).await.unwrap();
        assert_eq!(resolved_kind.resource.kind, "Application");
        assert_eq!(resolved_ref, target);
    }
}
