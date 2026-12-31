//! Beacon's Kubernetes domain layer.
//!
//! This crate owns everything that talks to a cluster: kubeconfig handling,
//! discovery, watches, the object store and the write operations. It has no
//! dependency on GPUI, and it must stay that way -- the UI is one consumer of
//! this crate, a headless CLI or an integration test is another.

pub mod access;
pub mod aggregate_logs;
pub mod argo;
pub mod argocd;
pub mod config;
pub mod config_refs;
pub mod connection;
pub mod data;
pub mod debug;
pub mod diagnostics;
pub mod discovery;
pub mod edit;
pub mod error;
pub mod exec;
pub mod export;
mod file_exec;
pub mod files;
pub mod forward;
pub mod helm;
pub mod jobs;
mod kubectl;
pub mod labels;
pub mod local_terminal;
pub mod logs;
pub mod metrics;
pub mod network;
pub mod node_maintenance;
pub mod ops;
pub mod overview;
mod pty;
pub mod rbac;
pub mod relationships;
pub mod resource_metrics;
pub mod resources;
pub mod rollout;
pub mod schema;
pub mod search;
pub mod session;
pub mod shell_env;
pub mod sources;
pub mod store;
pub mod terminal;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod transfer;
pub mod watch;
pub mod workflow_ops;

pub use access::Rules;
pub use data::{Entry as DataEntry, Field as DataField};
pub use discovery::{Discovery, Kind};
pub use error::{Error, Result};
pub use exec::Output;
pub use forward::{Forward, ForwardId};
pub use helm::Release;
/// Re-exported so that consumers can name and build the types this crate hands
/// them without taking their own `kube` dependency -- and without it being a
/// different `kube`, which is a whole class of confusing type errors.
pub use kube::api::{ApiResource, DynamicObject};
pub use kube::core::GroupVersionKind;
pub use logs::{LogBuffer, LogEvent, LogOptions};
pub use metrics::{Metrics, MetricsScope, Usage};
pub use ops::{Applied, Conflict, DeleteTarget, Operation};

pub use session::{ClusterSession, Health};
pub use store::{Delta, DeltaBatch, ObjectRef, ResourceStore};
pub use terminal::{Terminal, TerminalEvent};
pub use watch::{Subscription, WatchKey, WatchSummary};

use std::fmt;

/// Identifies a connection, including its optional local source scope. The
/// original context name remains available for API selection and kubectl.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClusterId(String, Option<String>);

impl ClusterId {
    pub fn new(context_name: impl Into<String>) -> Self {
        Self(context_name.into(), None)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The API/kubectl context, without Beacon's source identity prefix.
    pub fn context_name(&self) -> &str {
        self.1.as_deref().unwrap_or(&self.0)
    }
    pub fn from_source(source: &str, file: u64, context: &str) -> Self {
        Self(
            format!("beacon-source/{source}/{file:016x}/{context}"),
            Some(context.to_owned()),
        )
    }

    /// Only the presentation is shortened; Display and as_str retain the context ID.
    pub fn display_name(&self) -> &str {
        config::EksCluster::parse(self.context_name()).map_or(self.context_name(), |eks| eks.name)
    }
}

impl fmt::Display for ClusterId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
