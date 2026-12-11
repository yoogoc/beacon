# Repository Guidelines

## Project structure

Beacon is a native Kubernetes desktop client. Its Rust workspace has five crates under `crates/`.

| Crate | Responsibility |
| --- | --- |
| `beacon` | Application startup, logging, and packaging metadata |
| `beacon-ui` | GPUI views, themes, and interface translations |
| `beacon-kube` | Cluster sessions, resource watches, logs, and Kubernetes operations |
| `beacon-columns` | Resource table columns and status formatting |
| `beacon-updater` | Update verification and installation |

Keep Kubernetes I/O on Tokio and view updates on the GPUI foreground thread. Use `crates/beacon-ui/src/bridge.rs` to pass results between them. Platform icons and packaging files live in `assets/`. Repository scripts live in `scripts/`, with their tests in `scripts/tests/`.

## Build and run

Run commands from the repository root. Rustup selects Rust 1.100.0 from `rust-toolchain.toml`. For native build dependencies, see the [development guide](docs/DEVELOPMENT.md).

- `cargo build --locked --workspace --all-targets` builds all workspace targets.
- `cargo run --locked -p beacon` launches the desktop app using your kubeconfig.

## Coding style and naming

Use Rust 2024, four-space indentation, `snake_case` for modules and functions, and `UpperCamelCase` for types. Add English and Simplified Chinese UI strings under the same stable key in `crates/beacon-ui/locales/`. Keep Kubernetes names and raw log output verbatim.

Avoid unnecessary secondary labels and descriptions. Let the layout do the explaining.

- `cargo fmt --all -- --check` checks formatting.
- `cargo clippy --locked --workspace --all-targets --features beacon-ui/ui-tests -- -D warnings` lints production and test code.

## Testing

Place Rust unit tests beside the behavior they exercise. Name tests for the observable outcome, such as `a_full_buffer_drops_the_oldest_lines`. Use the local mock Kubernetes API for headless interaction tests.

- `cargo test --locked --workspace --features beacon-ui/ui-tests -- --test-threads=1` runs the workspace suite with UI checks enabled.
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'` checks release and packaging scripts.

## Commits and pull requests

Use a short imperative subject with a type and optional scope. Examples from history include `fix(watch): relist resources after a failed watch` and `feat(logs): prune expired application logs daily`.

In the PR description, explain the user-visible change and list the checks you ran. Link a related issue when applicable. For visible UI changes, include a screenshot with fixture data. On macOS, capture the running app with `scripts/screenshot.sh /tmp/beacon-ui.png`.
