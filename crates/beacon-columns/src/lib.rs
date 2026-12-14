//! Column definitions for the generic resource table.
//!
//! Beacon never writes a Rust type per Kubernetes resource. A list view is
//! driven entirely by a [`ColumnSet`], resolved in this order:
//!
//! 1. a built-in table for well-known resources (kubectl's own columns),
//! 2. the CRD's `additionalPrinterColumns`, evaluated as a field path at
//!    runtime,
//! 3. a fallback of Name / Namespace / Age.
//!
//! Only steps 1 and 3 need code. Step 2 is data, which is why an unknown CRD
//! lists correctly on the day it is installed.

pub mod age;
pub mod builtin;
pub mod containers;
pub mod event;
pub mod node;
pub mod path;
pub mod pod;
pub mod printer;
mod workflow;

pub use age::{format_age, format_duration};
pub use event::EventSummary;
/// Re-exported so that consumers do not have to pick a `jiff` version to match
/// the one `k8s-openapi` models timestamps with.
pub use k8s_openapi::jiff::Timestamp;
pub use pod::PodSummary;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use serde_json::Value;

/// What a row is using, when the cluster can say.
///
/// Deliberately a second, tiny copy of `beacon_kube::Usage` rather than a
/// shared type: the rule that `beacon-kube` depends on nothing of ours is
/// worth more than saving two fields, and the conversion is three lines in
/// the layer that already knows about both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Thousandths of a core, the unit Kubernetes itself asks for.
    pub cpu_millis: i64,
    pub memory_bytes: i64,
}

impl Usage {
    /// `250m`, the way a resource request is written.
    pub fn cpu(&self) -> String {
        format!("{}m", self.cpu_millis)
    }

    /// `1.4Gi`, rounded the way a person reads it rather than exactly.
    pub fn memory(&self) -> String {
        const UNITS: [(&str, f64); 4] = [
            ("Gi", 1024.0 * 1024.0 * 1024.0),
            ("Mi", 1024.0 * 1024.0),
            ("Ki", 1024.0),
            ("", 1.0),
        ];

        let bytes = self.memory_bytes as f64;
        for (unit, size) in UNITS {
            if bytes >= size {
                let value = bytes / size;
                return if value >= 100.0 || unit.is_empty() {
                    format!("{}{unit}", value.round() as i64)
                } else {
                    format!("{value:.1}{unit}")
                };
            }
        }
        "0".to_string()
    }
}

/// One object, as a column needs to see it.
///
/// Split the way a `DynamicObject` is split: typed metadata, and the rest of
/// the object as JSON. `now` is passed in rather than read, so that a whole
/// frame's cells agree about what time it is and so that ages are testable.
pub struct Cell<'a> {
    pub metadata: &'a ObjectMeta,
    /// Everything that is not `apiVersion`, `kind` or `metadata` -- in practice
    /// `spec` and `status`.
    pub data: &'a Value,
    pub now: Timestamp,
    /// CPU and memory, when metrics-server is installed and has an answer for
    /// this object. `None` renders as `<none>` rather than as a zero, because
    /// "no metrics-server" and "using nothing" are different things.
    pub usage: Option<Usage>,
}

/// A value ready to be painted into a table cell.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CellValue {
    Text(String),
    /// The field was absent. Rendered as kubectl's `<none>`, in muted colour.
    #[default]
    Missing,
}

impl CellValue {
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    /// What the cell displays, including the placeholder for missing values.
    pub fn display(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Missing => "<none>",
        }
    }

    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

impl From<Option<String>> for CellValue {
    fn from(value: Option<String>) -> Self {
        value.map(Self::Text).unwrap_or(Self::Missing)
    }
}

impl From<Option<&str>> for CellValue {
    fn from(value: Option<&str>) -> Self {
        value.map(Self::text).unwrap_or(Self::Missing)
    }
}

/// Renders a JSON value the way kubectl prints it in a column.
impl From<&Value> for CellValue {
    fn from(value: &Value) -> Self {
        match value {
            Value::Null => Self::Missing,
            Value::String(text) if text.is_empty() => Self::Missing,
            Value::String(text) => Self::Text(text.clone()),
            Value::Bool(value) => Self::Text(value.to_string()),
            Value::Number(value) => Self::Text(value.to_string()),
            // Arrays and objects have no column representation; kubectl prints
            // their JSON, which at least shows what is there.
            other => Self::Text(other.to_string()),
        }
    }
}

impl CellValue {
    /// Renders what a field path selected.
    ///
    /// A path is multi-valued -- `.status.addresses[*].value` is every address
    /// -- and kubectl prints all of them, comma separated.
    pub fn from_nodes(nodes: &[&Value]) -> Self {
        match nodes {
            [] => Self::Missing,
            [single] => Self::from(*single),
            many => {
                let joined: Vec<_> = many
                    .iter()
                    .map(|node| Self::from(*node).display().to_string())
                    .collect();
                Self::Text(joined.join(","))
            }
        }
    }

    /// Renders a timestamp the way kubectl renders a `type: date` column: as
    /// how long ago it was, not as the timestamp itself.
    pub fn from_date(nodes: &[&Value], now: Timestamp) -> Self {
        let Some(Value::String(text)) = nodes.first().copied() else {
            return Self::from_nodes(nodes);
        };
        match text.parse::<Timestamp>() {
            Ok(timestamp) => Self::text(format_duration(now.duration_since(timestamp).as_secs())),
            // Not a timestamp after all. The CRD said it was one, but showing
            // what is actually there beats showing nothing.
            Err(_) => Self::text(text.clone()),
        }
    }

    /// An absolute UTC time. Go's zero time means the execution has not
    /// started or finished yet, rather than an event in year one.
    pub fn from_timestamp(nodes: &[&Value]) -> Self {
        nodes
            .first()
            .and_then(|value| value.as_str())
            .filter(|value| !value.starts_with("0001-"))
            .and_then(|value| value.parse::<Timestamp>().ok())
            .map(|time| Self::text(time.strftime("%Y-%m-%d %H:%M:%S UTC").to_string()))
            .unwrap_or_default()
    }
}

/// How a column claims horizontal space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColumnWidth {
    /// Fixed pixels -- for columns whose content has a known shape (Age, Ready).
    Fixed(f32),
    /// Takes a share of the leftover space, proportional to the weight.
    Flex(f32),
}

/// Where a cell's content comes from.
#[derive(Clone)]
pub enum ColumnSource {
    Name,
    Namespace,
    /// Per-container Pod health, rendered as dots by the UI.
    Containers,
    /// Node taint count, with individual taints shown in the UI tooltip.
    Taints,
    /// Derived from `metadata.creationTimestamp`.
    Age,
    /// A field path from a CRD's `additionalPrinterColumns`, evaluated against
    /// the object at render time. See [`path`] for the supported subset.
    JsonPath {
        expression: String,
        kind: PathKind,
    },
    /// A built-in computation that needs more than one field -- a Pod's
    /// `Ready` count, a Deployment's `Up-to-date`, and so on.
    ///
    /// These read the object on demand, and only for the rows on screen.
    Computed(fn(&Cell<'_>) -> CellValue),
}

impl std::fmt::Debug for ColumnSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Name => f.write_str("Name"),
            Self::Namespace => f.write_str("Namespace"),
            Self::Containers => f.write_str("Containers"),
            Self::Taints => f.write_str("Taints"),
            Self::Age => f.write_str("Age"),
            Self::JsonPath { expression, kind } => {
                write!(f, "JsonPath({expression:?}, {kind:?})")
            }
            Self::Computed(_) => f.write_str("Computed(..)"),
        }
    }
}

/// How a field path's value is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// Whatever is there, as text.
    Value,
    /// A CRD's `type: date` column. kubectl prints these as how long ago the
    /// timestamp was, which is why a CRD's own `Age` column looks like every
    /// other Age column.
    Date,
    /// An absolute timestamp, rather than an elapsed age.
    Timestamp,
}

#[derive(Debug, Clone)]
pub struct ColumnDef {
    pub header: String,
    pub width: ColumnWidth,
    pub source: ColumnSource,
    compiled_path: Option<path::Compiled>,
}

impl ColumnDef {
    pub fn new(header: impl Into<String>, width: ColumnWidth, source: ColumnSource) -> Self {
        let compiled_path = match &source {
            ColumnSource::JsonPath { expression, .. } => path::Compiled::parse(expression),
            _ => None,
        };
        Self {
            header: header.into(),
            width,
            source,
            compiled_path,
        }
    }

    /// Computes this column's value for one object.
    pub fn resolve(&self, cell: &Cell<'_>) -> CellValue {
        match &self.source {
            ColumnSource::Name => cell.metadata.name.clone().into(),
            ColumnSource::Namespace => cell.metadata.namespace.clone().into(),
            ColumnSource::Containers => CellValue::text(containers::description(cell.data)),
            ColumnSource::Taints => CellValue::text(node::taint_count(cell.data).to_string()),
            ColumnSource::Age => cell
                .metadata
                .creation_timestamp
                .as_ref()
                .map(|created| CellValue::text(format_age(created, cell.now)))
                .unwrap_or_default(),
            ColumnSource::JsonPath { expression, kind } => {
                Self::resolve_path(self.compiled_path.as_ref(), expression, *kind, cell)
            }
            ColumnSource::Computed(compute) => compute(cell),
        }
    }

    /// Resolves a `Timestamp` or `Date` JSONPath column's underlying instant using
    /// the pre-compiled path when available.
    pub fn resolve_timestamp(&self, metadata: &ObjectMeta, data: &Value) -> Option<Timestamp> {
        let ColumnSource::JsonPath {
            expression,
            kind: PathKind::Timestamp | PathKind::Date,
        } = &self.source
        else {
            return None;
        };
        if let Some(compiled) = &self.compiled_path {
            if let Some(fast) = compiled.evaluate_metadata_fast(metadata) {
                return match fast {
                    path::MetadataFast::Timestamp(ts) => ts,
                    path::MetadataFast::Text(text) => text
                        .filter(|value| !value.starts_with("0001-"))
                        .and_then(|value| value.parse().ok()),
                };
            }
            let rebuilt;
            let root = if compiled.is_metadata() {
                rebuilt = serde_json::json!({ "metadata": metadata });
                &rebuilt
            } else {
                data
            };
            return compiled
                .evaluate(root)
                .first()
                .and_then(|value| value.as_str())
                .filter(|value| !value.starts_with("0001-"))
                .and_then(|value| value.parse().ok());
        }
        path::timestamp(expression, metadata, data)
    }

    fn resolve_path(
        compiled: Option<&path::Compiled>,
        expression: &str,
        kind: PathKind,
        cell: &Cell<'_>,
    ) -> CellValue {
        let owned;
        let compiled = match compiled {
            Some(compiled) => compiled,
            None => match path::Compiled::parse(expression) {
                Some(parsed) => {
                    owned = parsed;
                    &owned
                }
                None => return CellValue::Missing,
            },
        };

        if let Some(fast) = compiled.evaluate_metadata_fast(cell.metadata) {
            return match fast {
                path::MetadataFast::Timestamp(ts) => match (ts, kind) {
                    (Some(ts), PathKind::Date) => {
                        CellValue::text(format_duration(cell.now.duration_since(ts).as_secs()))
                    }
                    (Some(ts), PathKind::Timestamp) => {
                        CellValue::text(ts.strftime("%Y-%m-%d %H:%M:%S UTC").to_string())
                    }
                    (Some(ts), PathKind::Value) => CellValue::text(ts.to_string()),
                    (None, _) => CellValue::Missing,
                },
                path::MetadataFast::Text(text) => match (text, kind) {
                    (Some(text), PathKind::Date) => match text.parse::<Timestamp>() {
                        Ok(ts) => {
                            CellValue::text(format_duration(cell.now.duration_since(ts).as_secs()))
                        }
                        Err(_) => CellValue::text(text),
                    },
                    (Some(text), PathKind::Timestamp) if text.starts_with("0001-") => {
                        CellValue::Missing
                    }
                    (Some(text), PathKind::Timestamp) => match text.parse::<Timestamp>() {
                        Ok(ts) => CellValue::text(ts.strftime("%Y-%m-%d %H:%M:%S UTC").to_string()),
                        Err(_) => CellValue::text(text),
                    },
                    (Some(text), PathKind::Value) => CellValue::text(text),
                    (None, _) => CellValue::Missing,
                },
            };
        }

        // `data` is the object without its metadata, so a path rooted at
        // `metadata` that fell past the typed fast path serializes metadata on demand.
        let rebuilt;
        let root = if compiled.is_metadata() {
            rebuilt = serde_json::json!({ "metadata": cell.metadata });
            &rebuilt
        } else {
            cell.data
        };

        let nodes = compiled.evaluate(root);
        match kind {
            PathKind::Value => CellValue::from_nodes(&nodes),
            PathKind::Date => CellValue::from_date(&nodes, cell.now),
            PathKind::Timestamp => CellValue::from_timestamp(&nodes),
        }
    }
}

/// The columns for one resource kind.
#[derive(Debug, Clone)]
pub struct ColumnSet {
    pub columns: Vec<ColumnDef>,
}

impl ColumnSet {
    /// The columns for a kind, resolved in the order the design calls for: the
    /// built-in table kubectl has compiled in, then the CRD's own
    /// `additionalPrinterColumns`, then a fallback of Name / Namespace / Age.
    ///
    /// Only the first and last are code. The middle one is data the cluster
    /// published, which is why a CRD installed this morning lists correctly
    /// this afternoon.
    ///
    /// Beacon diverges from kubectl in one place here. A CRD that declares no
    /// columns at all gets `Age` rather than kubectl's `Created At`, which
    /// prints a raw timestamp; in a window next to fifteen other resource
    /// kinds, an age that matches all of them is worth more than the exact
    /// string.
    pub fn resolve(
        group: &str,
        kind: &str,
        namespaced: bool,
        printer_columns: Option<&Value>,
    ) -> Self {
        let mut columns = builtin::column_set(group, kind, namespaced)
            .or_else(|| printer::column_set(printer_columns?, namespaced))
            .unwrap_or_else(|| Self::fallback(namespaced));
        if (group, kind) == ("argoproj.io", "Workflow") {
            workflow::add_execution_times(&mut columns);
        }
        columns
    }

    /// [`ColumnSet::resolve`] for a kind that published no printer columns.
    pub fn for_kind(group: &str, kind: &str, namespaced: bool) -> Self {
        Self::resolve(group, kind, namespaced, None)
    }

    /// The columns used when nothing better is known about a resource.
    pub fn fallback(namespaced: bool) -> Self {
        let mut columns = vec![ColumnDef::new(
            "Name",
            ColumnWidth::Flex(2.0),
            ColumnSource::Name,
        )];

        if namespaced {
            columns.push(ColumnDef::new(
                "Namespace",
                ColumnWidth::Flex(1.0),
                ColumnSource::Namespace,
            ));
        }

        columns.push(ColumnDef::new(
            "Age",
            ColumnWidth::Fixed(72.0),
            ColumnSource::Age,
        ));

        Self { columns }
    }

    pub fn headers(&self) -> Vec<&str> {
        self.columns.iter().map(|c| c.header.as_str()).collect()
    }

    pub fn len(&self) -> usize {
        self.columns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
    use serde_json::json;

    fn now() -> Timestamp {
        "2026-09-20T12:00:00Z".parse().expect("fixed clock")
    }

    fn metadata() -> ObjectMeta {
        ObjectMeta {
            name: Some("api-7f9".into()),
            namespace: Some("payments".into()),
            creation_timestamp: Some(Time("2026-09-17T12:00:00Z".parse().expect("fixed"))),
            ..Default::default()
        }
    }

    fn json_path(expression: &str) -> ColumnSource {
        ColumnSource::JsonPath {
            expression: expression.to_string(),
            kind: PathKind::Value,
        }
    }

    fn resolve(source: ColumnSource, data: &Value) -> CellValue {
        let metadata = metadata();
        ColumnDef::new("c", ColumnWidth::Fixed(10.0), source).resolve(&Cell {
            metadata: &metadata,
            data,
            now: now(),
            usage: None,
        })
    }

    #[test]
    fn missing_values_render_as_none() {
        assert_eq!(CellValue::Missing.display(), "<none>");
        assert_eq!(CellValue::from(None::<String>).display(), "<none>");
        assert_eq!(CellValue::from(None::<&str>).display(), "<none>");
        assert_eq!(
            CellValue::from(Some("kube-system")).display(),
            "kube-system"
        );
    }

    #[test]
    fn metadata_columns_come_from_metadata() {
        let data = json!({});
        assert_eq!(resolve(ColumnSource::Name, &data).display(), "api-7f9");
        assert_eq!(
            resolve(ColumnSource::Namespace, &data).display(),
            "payments"
        );
        assert_eq!(resolve(ColumnSource::Age, &data).display(), "3d");
    }

    #[test]
    fn a_field_path_reads_the_object() {
        let data = json!({ "status": { "phase": "Running" }, "spec": { "replicas": 3 } });
        assert_eq!(
            resolve(json_path(".status.phase"), &data).display(),
            "Running"
        );
        assert_eq!(resolve(json_path(".spec.replicas"), &data).display(), "3");
    }

    /// `data` holds no metadata, so a path rooted there has to be answered from
    /// the typed struct -- CRDs do write `.metadata.labels.*` columns.
    #[test]
    fn a_field_path_can_still_reach_metadata() {
        let data = json!({});
        assert_eq!(
            resolve(json_path(".metadata.name"), &data).display(),
            "api-7f9"
        );
    }

    #[test]
    fn a_path_that_resolves_to_nothing_renders_as_none() {
        let data = json!({ "status": {} });
        assert!(resolve(json_path(".status.phase"), &data).is_missing());
        assert!(resolve(json_path(".spec.replicas"), &data).is_missing());
    }

    /// An empty string is a present-but-blank field. kubectl shows `<none>`
    /// rather than a cell that looks like a rendering failure.
    #[test]
    fn an_empty_string_is_a_missing_value() {
        let data = json!({ "status": { "phase": "" } });
        assert!(resolve(json_path(".status.phase"), &data).is_missing());
    }

    #[test]
    fn cluster_scoped_fallback_has_no_namespace_column() {
        assert_eq!(ColumnSet::fallback(false).headers(), ["Name", "Age"]);
    }

    #[test]
    fn namespaced_fallback_has_a_namespace_column() {
        assert_eq!(
            ColumnSet::fallback(true).headers(),
            ["Name", "Namespace", "Age"]
        );
    }

    /// The resolution order, in one test: a kind we know beats the CRD's own
    /// columns, a CRD's columns beat the fallback, and the fallback is what is
    /// left.
    #[test]
    fn columns_resolve_builtin_then_crd_then_fallback() {
        let declared = json!([
            { "name": "Source", "type": "string", "jsonPath": ".spec.source" }
        ]);

        assert_eq!(
            ColumnSet::resolve("", "Pod", true, Some(&declared)).headers(),
            [
                "Name",
                "Namespace",
                "Containers",
                "Owner",
                "Pod IP",
                "Ready",
                "Status",
                "Restarts",
                "CPU",
                "Memory",
                "Age"
            ],
            "a built-in table wins over whatever else is published"
        );

        assert_eq!(
            ColumnSet::resolve("k3s.cattle.io", "Addon", true, Some(&declared)).headers(),
            ["Name", "Namespace", "Source"],
            "a CRD's own columns beat the fallback"
        );

        assert_eq!(
            ColumnSet::resolve("hub.traefik.io", "ApiAccess", true, None).headers(),
            ["Name", "Namespace", "Age"],
            "and the fallback is what is left"
        );
    }

    /// A CRD that happens to be called Pod is not a Pod.
    #[test]
    fn the_builtin_table_is_keyed_on_the_group_too() {
        assert_eq!(
            ColumnSet::for_kind("example.com", "Pod", true).headers(),
            ["Name", "Namespace", "Age"]
        );
    }

    /// The Pod columns have to agree with `pod::summarize` end to end, since
    /// the table renders through these.
    #[test]
    fn the_pod_columns_compute_what_kubectl_prints() {
        let data = json!({
            "spec": { "containers": [{"name":"api"}, {"name":"worker"}] },
            "status": {
                "phase": "Running",
                "conditions": [{ "type": "Ready", "status": "True" }],
                "containerStatuses": [
                    { "name":"api", "ready": true, "restartCount": 0, "state": { "running": {} } },
                    { "name":"worker", "ready": true, "restartCount": 0, "state": { "running": {} } }
                ]
            }
        });

        let metadata = metadata();
        let cell = Cell {
            metadata: &metadata,
            data: &data,
            now: now(),
            usage: None,
        };

        let values: Vec<_> = ColumnSet::for_kind("", "Pod", true)
            .columns
            .iter()
            .map(|column| column.resolve(&cell).display().to_string())
            .collect();

        assert_eq!(
            values,
            [
                "api-7f9",
                "payments",
                "api: Running · Ready · 0 restarts\nworker: Running · Ready · 0 restarts",
                "<none>",
                "<none>",
                "2/2",
                "Running",
                "0",
                "<none>",
                "<none>",
                "3d"
            ]
        );
    }

    #[test]
    fn pod_owner_lists_direct_references_and_pod_ip_handles_unassigned_and_ipv6() {
        let columns = ColumnSet::for_kind("", "Pod", true);
        let owner = columns
            .columns
            .iter()
            .find(|column| column.header == "Owner")
            .unwrap();
        let ip = columns
            .columns
            .iter()
            .find(|column| column.header == "Pod IP")
            .unwrap();
        let mut metadata = metadata();
        metadata.owner_references = Some(serde_json::from_value(json!([
            {"apiVersion":"v1","kind":"ConfigMap","name":"settings","uid":"settings"},
            {"apiVersion":"apps/v1","kind":"ReplicaSet","name":"api-7f9","uid":"rs","controller":true}
        ])).unwrap());
        for address in ["10.0.1.23", "fd00::123"] {
            let data = json!({"status":{"podIP":address}});
            let cell = Cell {
                metadata: &metadata,
                data: &data,
                now: now(),
                usage: None,
            };
            assert_eq!(
                owner.resolve(&cell).display(),
                "ConfigMap/settings, ReplicaSet/api-7f9"
            );
            assert_eq!(ip.resolve(&cell).display(), address);
        }
        metadata.owner_references.as_mut().unwrap().pop();
        let data = json!({"status": {"podIP":""}});
        let cell = Cell {
            metadata: &metadata,
            data: &data,
            now: now(),
            usage: None,
        };
        assert_eq!(owner.resolve(&cell).display(), "ConfigMap/settings");
        assert!(ip.resolve(&cell).is_missing());
        metadata.owner_references = None;
        let data = json!({});
        let cell = Cell {
            metadata: &metadata,
            data: &data,
            now: now(),
            usage: None,
        };
        assert!(owner.resolve(&cell).is_missing());
        assert!(ip.resolve(&cell).is_missing());
    }

    #[test]
    #[ignore = "performance benchmark; run with --ignored --nocapture"]
    fn bench_pod_columns_and_snapshot_scale() {
        use std::hint::black_box;
        use std::time::Instant;

        let columns = ColumnSet::for_kind("", "Pod", true);
        let now = now();
        let make_pods = |count: usize| -> Vec<(ObjectMeta, Value)> {
            (0..count)
                .map(|i| {
                    let mut meta = ObjectMeta {
                        name: Some(format!("pod-{i:05}")),
                        namespace: Some(format!("ns-{:02}", i % 25)),
                        creation_timestamp: Some(Time("2026-04-06T12:00:00Z".parse().unwrap())),
                        ..Default::default()
                    };
                    if i.is_multiple_of(37) {
                        meta.deletion_timestamp =
                            Some(Time("2026-04-08T11:59:00Z".parse().unwrap()));
                    }
                    let state = match i % 10 {
                        0 => json!({ "waiting": { "reason": "CrashLoopBackOff" } }),
                        1 => json!({ "terminated": { "exitCode": 0, "reason": "Completed" } }),
                        _ => json!({ "running": { "startedAt": "2026-04-06T12:00:10Z" } }),
                    };
                    let data = json!({
                        "spec": {
                            "nodeName": format!("node-{:02}", i % 50),
                            "containers": [
                                { "name": "app" },
                                { "name": "sidecar" }
                            ]
                        },
                        "status": {
                            "phase": if i % 10 == 1 { "Succeeded" } else { "Running" },
                            "podIP": format!("10.244.{}.{}", (i / 250) % 255, i % 250 + 1),
                            "conditions": [
                                { "type": "Ready", "status": if i.is_multiple_of(10) { "False" } else { "True" } }
                            ],
                            "containerStatuses": [
                                {
                                    "name": "app",
                                    "ready": i % 10 >= 2,
                                    "restartCount": (i % 15) as i64,
                                    "state": state,
                                    "lastState": { "terminated": { "finishedAt": "2026-04-08T10:00:00Z" } }
                                },
                                {
                                    "name": "sidecar",
                                    "ready": true,
                                    "restartCount": 0,
                                    "state": { "running": {} }
                                }
                            ]
                        }
                    });
                    (meta, data)
                })
                .collect()
        };

        for count in [5_000usize, 10_000usize] {
            let pods = make_pods(count);

            let t0 = Instant::now();
            let mut snap_checksum = 0usize;
            for (meta, data) in &pods {
                let snap = pod::snapshot(meta, data);
                snap_checksum += snap.status.len() + snap.ready.len();
            }
            let snapshot_ms = t0.elapsed().as_secs_f64() * 1_000.0;

            let t1 = Instant::now();
            let mut cell_checksum = 0usize;
            for (i, (meta, data)) in pods.iter().enumerate() {
                let cell = Cell {
                    metadata: meta,
                    data,
                    now,
                    usage: Some(Usage {
                        cpu_millis: (i % 2000) as i64,
                        memory_bytes: ((i % 1024 + 64) as i64) * 1024 * 1024,
                    }),
                };
                for column in &columns.columns {
                    cell_checksum += column.resolve(&cell).display().len();
                }
            }
            let resolve_ms = t1.elapsed().as_secs_f64() * 1_000.0;

            black_box((snap_checksum, cell_checksum));
            println!(
                "[beacon-columns] pods={count} cols={} snapshot_all={snapshot_ms:.2}ms \
                 resolve_all_cells={resolve_ms:.2}ms",
                columns.columns.len(),
            );
        }
    }
}
