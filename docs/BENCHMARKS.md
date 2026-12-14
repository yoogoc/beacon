# Performance Benchmarks

Beacon tracks repeatable local performance baselines for the hot paths that scale with cluster size and log throughput: watch store ingestion, payload slimming, column projection, table sorting/filtering, and structured log parsing/search.

All benchmarks live beside the code they exercise as `#[ignore]` unit tests so normal `cargo test` runs stay fast while benchmarks require no extra workspace dependencies and work with `--locked`.

## Running the suite

Run all benchmarks sequentially from the repository root:

```sh
cargo test --locked --workspace --lib -- bench_ --ignored --nocapture --test-threads=1
```

Or run an individual benchmark:

```sh
cargo test --locked -p beacon-kube --lib -- bench_store_scale_and_payload_slimming --ignored --nocapture
cargo test --locked -p beacon-columns --lib -- bench_pod_columns_and_snapshot_scale --ignored --nocapture
cargo test --locked -p beacon-ui --lib -- bench_resource_table_10k_pods --ignored --nocapture
cargo test --locked -p beacon-ui --lib -- bench_50k_structured_logs_ingest_and_search --ignored --nocapture
```

## Reference environment

- **Machine**: Apple M1 Pro (10 cores, 32 GiB RAM)
- **OS**: macOS 27.0.1
- **Toolchain**: `rustc 1.100.0 (0ef1bc386 2026-11-09)`
- **Profile**: workspace `test` / `dev` profile (`opt-level = 1` for workspace crates, `opt-level = 3` for dependencies per `Cargo.toml`)
- **Date**: 2026-12-14 (M0 baseline)

## Baseline results

### 1. Watch store & payload slimming (`crates/beacon-kube/src/store.rs`)

Measures `store::slim_for_resource`, `ResourceStore::apply(Delta::Reset)`, 1,000 changed `Delta::Upsert` updates, 1,000 unchanged relist no-op updates, and serialized JSON size reduction.

| Workload | Slim | Reset | 1k Changed Upserts | 1k No-op Relist | JSON Before → After | Saved |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 5,000 Pods | 3.32 ms | 1.33 ms | 0.18 ms | 0.36 ms | 4.03 MiB → 2.77 MiB | 31.4% |
| 10,000 Pods | 7.78 ms | 1.88 ms | 0.36 ms | 0.23 ms | 8.06 MiB → 5.53 MiB | 31.3% |
| 1,000 oversized Secrets/ConfigMaps (500 Helm 256 KiB + 500 ConfigMap 128 KiB) | 1,004.35 ms | — | — | — | 193.86 MiB → 0.19 MiB | 99.90% |

### 2. Column projection & Pod snapshots (`crates/beacon-columns/src/lib.rs`)

Measures zero-copy `pod::snapshot` and full-row `ColumnSet::for_kind("", "Pod", true)` cell evaluation across all 11 Pod columns (with CPU/memory `Usage`).

| Workload | Columns | `pod::snapshot` (all rows) | Resolve all cells (all rows × 11 cols) |
| --- | ---: | ---: | ---: |
| 5,000 Pods | 11 | 4.34 ms | 19.46 ms |
| 10,000 Pods | 11 | 9.60 ms | 42.05 ms |

### 3. Resource table sort & filter (`crates/beacon-ui/src/table.rs`)

Measures `ResourceTable` reset, incremental 200-Pod watch batch, numeric computed-column sorting (`Restarts`) before and after `RowCache` warm-up, average fuzzy keystroke latency across 6 incremental queries, and combined label selector (`app=web,env=prod`) + status facet (`Running`) filtering.

| Workload | Reset | 200-Upsert Batch | Sort `Restarts` (cold) | Sort `Restarts` (warm) | Fuzzy Search (avg/keystroke) | Label + Status Filter |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 5,000 Pods | 1.95 ms | 1.18 ms | 9.76 ms | 2.12 ms | 1.20 ms | 2.21 ms |
| 10,000 Pods | 2.90 ms | 2.24 ms | 18.93 ms | 5.05 ms | 2.44 ms | 3.60 ms |

### 4. Structured log buffer, parse & search (`crates/beacon-ui/src/pod_logs.rs`)

Measures 50,000 mixed structured log lines (50% nested JSON, 30% logfmt, 20% plain text) across buffer ingestion, initial full parse, incremental 2,000-line append with ring eviction at the 50k cap, level + ASCII case-insensitive search, structured field predicate filter, regex search, and compact structured formatting across all 50,000 rows.

| Operation (50,000 lines) | Latency | Notes |
| --- | ---: | --- |
| `LogBuffer::extend` (50k lines) | 0.58 ms | Ring-buffer ingest |
| Initial `Display::update_with` parse (50k lines) | 83.66 ms | JSON + logfmt + timestamp + level extraction |
| Incremental +2,000 lines with 2,000-line eviction | 3.93 ms | Steady-state streaming batch |
| Level (`Error`) + ASCII query (`timeout`) | 3.44 ms | 1,250 hits; zero-allocation ASCII matcher |
| Structured predicate (`service=checkout`, `http.status=503`) | 5.00 ms | 2,500 hits |
| Case-insensitive regex (`timeout\|connection reset\|status=50[0-9]`) | 24.08 ms | 2,500 hits |
| Compact view formatting (all 50k rows) | 45.29 ms | Rebuilds formatted rows for all 50k lines |

## Notes for future milestones

- **Interactive 60 fps budget (16.6 ms)**: At 10,000 Pods, incremental watch batches (`2.24 ms`), fuzzy keystrokes (`2.44 ms`), label/status filtering (`3.60 ms`), and warm computed-column sorts (`5.05 ms`) all sit comfortably under a single frame budget even in the `dev` profile (`opt-level = 1`).
- **Per-version `RowCache`**: Warm `Restarts` sorting is ~4× faster than cold sorting (`5.05 ms` vs `18.93 ms` at 10k Pods) because `PodSnapshot` is reused by `Arc::ptr_eq`.
- **Payload slimming**: Stripping oversized `Secret` / `ConfigMap` payloads cuts watch-store JSON size by **99.90%** (`193.86 MiB → 0.19 MiB`). Initial slimming of ~194 MiB of blobs takes ~1 s in `dev` (`opt-level = 1`) due to SHA-256 hashing on the Tokio worker thread; if clusters with thousands of Helm releases ever show list latency, switching `beacon-kube` to hardware-accelerated SHA-256 (or hashing only above-threshold slices / `opt-level = 3` in release) is an easy follow-up.
- **Log search & compact view**: Incremental 2k streaming batches (`3.93 ms`) and ASCII/predicate filtering (`3.44–5.00 ms`) are fast; full-buffer regex (`24.08 ms`) and eager 50k compact-row formatting (`45.29 ms`) are candidates for lazy/background evaluation if log capacities are raised beyond 50k lines.
