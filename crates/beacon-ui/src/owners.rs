//! Owner identities and the ReplicaSet lookup shared by Pod lists and details.
use beacon_kube::{ApiResource, ClusterSession, DynamicObject, Kind, ObjectRef};
use futures::{StreamExt as _, stream};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnerLink {
    pub api_version: String,
    pub kind: String,
    pub name: String,
    pub uid: String,
}

impl OwnerLink {
    pub fn label(&self) -> String {
        format!("{}/{}", self.kind, self.name)
    }

    pub fn destination(
        &self,
        kinds: &[Kind],
        namespace: Option<&str>,
    ) -> Option<(Arc<Kind>, ObjectRef)> {
        let kind = owner_kind(kinds, &self.api_version, &self.kind)?;
        let namespace = if kind.namespaced {
            namespace.map(str::to_owned)
        } else {
            None
        };
        Some((
            Arc::new(kind.clone()),
            ObjectRef::new(namespace, self.name.clone()),
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ReplicaSetOwner {
    target: ObjectRef,
    uid: String,
}

impl ReplicaSetOwner {
    fn new(
        object: &DynamicObject,
        api_version: &str,
        kind: &str,
        name: &str,
        uid: &str,
    ) -> Option<Self> {
        (kind == "ReplicaSet" && api_version.starts_with("apps/")).then(|| Self {
            target: ObjectRef::new(object.metadata.namespace.clone(), name),
            uid: uid.to_owned(),
        })
    }
}

pub(crate) type ResolvedOwners = BTreeMap<ReplicaSetOwner, Vec<OwnerLink>>;

pub(crate) fn owner_links(object: &DynamicObject) -> Vec<OwnerLink> {
    object
        .metadata
        .owner_references
        .iter()
        .flatten()
        .map(|owner| OwnerLink {
            api_version: owner.api_version.clone(),
            kind: owner.kind.clone(),
            name: owner.name.clone(),
            uid: owner.uid.clone(),
        })
        .collect()
}

pub(crate) fn replica_set_targets(
    object: &DynamicObject,
) -> impl Iterator<Item = ReplicaSetOwner> + '_ {
    object
        .metadata
        .owner_references
        .iter()
        .flatten()
        .filter_map(|owner| {
            ReplicaSetOwner::new(
                object,
                &owner.api_version,
                &owner.kind,
                &owner.name,
                &owner.uid,
            )
        })
}

pub(crate) fn displayed_owners(
    object: &DynamicObject,
    resolved: &ResolvedOwners,
) -> Vec<OwnerLink> {
    owner_links(object)
        .into_iter()
        .flat_map(|owner| {
            ReplicaSetOwner::new(
                object,
                &owner.api_version,
                &owner.kind,
                &owner.name,
                &owner.uid,
            )
            .and_then(|key| resolved.get(&key))
            .filter(|parents| !parents.is_empty())
            .cloned()
            .unwrap_or_else(|| vec![owner])
        })
        .collect()
}

/// References may use an older version. Match the group and use the served API.
pub(crate) fn owner_kind<'a>(kinds: &'a [Kind], api_version: &str, name: &str) -> Option<&'a Kind> {
    let group = api_version.rsplit_once('/').map_or("", |(group, _)| group);
    kinds
        .iter()
        .find(|kind| kind.resource.group == group && kind.resource.kind == name)
}

pub(crate) fn replica_set_resource(session: &ClusterSession) -> Option<ApiResource> {
    owner_kind(session.discovery().kinds(), "apps/v1", "ReplicaSet")
        .map(|kind| kind.resource.clone())
}

pub(crate) fn replica_set_parents(uid: &str, replica_set: &DynamicObject) -> Vec<OwnerLink> {
    if replica_set.metadata.uid.as_deref() != Some(uid) {
        return Vec::new();
    }
    owner_links(replica_set)
}

pub(crate) struct ReplicaSetResolution {
    pub resolved: ResolvedOwners,
    pub failed: BTreeSet<ReplicaSetOwner>,
}

pub(crate) async fn resolve_replica_sets(
    session: Arc<ClusterSession>,
    resource: ApiResource,
    targets: BTreeSet<ReplicaSetOwner>,
) -> ReplicaSetResolution {
    let mut by_namespace: BTreeMap<Option<String>, Vec<ReplicaSetOwner>> = BTreeMap::new();
    for key in targets {
        by_namespace
            .entry(key.target.namespace.clone())
            .or_default()
            .push(key);
    }

    let mut resolved = ResolvedOwners::new();
    let mut failed = BTreeSet::new();
    let mut individual = Vec::new();

    // When a namespace needs several ReplicaSets, one metadata-only LIST
    // replaces an N+1 GET storm. Fall back to per-object GETs when `list` is
    // denied or only 1-2 ReplicaSets are needed.
    for (namespace, keys) in by_namespace {
        if keys.len() >= 3 {
            match beacon_kube::search::owner_metadata_in(&session, &resource, namespace.as_deref())
                .await
            {
                Ok(items) => {
                    let by_name: std::collections::HashMap<_, _> = items
                        .into_iter()
                        .map(|item| (item.name.clone(), item))
                        .collect();
                    for key in keys {
                        let parents = by_name
                            .get(&key.target.name)
                            .filter(|item| item.uid.as_deref() == Some(key.uid.as_str()))
                            .map(|item| {
                                item.owner_references
                                    .iter()
                                    .filter(|owner| {
                                        !owner.kind.is_empty() && !owner.name.is_empty()
                                    })
                                    .map(|owner| OwnerLink {
                                        api_version: owner.api_version.clone(),
                                        kind: owner.kind.clone(),
                                        name: owner.name.clone(),
                                        uid: owner.uid.clone(),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        resolved.insert(key, parents);
                    }
                    continue;
                }
                Err(_) => {
                    individual.extend(keys);
                }
            }
        } else {
            individual.extend(keys);
        }
    }

    let fetched: Vec<_> = stream::iter(individual)
        .map(|key| {
            let session = session.clone();
            let resource = resource.clone();
            async move {
                let result = session
                    .get_object(
                        resource,
                        key.target.namespace.clone(),
                        key.target.name.clone(),
                    )
                    .await;
                (key, result)
            }
        })
        .buffer_unordered(8)
        .collect()
        .await;

    for (key, result) in fetched {
        match result {
            Ok(object) => {
                let parents = replica_set_parents(&key.uid, &object);
                resolved.insert(key, parents);
            }
            Err(error) if error.is_not_found() => {
                resolved.insert(key, Vec::new());
            }
            Err(_) => {
                failed.insert(key);
            }
        }
    }

    ReplicaSetResolution { resolved, failed }
}
