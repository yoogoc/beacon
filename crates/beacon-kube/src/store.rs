//! The object store and the deltas that feed it.
//!
//! One store holds the objects of a single [`WatchKey`](crate::watch::WatchKey):
//! one kind, one namespace scope, one selector. A watcher owns the
//! authoritative copy; every subscriber builds its own from the same delta
//! stream, so a view can read it synchronously without touching a lock the
//! network side holds.

use std::{collections::HashMap, fmt, fmt::Write as _, sync::Arc};

use kube::api::{ApiResource, DynamicObject};
use serde_json::Value;

/// Threshold above which a ConfigMap or Secret entry's payload is stripped from
/// the watch store and replaced by a content-digest sentinel. Normal entries
/// stay inline so the Data tab opens synchronously without an extra request;
/// large blobs (e.g. Helm releases or bulky binaries) are fetched on demand.
pub const SLIM_DATA_THRESHOLD: usize = 64 * 1024;
const SLIM_SENTINEL_KEY: &str = "$beaconSlim";

/// Minimal dependency-free SHA-256 (FIPS 180-4) for cache fingerprints and
/// slimmed payload change detection.
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).next_multiple_of(64));
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        *chunk = word.to_be_bytes();
    }
    out
}

/// Identifies one object within a single resource kind.
///
/// Namespace and name, not UID. A pod deleted and recreated under the same name
/// is the same row to the person reading the table, and it is the identity
/// kubectl prints, so the two views agree about what a row is.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectRef {
    /// `None` for cluster-scoped objects.
    pub namespace: Option<String>,
    pub name: String,
}

impl ObjectRef {
    pub fn new(namespace: Option<String>, name: impl Into<String>) -> Self {
        Self {
            namespace,
            name: name.into(),
        }
    }

    /// The reference to an object as the API server returned it.
    ///
    /// The API server never returns a nameless object; an empty name here means
    /// the object was malformed, and an empty-named row is a visible symptom
    /// rather than a silent drop.
    pub fn of(object: &DynamicObject) -> Self {
        Self {
            namespace: object.metadata.namespace.clone(),
            name: object.metadata.name.clone().unwrap_or_default(),
        }
    }
}

impl fmt::Display for ObjectRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.namespace {
            Some(namespace) => write!(f, "{namespace}/{}", self.name),
            None => f.write_str(&self.name),
        }
    }
}

/// One change to a store.
#[derive(Debug, Clone)]
pub enum Delta {
    /// Listing is still in progress, or has stopped on an error. Objects
    /// received so far remain usable; only Reset denotes a complete snapshot.
    Loading(bool),
    /// The watch encountered an API or transport error (e.g. 403 Forbidden).
    Error(String),
    /// Replace everything. Sent for the initial list, after a watch desync, and
    /// to a subscriber that joins an already-running watch.
    Reset(Vec<Arc<DynamicObject>>),
    Upsert(Arc<DynamicObject>),
    Remove(ObjectRef),
}

/// What crosses the channel: deltas coalesced over one frame.
///
/// Never a single delta. The first list of a large namespace is thousands of
/// events, and a channel message per event would put a render between each
/// pair of them.
pub type DeltaBatch = Vec<Delta>;

/// Everything currently known about one watched kind.
#[derive(Debug, Default)]
pub struct ResourceStore {
    objects: HashMap<ObjectRef, Arc<DynamicObject>>,
    revision: u64,
}

impl ResourceStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies one delta. Returns whether anything actually changed.
    pub fn apply(&mut self, delta: Delta) -> bool {
        let changed = match delta {
            Delta::Loading(_) | Delta::Error(_) => false,
            Delta::Reset(objects) => {
                self.objects = objects
                    .into_iter()
                    .map(|object| (ObjectRef::of(&object), object))
                    .collect();
                true
            }
            Delta::Upsert(object) => {
                let key = ObjectRef::of(&object);
                // An unchanged object still arrives on every relist. Comparing
                // resourceVersion is cheaper than the re-sort and re-render a
                // spurious change would trigger upstream.
                match self.objects.get(&key) {
                    Some(existing) if same_version(existing, &object) => false,
                    _ => {
                        self.objects.insert(key, object);
                        true
                    }
                }
            }
            Delta::Remove(key) => self.objects.remove(&key).is_some(),
        };

        if changed {
            self.revision += 1;
        }
        changed
    }

    /// Applies a whole batch. Returns whether anything changed, so a caller can
    /// skip a render for a batch that turned out to be all no-ops.
    pub fn apply_batch(&mut self, batch: impl IntoIterator<Item = Delta>) -> bool {
        // Written out rather than folded or `any`-ed: every delta has to be
        // applied, so nothing here may short-circuit.
        let mut changed = false;
        for delta in batch {
            changed |= self.apply(delta);
        }
        changed
    }

    /// Everything in the store, for handing to a subscriber as a [`Delta::Reset`].
    ///
    /// Unordered -- the caller sorts, because the order a table wants depends on
    /// the column it is sorted by.
    pub fn snapshot(&self) -> Vec<Arc<DynamicObject>> {
        self.objects.values().cloned().collect()
    }

    pub fn get(&self, key: &ObjectRef) -> Option<&Arc<DynamicObject>> {
        self.objects.get(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ObjectRef, &Arc<DynamicObject>)> {
        self.objects.iter()
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Bumped on every effective change. A view that caches a derived index
    /// (a filtered, sorted `Vec<ObjectRef>`) rebuilds it when this moves.
    pub fn revision(&self) -> u64 {
        self.revision
    }
}

fn same_version(a: &DynamicObject, b: &DynamicObject) -> bool {
    match (&a.metadata.resource_version, &b.metadata.resource_version) {
        (Some(a), Some(b)) => a == b,
        // Without a resourceVersion there is nothing to compare, so treat it as
        // changed rather than risk holding a stale object.
        _ => false,
    }
}

/// Drops the parts of an object that cost memory and that nothing in a list
/// view reads.
///
/// `managedFields` alone is routinely larger than the rest of a Pod, and
/// `last-applied-configuration` is a second full copy of the manifest. For
/// `Secret` and `ConfigMap` objects, oversized `data`/`binaryData` entries and
/// Helm release blobs are replaced with content-digest sentinels while
/// preserving key presence and change detection. The detail pane fetches the
/// full object on demand when it needs YAML or slimmed data entries.
pub fn slim(object: DynamicObject) -> DynamicObject {
    let keyed = object.types.as_ref().is_some_and(|types| {
        types.api_version == "v1" && matches!(types.kind.as_str(), "Secret" | "ConfigMap")
    }) || object.data.get("type").and_then(Value::as_str) == Some("helm.sh/release.v1");
    slim_with_payload(object, keyed)
}

/// Like [`slim`], using the watch's [`ApiResource`] because list/watch items
/// frequently omit `apiVersion` and `kind`.
pub fn slim_for_resource(object: DynamicObject, resource: &ApiResource) -> DynamicObject {
    slim_with_payload(
        object,
        crate::data::is_keyed(&resource.group, &resource.kind),
    )
}

pub(crate) fn slim_with_payload(
    mut object: DynamicObject,
    strip_large_payload: bool,
) -> DynamicObject {
    object.metadata.managed_fields = None;

    if let Some(annotations) = object.metadata.annotations.as_mut() {
        annotations.remove("kubectl.kubernetes.io/last-applied-configuration");
        if annotations.is_empty() {
            object.metadata.annotations = None;
        }
    }

    if strip_large_payload {
        let secret_type = object.data.get("type").and_then(Value::as_str);
        // Detail overview inspects TLS certificates and dockerconfigjson
        // registries directly from the store copy.
        if !matches!(
            secret_type,
            Some("kubernetes.io/tls" | "kubernetes.io/dockerconfigjson")
        ) {
            let helm_release = secret_type == Some("helm.sh/release.v1");
            for field in ["data", "binaryData"] {
                let Some(map) = object.data.get_mut(field).and_then(Value::as_object_mut) else {
                    continue;
                };
                for (key, value) in map.iter_mut() {
                    let Some(raw) = value.as_str() else {
                        continue;
                    };
                    let should_slim = (helm_release && field == "data" && key == "release")
                        || raw.len() > SLIM_DATA_THRESHOLD;
                    if should_slim {
                        let digest = sha256(raw.as_bytes());
                        let mut hex = String::with_capacity(digest.len() * 2);
                        for byte in digest {
                            let _ = write!(&mut hex, "{byte:02x}");
                        }
                        *value = serde_json::json!({ SLIM_SENTINEL_KEY: hex });
                    }
                }
            }
        }
    }

    object
}

/// Whether [`slim`] or [`slim_for_resource`] replaced any `data` / `binaryData`
/// entry with a digest sentinel, so a detail view must fetch the full object
/// before decoding or editing entries.
pub fn is_payload_slimmed(object: &DynamicObject) -> bool {
    ["data", "binaryData"].into_iter().any(|field| {
        object
            .data
            .get(field)
            .and_then(Value::as_object)
            .is_some_and(|map| {
                map.values().any(|value| {
                    value
                        .as_object()
                        .is_some_and(|sentinel| sentinel.contains_key(SLIM_SENTINEL_KEY))
                })
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ManagedFieldsEntry;
    use std::collections::BTreeMap;

    fn object(namespace: &str, name: &str, version: &str) -> Arc<DynamicObject> {
        let mut object = DynamicObject::new(name, &crate::resources::pod()).within(namespace);
        object.metadata.resource_version = Some(version.to_string());
        Arc::new(object)
    }

    fn names(store: &ResourceStore) -> Vec<String> {
        let mut names: Vec<_> = store.iter().map(|(key, _)| key.to_string()).collect();
        names.sort();
        names
    }

    #[test]
    fn upsert_then_remove() {
        let mut store = ResourceStore::new();
        assert!(store.apply(Delta::Upsert(object("default", "api", "1"))));
        assert!(store.apply(Delta::Upsert(object("default", "web", "1"))));
        assert_eq!(names(&store), ["default/api", "default/web"]);

        assert!(store.apply(Delta::Remove(ObjectRef::new(Some("default".into()), "api"))));
        assert_eq!(names(&store), ["default/web"]);
    }

    #[test]
    fn reset_replaces_everything() {
        let mut store = ResourceStore::new();
        store.apply(Delta::Upsert(object("default", "gone", "1")));
        store.apply(Delta::Reset(vec![object("kube-system", "coredns", "1")]));
        assert_eq!(names(&store), ["kube-system/coredns"]);
    }

    /// A relist re-sends every object unchanged. Reporting those as changes
    /// would make the table re-sort and re-render for nothing.
    #[test]
    fn an_unchanged_object_is_not_a_change() {
        let mut store = ResourceStore::new();
        assert!(store.apply(Delta::Upsert(object("default", "api", "7"))));
        let revision = store.revision();

        assert!(!store.apply(Delta::Upsert(object("default", "api", "7"))));
        assert_eq!(store.revision(), revision);

        assert!(store.apply(Delta::Upsert(object("default", "api", "8"))));
        assert_eq!(store.revision(), revision + 1);
    }

    #[test]
    fn removing_an_absent_object_is_not_a_change() {
        let mut store = ResourceStore::new();
        assert!(!store.apply(Delta::Remove(ObjectRef::new(None, "nothing"))));
        assert_eq!(store.revision(), 0);
    }

    /// One no-op inside a batch must not hide the changes around it, and every
    /// delta in the batch still has to land.
    #[test]
    fn a_batch_reports_change_if_any_delta_changed() {
        let mut store = ResourceStore::new();
        store.apply(Delta::Upsert(object("default", "api", "1")));

        let changed = store.apply_batch([
            Delta::Upsert(object("default", "api", "1")),
            Delta::Upsert(object("default", "web", "1")),
        ]);

        assert!(changed);
        assert_eq!(names(&store), ["default/api", "default/web"]);
        assert!(!store.apply_batch([Delta::Upsert(object("default", "api", "1"))]));
    }

    #[test]
    fn slim_drops_managed_fields_and_last_applied() {
        let mut object = DynamicObject::new("api", &crate::resources::pod());
        object.metadata.managed_fields = Some(vec![ManagedFieldsEntry::default()]);
        object.metadata.annotations = Some(BTreeMap::from([
            (
                "kubectl.kubernetes.io/last-applied-configuration".to_string(),
                "{}".to_string(),
            ),
            ("team".to_string(), "payments".to_string()),
        ]));

        let slimmed = slim(object);
        assert!(slimmed.metadata.managed_fields.is_none());
        let annotations = slimmed.metadata.annotations.expect("team survives");
        assert_eq!(annotations.len(), 1);
        assert!(annotations.contains_key("team"));
    }

    /// An object whose only annotation was the one we strip should not be left
    /// holding an empty map.
    #[test]
    fn slim_drops_an_emptied_annotation_map() {
        let mut object = DynamicObject::new("api", &crate::resources::pod());
        object.metadata.annotations = Some(BTreeMap::from([(
            "kubectl.kubernetes.io/last-applied-configuration".to_string(),
            "{}".to_string(),
        )]));

        assert!(slim(object).metadata.annotations.is_none());
    }

    #[test]
    fn slim_replaces_oversized_and_helm_secret_payloads_with_digests() {
        let secret_resource = ApiResource::from_gvk_with_plural(
            &kube::core::GroupVersionKind::gvk("", "v1", "Secret"),
            "secrets",
        );
        let config_map_resource = ApiResource::from_gvk_with_plural(
            &kube::core::GroupVersionKind::gvk("", "v1", "ConfigMap"),
            "configmaps",
        );

        let mut helm_a = DynamicObject::new("sh.helm.release.v1.app.v1", &secret_resource).data(
            serde_json::json!({
                "type": "helm.sh/release.v1",
                "data": { "release": "small-helm-payload" }
            }),
        );
        helm_a.types = None;
        let slimmed_helm_a = slim_for_resource(helm_a, &secret_resource);
        assert!(is_payload_slimmed(&slimmed_helm_a));
        assert_eq!(
            slimmed_helm_a.data["data"].as_object().unwrap().len(),
            1,
            "key count stays intact for table columns"
        );

        let helm_b = DynamicObject::new("sh.helm.release.v1.app.v1", &secret_resource).data(
            serde_json::json!({
                "type": "helm.sh/release.v1",
                "data": { "release": "updated-helm-payload" }
            }),
        );
        let slimmed_helm_b = slim_for_resource(helm_b, &secret_resource);
        assert_ne!(
            slimmed_helm_a.data.get("data"),
            slimmed_helm_b.data.get("data"),
            "digest sentinel changes when payload changes"
        );

        let big = "a".repeat(SLIM_DATA_THRESHOLD + 1);
        let mut config_map =
            DynamicObject::new("large", &config_map_resource).data(serde_json::json!({
                "data": { "small": "ok", "huge": big },
                "binaryData": { "blob": "x".repeat(SLIM_DATA_THRESHOLD + 1) }
            }));
        config_map.types = None;
        let slimmed_cm = slim_for_resource(config_map, &config_map_resource);
        assert!(is_payload_slimmed(&slimmed_cm));
        assert_eq!(slimmed_cm.data["data"]["small"], "ok");
        assert!(slimmed_cm.data["data"]["huge"].is_object());
        assert!(slimmed_cm.data["binaryData"]["blob"].is_object());

        let small_cm = DynamicObject::new("small", &config_map_resource).data(serde_json::json!({
            "data": { "config.yaml": "hello: world" }
        }));
        let slimmed_small = slim_for_resource(small_cm, &config_map_resource);
        assert!(!is_payload_slimmed(&slimmed_small));
        assert_eq!(slimmed_small.data["data"]["config.yaml"], "hello: world");

        let tls_secret = DynamicObject::new("tls", &secret_resource).data(serde_json::json!({
            "type": "kubernetes.io/tls",
            "data": { "tls.crt": "c".repeat(SLIM_DATA_THRESHOLD + 10) }
        }));
        let slimmed_tls = slim_for_resource(tls_secret, &secret_resource);
        assert!(
            !is_payload_slimmed(&slimmed_tls),
            "TLS Secrets remain inline for Overview inspection"
        );
    }

    #[test]
    fn sha256_matches_standard_vector() {
        let digest = sha256(b"abc");
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    #[ignore = "performance benchmark; run with --ignored --nocapture"]
    fn bench_store_scale_and_payload_slimming() {
        use std::hint::black_box;
        use std::time::Instant;

        let pod_resource = crate::resources::pod();
        let make_pods = |count: usize, rv_offset: usize| -> Vec<DynamicObject> {
            let last_applied = "{\"apiVersion\":\"v1\",\"kind\":\"Pod\",\"spec\":{\"containers\":[{\"name\":\"app\",\"image\":\"ghcr.io/example/app:1.2.3\"},{\"name\":\"sidecar\",\"image\":\"envoyproxy/envoy:v1.31\"}]}}";
            (0..count)
                .map(|i| {
                    let ns = format!("ns-{:02}", i % 25);
                    let mut object = DynamicObject::new(&format!("pod-{i:05}"), &pod_resource)
                        .within(&ns)
                        .data(serde_json::json!({
                            "spec": {
                                "nodeName": format!("node-{:02}", i % 50),
                                "containers": [
                                    { "name": "app", "image": "ghcr.io/example/app:1.2.3" },
                                    { "name": "sidecar", "image": "envoyproxy/envoy:v1.31" }
                                ]
                            },
                            "status": {
                                "phase": if i.is_multiple_of(20) { "Pending" } else { "Running" },
                                "podIP": format!("10.244.{}.{}", (i / 250) % 255, i % 250 + 1),
                                "containerStatuses": [
                                    { "name": "app", "ready": true, "restartCount": (i % 7) as i64, "state": { "running": {} } },
                                    { "name": "sidecar", "ready": true, "restartCount": 0, "state": { "running": {} } }
                                ]
                            }
                        }));
                    object.metadata.uid = Some(format!("uid-pod-{i:05}"));
                    object.metadata.resource_version = Some((10_000 + i + rv_offset).to_string());
                    object.metadata.managed_fields = Some(vec![
                        ManagedFieldsEntry::default(),
                        ManagedFieldsEntry::default(),
                    ]);
                    object.metadata.labels = Some(BTreeMap::from([
                        ("app".into(), format!("svc-{:02}", i % 12)),
                        ("env".into(), if i.is_multiple_of(3) { "staging" } else { "prod" }.into()),
                    ]));
                    object.metadata.annotations = Some(BTreeMap::from([
                        (
                            "kubectl.kubernetes.io/last-applied-configuration".into(),
                            last_applied.into(),
                        ),
                        ("prometheus.io/scrape".into(), "true".into()),
                    ]));
                    object
                })
                .collect()
        };

        for count in [5_000usize, 10_000usize] {
            let raw_pods = make_pods(count, 0);
            let raw_bytes: usize = raw_pods
                .iter()
                .map(|o| serde_json::to_vec(o).unwrap().len())
                .sum();

            let t0 = Instant::now();
            let slimmed: Vec<Arc<DynamicObject>> = raw_pods
                .into_iter()
                .map(|o| Arc::new(slim_for_resource(o, &pod_resource)))
                .collect();
            let slim_ms = t0.elapsed().as_secs_f64() * 1_000.0;
            let slim_bytes: usize = slimmed
                .iter()
                .map(|o| serde_json::to_vec(o.as_ref()).unwrap().len())
                .sum();

            let mut store = ResourceStore::new();
            let t1 = Instant::now();
            assert!(store.apply(Delta::Reset(slimmed.clone())));
            let reset_ms = t1.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(store.len(), count);

            let unchanged_batch: Vec<Delta> = slimmed
                .iter()
                .take(1_000)
                .cloned()
                .map(Delta::Upsert)
                .collect();
            let t2 = Instant::now();
            let changed_noop = store.apply_batch(unchanged_batch);
            let noop_ms = t2.elapsed().as_secs_f64() * 1_000.0;
            assert!(!changed_noop);

            let updated_batch: Vec<Delta> = make_pods(1_000, 100_000)
                .into_iter()
                .map(|o| Delta::Upsert(Arc::new(slim_for_resource(o, &pod_resource))))
                .collect();
            let t3 = Instant::now();
            let changed_upsert = store.apply_batch(updated_batch);
            let upsert_ms = t3.elapsed().as_secs_f64() * 1_000.0;
            assert!(changed_upsert);

            black_box(store.revision());
            let saved_pct = 100.0 * (1.0 - slim_bytes as f64 / raw_bytes as f64);
            println!(
                "[beacon-kube::store] pods={count} slim={slim_ms:.2}ms reset={reset_ms:.2}ms \
                 upsert_1k_changed={upsert_ms:.2}ms upsert_1k_noop={noop_ms:.2}ms \
                 json_before={:.2}MiB json_after={:.2}MiB saved={saved_pct:.1}%",
                raw_bytes as f64 / (1024.0 * 1024.0),
                slim_bytes as f64 / (1024.0 * 1024.0),
            );
        }

        // 1,000 oversized Secret / ConfigMap objects: 500 Helm releases (256 KiB) + 500 ConfigMaps (128 KiB).
        let secret_resource = ApiResource::from_gvk_with_plural(
            &kube::core::GroupVersionKind::gvk("", "v1", "Secret"),
            "secrets",
        );
        let config_map_resource = ApiResource::from_gvk_with_plural(
            &kube::core::GroupVersionKind::gvk("", "v1", "ConfigMap"),
            "configmaps",
        );
        let helm_blob = "H4sIAAAAAAAA/".repeat(256 * 1024 / 13);
        let cm_blob = "key=value\n".repeat(128 * 1024 / 10);
        let mut keyed_objects: Vec<(DynamicObject, &ApiResource)> = Vec::with_capacity(1_000);
        for i in 0..500 {
            let mut secret = DynamicObject::new(
                &format!("sh.helm.release.v1.svc-{i:03}.v12"),
                &secret_resource,
            )
            .within(&format!("ns-{:02}", i % 10))
            .data(serde_json::json!({
                "type": "helm.sh/release.v1",
                "data": { "release": format!("{helm_blob}{i}") }
            }));
            secret.types = None;
            keyed_objects.push((secret, &secret_resource));
        }
        for i in 0..500 {
            let mut cm = DynamicObject::new(&format!("bundle-{i:03}"), &config_map_resource)
                .within(&format!("ns-{:02}", i % 10))
                .data(serde_json::json!({
                    "data": {
                        "small.yaml": "mode: prod\n",
                        "large.bundle": format!("{cm_blob}{i}")
                    }
                }));
            cm.types = None;
            keyed_objects.push((cm, &config_map_resource));
        }
        let keyed_before: usize = keyed_objects
            .iter()
            .map(|(o, _)| serde_json::to_vec(o).unwrap().len())
            .sum();
        let t_slim = Instant::now();
        let slimmed_keyed: Vec<DynamicObject> = keyed_objects
            .into_iter()
            .map(|(o, resource)| slim_for_resource(o, resource))
            .collect();
        let keyed_slim_ms = t_slim.elapsed().as_secs_f64() * 1_000.0;
        assert!(slimmed_keyed.iter().all(is_payload_slimmed));
        let keyed_after: usize = slimmed_keyed
            .iter()
            .map(|o| serde_json::to_vec(o).unwrap().len())
            .sum();
        let keyed_saved_pct = 100.0 * (1.0 - keyed_after as f64 / keyed_before as f64);
        println!(
            "[beacon-kube::store] keyed=1000 (500 Helm 256KiB + 500 ConfigMap 128KiB) \
             slim={keyed_slim_ms:.2}ms json_before={:.2}MiB json_after={:.2}MiB saved={keyed_saved_pct:.2}%",
            keyed_before as f64 / (1024.0 * 1024.0),
            keyed_after as f64 / (1024.0 * 1024.0),
        );
    }
}
