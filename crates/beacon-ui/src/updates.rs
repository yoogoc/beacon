//! One update state for every workspace and settings window.
use crate::{bridge::Bridge, settings};
use beacon_kube::connection::Proxy;
use beacon_updater::{Client, Downloaded, Installation, PreparedInstall, Release};
use futures::StreamExt as _;
use gpui_kit::*;
use std::{path::PathBuf, sync::Arc, time::Duration};

const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckKind {
    Automatic,
    Manual,
}

pub(crate) enum Status {
    Idle,
    Checking,
    Current,
    Available(Release),
    Downloading {
        release: Release,
        received: u64,
        total: u64,
    },
    Ready(Arc<Downloaded>),
    Installing,
    Failed {
        message: String,
        release: Option<Release>,
    },
}
impl Status {
    pub fn has_update(&self) -> bool {
        matches!(
            self,
            Self::Available(_)
                | Self::Downloading { .. }
                | Self::Ready(_)
                | Self::Failed {
                    release: Some(_),
                    ..
                }
        )
    }
}
pub(crate) struct Updater {
    pub status: Status,
    pub installation: Installation,
    pub last_checked: Option<std::time::SystemTime>,
    pub receipt: Option<String>,
    cache: PathBuf,
    generation: u64,
    check_kind: CheckKind,
    abort: Option<tokio::task::AbortHandle>,
    task: Option<Task<()>>,
    timer: Option<Task<()>>,
    _preferences: Subscription,
    _prepared: Option<PreparedInstall>,
}
struct SharedUpdater(Entity<Updater>);
impl Global for SharedUpdater {}
pub(crate) fn maybe_store(cx: &App) -> Option<Entity<Updater>> {
    cx.try_global::<SharedUpdater>().map(|g| g.0.clone())
}
pub(crate) fn store(cx: &App) -> Entity<Updater> {
    cx.global::<SharedUpdater>().0.clone()
}

pub fn init(cx: &mut App) {
    if maybe_store(cx).is_some() {
        return;
    }
    let preferences = settings::store(cx);
    let cache = preferences.read(cx).directory.join("updates");
    let mut configuration = (
        preferences.read(cx).preferences.updates.channel,
        preferences.read(cx).preferences.proxy.clone(),
    );
    let mut auto_download = preferences.read(cx).preferences.updates.auto_download;
    let updater = cx.new(|cx| {
        let subscription = cx.subscribe(
            &preferences,
            move |view: &mut Updater, _, _: &settings::Changed, cx| {
                let preferences = settings::store(cx).read(cx).preferences.clone();
                let download_enabled = preferences.updates.auto_download && !auto_download;
                auto_download = preferences.updates.auto_download;
                let next = (preferences.updates.channel, preferences.proxy);
                if next != configuration && !matches!(view.status, Status::Installing) {
                    configuration = next;
                    view.cancel(cx);
                    view.status = Status::Idle;
                    if preferences.updates.auto_check {
                        view.check_automatically(cx);
                    }
                } else if download_enabled && matches!(view.status, Status::Available(_)) {
                    view.download(cx);
                }
            },
        );
        Updater {
            status: Status::Idle,
            installation: Installation::detect(),
            cache: cache.clone(),
            generation: 0,
            check_kind: CheckKind::Automatic,
            last_checked: None,
            receipt: None,
            abort: None,
            task: None,
            timer: None,
            _preferences: subscription,
            _prepared: None,
        }
    });
    cx.set_global(SharedUpdater(updater.clone()));
    if cfg!(feature = "app-store") {
        return;
    }
    updater.update(cx, |view, cx| {
        let reading = Bridge::global(cx).run(async move {
            tokio::task::spawn_blocking(move || beacon_updater::read_install_result(&cache))
                .await
                .ok()
                .flatten()
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(message)) = reading.await {
                let _ = this.update(cx, |view, cx| {
                    tracing::info!(%message, "update installation result");
                    view.receipt = Some(message);
                    cx.notify();
                });
            }
        })
        .detach();
        view.check_automatically(cx);
        view.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CHECK_INTERVAL).await;
                if this
                    .update(cx, |view, cx| view.check_automatically(cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    });
}
impl Updater {
    fn proxy(cx: &App) -> beacon_updater::Proxy {
        match &settings::store(cx).read(cx).preferences.proxy {
            Proxy::System => beacon_updater::Proxy::System,
            Proxy::Direct => beacon_updater::Proxy::Direct,
            Proxy::Custom(url) => beacon_updater::Proxy::Custom(url.clone()),
        }
    }
    fn check_automatically(&mut self, cx: &mut Context<Self>) {
        if settings::store(cx).read(cx).preferences.updates.auto_check
            && matches!(
                self.status,
                Status::Idle | Status::Current | Status::Failed { .. }
            )
        {
            self.start_check(CheckKind::Automatic, cx);
        }
    }
    fn check_error(&mut self, error: impl std::fmt::Display, cx: &mut Context<Self>) {
        if self.check_kind == CheckKind::Manual {
            self.error(error, None, cx);
        } else {
            tracing::info!(message = %error, "automatic update check failed");
            self.status = Status::Idle;
            self.abort = None;
            cx.notify();
        }
    }
    fn error(
        &mut self,
        error: impl std::fmt::Display,
        release: Option<Release>,
        cx: &mut Context<Self>,
    ) {
        let message = error.to_string();
        tracing::warn!(%message, "application update failed");
        self.status = Status::Failed { message, release };
        self.abort = None;
        cx.notify();
    }
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Installing) {
            return;
        }
        self.generation += 1;
        if let Some(abort) = self.abort.take() {
            abort.abort();
        }
        self.task = None;
        self.status = match &self.status {
            Status::Downloading { release, .. } => Status::Available(release.clone()),
            _ => Status::Idle,
        };
        cx.notify();
    }
    pub fn check(&mut self, cx: &mut Context<Self>) {
        self.start_check(CheckKind::Manual, cx);
    }
    pub fn check_on_open(&mut self, cx: &mut Context<Self>) {
        // Refresh a previously discovered release when the user opens Updates.
        // Rendering and active downloads/installations must not restart checks.
        if matches!(
            self.status,
            Status::Available(_)
                | Status::Failed {
                    release: Some(_),
                    ..
                }
        ) {
            self.check(cx);
        }
    }
    fn start_check(&mut self, kind: CheckKind, cx: &mut Context<Self>) {
        if cfg!(feature = "app-store") {
            if kind == CheckKind::Manual {
                cx.open_url("macappstore://showUpdates");
            }
            return;
        }
        if matches!(self.status, Status::Checking) {
            // A manual request may reuse the running background check, but its
            // result must now report errors to the user who requested it.
            if kind == CheckKind::Manual {
                self.check_kind = CheckKind::Manual;
            }
            return;
        }
        if matches!(
            self.status,
            Status::Downloading { .. } | Status::Installing | Status::Ready(_)
        ) {
            return;
        }
        let proxy = Self::proxy(cx);
        self.cancel(cx);
        let generation = self.generation;
        self.check_kind = kind;
        self.status = Status::Checking;
        cx.notify();
        let installation = self.installation.clone();
        let channel = settings::store(cx).read(cx).preferences.updates.channel;
        let checking = Bridge::global(cx).run(async move {
            // OS proxy lookup and HTTP initialization belong on the network
            // worker, so the first update check never delays the main window.
            let client = Client::new(proxy, beacon_updater::PUBLIC_KEY)?;
            client
                .check(env!("CARGO_PKG_VERSION"), channel, &installation)
                .await
        });
        self.abort = Some(checking.abort_handle());
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = checking.await;
            let _ = this.update(cx, |view, cx| {
                if view.generation != generation {
                    return;
                }
                view.abort = None;
                view.last_checked = Some(std::time::SystemTime::now());
                match result {
                    Ok(Ok(Some(release))) => {
                        tracing::info!(version = %release.version, "application update available");
                        view.status = Status::Available(release);
                        if settings::store(cx)
                            .read(cx)
                            .preferences
                            .updates
                            .auto_download
                            && view.installation.can_install()
                        {
                            view.download(cx);
                        }
                    }
                    Ok(Ok(None)) => view.status = Status::Current,
                    Ok(Err(e)) => view.check_error(format!("{e:#}"), cx),
                    Err(e) => view.check_error(e, cx),
                }
                cx.notify();
            });
        }));
    }
    pub fn download(&mut self, cx: &mut Context<Self>) {
        let release = match &self.status {
            Status::Available(r)
            | Status::Failed {
                release: Some(r), ..
            } => r.clone(),
            _ => return,
        };
        if !self.installation.can_install() {
            return;
        }
        let proxy = Self::proxy(cx);
        self.cancel(cx);
        let generation = self.generation;
        let cache = self.cache.clone();
        self.status = Status::Downloading {
            release: release.clone(),
            received: 0,
            total: release.asset.size,
        };
        cx.notify();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let downloading = Bridge::global(cx).run(async move {
            let result = async {
                let client = Client::new(proxy, beacon_updater::PUBLIC_KEY)?;
                client
                    .download(release, cache, |received, total| {
                        let _ = tx.unbounded_send(Progress::Bytes(received, total));
                    })
                    .await
            }
            .await;
            let _ = tx.unbounded_send(Progress::Done(
                result.map(Arc::new).map_err(|e| format!("{e:#}")),
            ));
        });
        self.abort = Some(downloading.abort_handle());
        self.task = Some(cx.spawn(async move |this, cx| {
            while let Some(progress) = rx.next().await {
                let done = matches!(progress, Progress::Done(_));
                if this
                    .update(cx, |view, cx| {
                        if view.generation != generation {
                            return;
                        }
                        match progress {
                            Progress::Bytes(n, size) => {
                                if let Status::Downloading {
                                    received, total, ..
                                } = &mut view.status
                                {
                                    *received = n;
                                    *total = size;
                                }
                            }
                            Progress::Done(Ok(download)) => {
                                view.abort = None;
                                view.status = Status::Ready(download);
                            }
                            Progress::Done(Err(error)) => {
                                let release =
                                    if let Status::Downloading { release, .. } = &view.status {
                                        Some(release.clone())
                                    } else {
                                        None
                                    };
                                view.error(error, release, cx);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                    || done
                {
                    break;
                }
            }
        }));
    }
    pub fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(download) = &self.status else {
            return;
        };
        let download = download.clone();
        let blockers = crate::app::update_blockers(cx);
        if !blockers.edits.is_empty() {
            let detail = crate::i18n::message(
                "messages.apply_or_discard_these_edits_before_installing",
                &[("value0", (blockers.edits.join("\n")).to_string())],
            )
            .to_string();
            let answer = window.prompt(
                PromptLevel::Warning,
                crate::i18n::text("Unapplied resource edits").as_ref(),
                Some(&detail),
                &[
                    crate::i18n::text("Cancel").as_ref(),
                    crate::i18n::text("Return to editors").as_ref(),
                ],
                cx,
            );
            cx.spawn(async move |_, cx| {
                if answer.await.ok() == Some(1) {
                    cx.update(crate::app::return_to_editors);
                }
            })
            .detach();
            return;
        }
        let detail = crate::i18n::message("messages.install_beacon_and_restart_active_shell_command_session_s_and_port_forward_s_will_stop_clusters_will_stay_disconnected_after_restart", &[("value0", (download.release.version).to_string()), ("value1", (blockers.shells).to_string()), ("value2", (blockers.forwards).to_string())]).to_string();
        let answer = window.prompt(
            PromptLevel::Warning,
            crate::i18n::text("Restart and install update?").as_ref(),
            Some(&detail),
            &[
                crate::i18n::text("Cancel").as_ref(),
                crate::i18n::text("Restart and install").as_ref(),
            ],
            cx,
        );
        let installation = self.installation.clone();
        cx.spawn(async move |this, cx| {
            if answer.await.ok() != Some(1) {
                return;
            }
            let allowed = this.update(cx, |view, cx| {
                let same_package = matches!(&view.status, Status::Ready(ready) if Arc::ptr_eq(ready, &download));
                if !crate::app::update_blockers(cx).edits.is_empty() || !same_package {
                    return false;
                }
                view.status = Status::Installing;
                cx.notify();
                true
            }).unwrap_or(false);
            if !allowed {
                return;
            }
            let preparing = cx.update(|cx| {
                Bridge::global(cx).run(async move {
                    tokio::task::spawn_blocking(move || {
                        beacon_updater::prepare_install(download.clone(), installation)
                            .map_err(|error| (format!("{error:#}"), download))
                    }).await
                })
            });
            let result = preparing.await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(Ok(Ok(guard))) => {
                        // Edits may have appeared while preparing the update.
                        // Launch and quit happen in one foreground callback.
                        if !crate::app::update_blockers(cx).edits.is_empty() {
                            view.status = Status::Ready(guard.download());
                            view.receipt = Some("New edits appeared while preparing the update. Apply or discard them before retrying.".into());
                            cx.notify();
                        } else if let Err(error) = guard.launch() {
                            tracing::warn!(%error, "could not launch update helper");
                            view.status = Status::Ready(guard.download());
                            view.receipt = Some(format!("{error:#}"));
                            cx.notify();
                        } else {
                            tracing::info!("restarting for application update");
                            view._prepared = Some(guard);
                            cx.quit();
                        }
                    }
                    Ok(Ok(Err((error, download)))) => {
                        tracing::warn!(%error, "could not prepare application update");
                        view.status = Status::Ready(download);
                        view.receipt = Some(error);
                        cx.notify();
                    }
                    Ok(Err(error)) => view.error(error, None, cx),
                    Err(error) => view.error(error, None, cx),
                }
            });
        }).detach();
    }
}
enum Progress {
    Bytes(u64, u64),
    Done(Result<Arc<Downloaded>, String>),
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::*;
    use beacon_updater::{Asset, Format};
    use gpui_kit::test::TestWindowExt as _;

    fn release() -> Release {
        Release {
            version: "9.9.9".parse().unwrap(),
            notes: "A newer release".into(),
            page: "https://example.invalid/release".parse().unwrap(),
            asset: Asset {
                url: "https://example.invalid/package".parse().unwrap(),
                signature: String::new(),
                size: 1024,
                format: Format::App,
            },
        }
    }

    fn initialize(auto_check: bool, directory: &std::path::Path, cx: &mut App) {
        gpui_kit::init(cx);
        crate::app::init(directory.join("logs"), cx);
        settings::store(cx).update(cx, |state, _| {
            state.preferences = settings::Preferences::default();
            state.preferences.updates.auto_check = auto_check;
            state.directory = directory.to_owned();
            // Fail HTTP client initialization locally; these scheduling tests
            // never contact GitHub or use the developer's proxy configuration.
            state.preferences.proxy = Proxy::Custom("://invalid".into());
        });
        Bridge::init(cx).unwrap();
        init(cx);
    }

    #[::core::prelude::v1::test]
    fn opening_updates_rechecks_discovered_releases_without_interrupting_active_work() {
        let directory = tempfile::tempdir().unwrap();
        let cx = TestAppContext::single();
        cx.update(|cx| {
            initialize(false, directory.path(), cx);
            store(cx).update(cx, |view, cx| {
                for status in [
                    Status::Available(release()),
                    Status::Failed {
                        message: "Download interrupted".into(),
                        release: Some(release()),
                    },
                ] {
                    view.status = status;
                    let generation = view.generation;
                    view.check_on_open(cx);
                    assert!(matches!(view.status, Status::Checking));
                    assert_eq!(view.generation, generation + 1);
                    assert!(view.check_kind == CheckKind::Manual);
                    view.check_on_open(cx);
                    assert_eq!(view.generation, generation + 1, "reuse the pending check");
                    view.cancel(cx);
                }
                for status in [
                    Status::Idle,
                    Status::Current,
                    Status::Failed {
                        message: "Offline".into(),
                        release: None,
                    },
                    Status::Downloading {
                        release: release(),
                        received: 512,
                        total: 1024,
                    },
                    Status::Installing,
                ] {
                    view.status = status;
                    let generation = view.generation;
                    let state = std::mem::discriminant(&view.status);
                    view.check_on_open(cx);
                    assert_eq!(view.generation, generation);
                    assert_eq!(std::mem::discriminant(&view.status), state);
                    if let Status::Downloading {
                        received, total, ..
                    } = view.status
                    {
                        assert_eq!((received, total), (512, 1024));
                    }
                }
            });
        });
    }

    #[::core::prelude::v1::test]
    fn updates_navigation_rechecks_on_entry_and_never_during_rendering() {
        let directory = tempfile::tempdir().unwrap();
        let cx = &mut TestAppContext::single();
        cx.update(|cx| {
            initialize(false, directory.path(), cx);
            store(cx).update(cx, |view, _| view.status = Status::Available(release()));
            crate::preferences::updates(cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(store(cx).read(cx).generation, 1));
        let window = cx.windows()[0];
        // Both explicitly reopening Updates and reopening Settings while Updates
        // is selected must refresh the existing window's discovered release.
        for open in [
            crate::preferences::updates as fn(&mut App),
            crate::preferences::application,
        ] {
            let generation = cx.update(|cx| {
                store(cx).update(cx, |view, cx| {
                    view.cancel(cx);
                    view.status = Status::Available(release());
                    cx.notify();
                });
                let generation = store(cx).read(cx).generation;
                open(cx);
                generation
            });
            cx.run_until_parked();
            assert_eq!(cx.windows(), vec![window], "reuse the settings window");
            cx.update(|cx| assert_eq!(store(cx).read(cx).generation, generation + 1));
        }
        cx.update_window(window, |_, window, cx| {
            crate::feature_test_support::set_view_retention(window, false);
            window.render_frame(cx);
            window.click("settings-appearance", cx);
            store(cx).update(cx, |view, cx| {
                view.cancel(cx);
                view.status = Status::Available(release());
                cx.notify();
            });
            let generation = store(cx).read(cx).generation;
            window.click("settings-updates", cx);
            assert!(matches!(store(cx).read(cx).status, Status::Checking));
            assert_eq!(store(cx).read(cx).generation, generation + 1);

            store(cx).update(cx, |view, cx| {
                view.cancel(cx);
                view.status = Status::Available(release());
                cx.notify();
            });
            let generation = store(cx).read(cx).generation;
            window.render_frame(cx);
            window.render_frame(cx);
            assert!(matches!(store(cx).read(cx).status, Status::Available(_)));
            assert_eq!(store(cx).read(cx).generation, generation);
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn startup_checks_once_without_delay_then_waits_an_hour() {
        let directory = tempfile::tempdir().unwrap();
        let cx = TestAppContext::single();
        cx.update(|cx| {
            initialize(true, directory.path(), cx);
            let updater = store(cx);
            assert!(matches!(updater.read(cx).status, Status::Checking));
            assert_eq!(updater.read(cx).generation, 1);
            init(cx);
            assert_eq!(store(cx).entity_id(), updater.entity_id());
            updater.update(cx, |view, cx| view.check_automatically(cx));
            assert_eq!(updater.read(cx).generation, 1);
            updater.update(cx, |view, cx| view.cancel(cx));
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(15));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(store(cx).read(cx).generation, 2));
        cx.executor()
            .advance_clock(Duration::from_secs(60 * 60 - 16));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(store(cx).read(cx).generation, 2));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|cx| {
            let updater = store(cx);
            assert_eq!(updater.read(cx).generation, 3);
            updater.update(cx, |view, cx| view.cancel(cx));
        });
    }

    #[::core::prelude::v1::test]
    fn disabled_checks_stay_idle_and_system_proxy_is_the_default() {
        let directory = tempfile::tempdir().unwrap();
        let cx = TestAppContext::single();
        cx.update(|cx| {
            initialize(false, directory.path(), cx);
            assert!(matches!(store(cx).read(cx).status, Status::Idle));
            settings::store(cx).update(cx, |state, _| {
                state.preferences.proxy = settings::Preferences::default().proxy;
            });
            assert!(matches!(Updater::proxy(cx), beacon_updater::Proxy::System));
            settings::store(cx).update(cx, |state, _| {
                state.preferences.proxy = Proxy::Direct;
            });
            assert!(matches!(Updater::proxy(cx), beacon_updater::Proxy::Direct));
            settings::store(cx).update(cx, |state, _| {
                state.preferences.proxy = Proxy::Custom("http://localhost:8080".into());
            });
            assert!(matches!(Updater::proxy(cx), beacon_updater::Proxy::Custom(url) if url == "http://localhost:8080"));
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(60 * 60));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(matches!(store(cx).read(cx).status, Status::Idle));
            assert_eq!(store(cx).read(cx).generation, 0);
        });
    }

    #[::core::prelude::v1::test]
    fn automatic_check_failure_stays_quiet_and_can_retry() {
        let directory = tempfile::tempdir().unwrap();
        let cx = TestAppContext::single();
        cx.update(|cx| {
            initialize(true, directory.path(), cx);
            store(cx).update(cx, |view, cx| {
                // Cancel the real worker before delivering a deterministic
                // failure, so its completion cannot race this state assertion.
                view.cancel(cx);
                view.check_error("offline", cx);
                assert!(matches!(view.status, Status::Idle));
                view.check_automatically(cx);
                assert!(matches!(view.status, Status::Checking));
                view.cancel(cx);
            });
        });
    }

    #[::core::prelude::v1::test]
    fn manual_request_reuses_background_check_and_displays_its_error() {
        let directory = tempfile::tempdir().unwrap();
        let cx = TestAppContext::single();
        cx.update(|cx| {
            initialize(true, directory.path(), cx);
            store(cx).update(cx, |view, cx| {
                let generation = view.generation;
                view.check(cx);
                assert_eq!(view.generation, generation, "reuse the pending check");
                view.cancel(cx);
                view.check_error("offline", cx);
                assert!(matches!(&view.status, Status::Failed { message, release: None } if message == "offline"));
            });
        });
    }

    #[::core::prelude::v1::test]
    fn manual_check_reports_errors_with_automatic_checks_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let cx = TestAppContext::single();
        cx.update(|cx| {
            initialize(false, directory.path(), cx);
            store(cx).update(cx, |view, cx| {
                view.check(cx);
                assert!(matches!(view.status, Status::Checking));
                view.cancel(cx);
                view.check_error("offline", cx);
                assert!(matches!(&view.status, Status::Failed { message, release: None } if message == "offline"));
            });
        });
    }
}
