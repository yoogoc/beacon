//! Cluster health diagnostics view and finding deep-linking.
use super::*;
use beacon_kube::diagnostics::{Category, Finding, Issue, Report, Severity, SkipReason, TargetTab};
use gpui_kit::assets::IconName;

pub(super) enum DiagnosticsState {
    Unopened,
    Scanning { previous: Option<Report> },
    Ready(Report),
}

#[derive(Default)]
pub(super) struct DiagnosticsFilter {
    pub severity: Option<Severity>,
    pub category: Option<Category>,
}

impl ClusterView {
    pub(super) fn scan_diagnostics(
        &mut self,
        force_refresh: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let previous = match std::mem::replace(
            &mut self.diagnostics,
            DiagnosticsState::Scanning { previous: None },
        ) {
            DiagnosticsState::Ready(report) => Some(report),
            DiagnosticsState::Scanning { previous } => previous,
            DiagnosticsState::Unopened => None,
        };
        self.diagnostics = DiagnosticsState::Scanning { previous };
        let session = self.session.clone();
        let namespaces: Vec<String> = self.scoped_to.iter().cloned().collect();
        let scanning = Bridge::global(cx).run(async move {
            beacon_kube::diagnostics::scan(session, namespaces, force_refresh).await
        });

        self._diagnostics = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(report) = scanning.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.diagnostics = DiagnosticsState::Ready(report);
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn diagnostics_scanning(&self) -> bool {
        matches!(
            self.diagnostics,
            DiagnosticsState::Unopened | DiagnosticsState::Scanning { .. }
        )
    }

    pub(super) fn diagnostics_report(&self) -> Option<&Report> {
        match &self.diagnostics {
            DiagnosticsState::Ready(report) => Some(report),
            DiagnosticsState::Scanning { previous } => previous.as_ref(),
            DiagnosticsState::Unopened => None,
        }
    }

    pub(super) fn filtered_diagnostics_count(&self) -> Option<usize> {
        let report = self.diagnostics_report()?;
        Some(
            report
                .findings
                .iter()
                .filter(|finding| self.matches_diagnostic_filter(finding))
                .count(),
        )
    }

    fn matches_diagnostic_filter(&self, finding: &Finding) -> bool {
        self.diagnostics_filter
            .severity
            .is_none_or(|severity| finding.severity == severity)
            && self
                .diagnostics_filter
                .category
                .is_none_or(|category| finding.category == category)
    }

    fn open_diagnostic_finding(&self, finding: &Finding, cx: &mut Context<Self>) {
        let Some(kind) = self
            .session
            .discovery()
            .kinds()
            .iter()
            .find(|kind| {
                kind.resource.group == finding.resource_group
                    && kind.resource.kind == finding.resource_kind
            })
            .cloned()
        else {
            return;
        };
        let tab = match finding.target_tab {
            TargetTab::Overview => DetailTab::Overview,
            TargetTab::Configuration => DetailTab::Configuration,
            TargetTab::Network => DetailTab::Network,
            TargetTab::Events => DetailTab::Events,
        };
        cx.emit(ResourceRequested {
            kind: Arc::new(kind),
            scope: finding.target.namespace.iter().cloned().collect(),
            new_tab: false,
            target: Some(finding.target.clone()),
            tab: Some(tab),
        });
    }

    pub(super) fn render_diagnostics(&self, cx: &mut Context<Self>) -> AnyElement {
        let scanning = self.diagnostics_scanning();
        let report = self.diagnostics_report();

        let header = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .justify_between()
            .items_center()
            .flex_wrap()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.render_severity_filters(report, cx))
            .child(
                Button::new("diagnostics-rescan")
                    .small()
                    .outline()
                    .icon(IconName::RotateCcw)
                    .disabled(scanning)
                    .label(crate::i18n::text(if scanning {
                        "Scanning…"
                    } else {
                        "Rescan"
                    }))
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.scan_diagnostics(true, window, cx);
                    })),
            );

        let category_bar = h_flex()
            .px_3()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .flex_wrap()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.render_category_chip(None, report, cx))
            .children(
                [
                    Category::Config,
                    Category::Network,
                    Category::Workload,
                    Category::Storage,
                    Category::Rbac,
                ]
                .into_iter()
                .map(|category| self.render_category_chip(Some(category), report, cx)),
            );

        let skipped_banner = report.and_then(|report| self.render_skipped_banner(report, cx));

        let content: AnyElement = match report {
            None => self.waiting("Scanning cluster health…", cx),
            Some(report) => {
                let visible_skipped = report
                    .skipped
                    .iter()
                    .any(|s| s.reason != SkipReason::Unavailable);
                if report.findings.is_empty() {
                    if visible_skipped {
                        self.notice("No issues found in accessible resources.", cx)
                    } else {
                        self.notice("No issues found in this scope.", cx)
                    }
                } else {
                    let filtered: Vec<&Finding> = report
                        .findings
                        .iter()
                        .filter(|finding| self.matches_diagnostic_filter(finding))
                        .collect();
                    if filtered.is_empty() {
                        self.notice("No findings match the selected filters.", cx)
                    } else {
                        div()
                            .id("diagnostics-findings")
                            .test_support()
                            .size_full()
                            .overflow_y_scrollbar()
                            .child(v_flex().w_full().children(
                                filtered.into_iter().enumerate().map(|(index, finding)| {
                                    self.render_finding_row(index, finding, cx)
                                }),
                            ))
                            .into_any_element()
                    }
                }
            }
        };

        v_flex()
            .id("diagnostics-panel")
            .test_support()
            .size_full()
            .min_size_0()
            .child(header)
            .child(category_bar)
            .children(skipped_banner)
            .child(div().flex_1().min_size_0().child(content))
            .into_any_element()
    }

    fn render_severity_filters(
        &self,
        report: Option<&Report>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.diagnostics_filter.severity;
        let button = |id: &'static str,
                      target: Option<Severity>,
                      label: SharedString,
                      tone: Option<Tone>| {
            let selected = active == target;
            let btn = Button::new(id).xsmall();
            let btn = if selected { btn.primary() } else { btn.ghost() };
            btn.child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .when_some(tone.filter(|_| !selected), |row, tone| {
                        row.child(div().size(px(7.)).rounded_full().bg(cx.theme().tone(tone)))
                    })
                    .child(label),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.diagnostics_filter.severity = target;
                cx.notify();
            }))
        };

        let all_label = match report {
            Some(report) => format!("{} ({})", crate::i18n::text("All"), report.findings.len()),
            None => crate::i18n::text("All").to_string(),
        };
        let sev_label = |sev: Severity, text: &'static str| match report {
            Some(report) => format!(
                "{} ({})",
                crate::i18n::text(text),
                report.count_by_severity(sev)
            ),
            None => crate::i18n::text(text).to_string(),
        };

        h_flex()
            .gap_1()
            .items_center()
            .flex_wrap()
            .child(button("diagnostics-sev-all", None, all_label.into(), None))
            .child(button(
                "diagnostics-sev-critical",
                Some(Severity::Critical),
                sev_label(Severity::Critical, "Critical").into(),
                Some(Tone::Critical),
            ))
            .child(button(
                "diagnostics-sev-warning",
                Some(Severity::Warning),
                sev_label(Severity::Warning, "Warning").into(),
                Some(Tone::Warning),
            ))
            .child(button(
                "diagnostics-sev-info",
                Some(Severity::Info),
                sev_label(Severity::Info, "Info").into(),
                Some(Tone::Progressing),
            ))
    }

    fn render_category_chip(
        &self,
        category: Option<Category>,
        report: Option<&Report>,
        cx: &mut Context<Self>,
    ) -> Button {
        let selected = self.diagnostics_filter.category == category;
        let (id, base_label) = match category {
            None => ("diagnostics-cat-all", crate::i18n::text("All")),
            Some(Category::Config) => ("diagnostics-cat-config", crate::i18n::text("Config")),
            Some(Category::Network) => ("diagnostics-cat-network", crate::i18n::text("Network")),
            Some(Category::Workload) => ("diagnostics-cat-workload", crate::i18n::text("Workload")),
            Some(Category::Storage) => ("diagnostics-cat-storage", crate::i18n::text("Storage")),
            Some(Category::Rbac) => ("diagnostics-cat-rbac", crate::i18n::text("RBAC")),
        };
        let label = match (category, report) {
            (Some(cat), Some(report)) => {
                let count = report.count_by_category(cat);
                if count > 0 {
                    format!("{base_label} ({count})")
                } else {
                    base_label.to_string()
                }
            }
            _ => base_label.to_string(),
        };

        let btn = Button::new(id).xsmall().label(label);
        let btn = if selected { btn.outline() } else { btn.ghost() };
        btn.on_click(cx.listener(move |view, _, _, cx| {
            view.diagnostics_filter.category = category;
            cx.notify();
        }))
    }

    fn render_skipped_banner(&self, report: &Report, cx: &mut Context<Self>) -> Option<AnyElement> {
        let forbidden: Vec<&str> = report
            .skipped
            .iter()
            .filter(|s| s.reason == SkipReason::Forbidden)
            .map(|s| s.kind.as_str())
            .collect();
        let failed: Vec<&str> = report
            .skipped
            .iter()
            .filter(|s| matches!(s.reason, SkipReason::Failed | SkipReason::Timeout))
            .map(|s| s.kind.as_str())
            .collect();

        if forbidden.is_empty() && failed.is_empty() {
            return None;
        }

        let mut parts = Vec::new();
        if !forbidden.is_empty() {
            parts.push(
                crate::i18n::message(
                    "messages.diagnostics_skipped_forbidden",
                    &[("kinds", forbidden.join(", "))],
                )
                .to_string(),
            );
        }
        if !failed.is_empty() {
            parts.push(
                crate::i18n::message(
                    "messages.diagnostics_skipped_failed",
                    &[("kinds", failed.join(", "))],
                )
                .to_string(),
            );
        }

        Some(
            h_flex()
                .id("diagnostics-skipped")
                .test_support()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted.opacity(0.45))
                .text_xs()
                .text_color(cx.theme().tone(Tone::Warning))
                .child(Icon::new(IconName::CircleAlert).xsmall())
                .child(div().flex_1().min_w_0().child(parts.join(" · ")))
                .into_any_element(),
        )
    }

    fn render_finding_row(
        &self,
        index: usize,
        finding: &Finding,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tone = match finding.severity {
            Severity::Critical => Tone::Critical,
            Severity::Warning => Tone::Warning,
            Severity::Info => Tone::Progressing,
        };
        let category_label = match finding.category {
            Category::Config => crate::i18n::text("Config"),
            Category::Network => crate::i18n::text("Network"),
            Category::Workload => crate::i18n::text("Workload"),
            Category::Storage => crate::i18n::text("Storage"),
            Category::Rbac => crate::i18n::text("RBAC"),
        };
        let title = localized_issue_title(&finding.issue);
        let evidence = finding.issue.evidence();
        let target_label = format!("{} · {}", finding.resource_kind, finding.target);
        let finding_for_row = finding.clone();
        let finding_for_button = finding.clone();

        h_flex()
            .id(format!("diagnostic-finding-{index}"))
            .test_support()
            .w_full()
            .px_3()
            .py_2()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .hover(|row| row.bg(cx.theme().muted.opacity(0.5)))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.open_diagnostic_finding(&finding_for_row, cx);
            }))
            .child(
                div()
                    .size(px(8.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(cx.theme().tone(tone)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(cx.theme().muted)
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(category_label),
                            )
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(target_label),
                            ),
                    )
                    .when(!evidence.is_empty(), |col| {
                        col.child(
                            div()
                                .font_family("monospace")
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(evidence),
                        )
                    }),
            )
            .child(
                Button::new(format!("diagnostic-open-{index}"))
                    .xsmall()
                    .outline()
                    .label(crate::i18n::text("Open"))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.open_diagnostic_finding(&finding_for_button, cx);
                    })),
            )
            .into_any_element()
    }
}

fn localized_issue_title(issue: &Issue) -> String {
    match issue {
        Issue::MissingConfigRef {
            config_kind, name, ..
        } => crate::i18n::message(
            "messages.diagnostics_missing_config_ref",
            &[
                ("kind", config_kind.name().to_string()),
                ("name", name.clone()),
            ],
        )
        .to_string(),
        Issue::MissingConfigKey {
            config_kind,
            name,
            key,
            ..
        } => crate::i18n::message(
            "messages.diagnostics_missing_config_key",
            &[
                ("kind", config_kind.name().to_string()),
                ("name", name.clone()),
                ("key", key.clone()),
            ],
        )
        .to_string(),
        Issue::ServiceWithoutReadyEndpoints { .. } => {
            crate::i18n::text("Service has no ready endpoints").to_string()
        }
        Issue::IngressMissingService { service, .. } => crate::i18n::message(
            "messages.diagnostics_ingress_missing_service",
            &[("service", service.clone())],
        )
        .to_string(),
        Issue::IngressPortMismatch { service, port, .. } => crate::i18n::message(
            "messages.diagnostics_ingress_port_mismatch",
            &[("service", service.clone()), ("port", port.clone())],
        )
        .to_string(),
        Issue::IngressMissingTlsSecret { secret, .. } => crate::i18n::message(
            "messages.diagnostics_ingress_missing_tls",
            &[("secret", secret.clone())],
        )
        .to_string(),
        Issue::PodContainerProblem {
            reason, container, ..
        } => crate::i18n::message(
            "messages.diagnostics_pod_container_problem",
            &[("container", container.clone()), ("reason", reason.clone())],
        )
        .to_string(),
        Issue::PodPending { reason, .. } => crate::i18n::message(
            "messages.diagnostics_pod_pending",
            &[("reason", reason.clone())],
        )
        .to_string(),
        Issue::WorkloadUnavailable { ready, desired } => crate::i18n::message(
            "messages.diagnostics_workload_unavailable",
            &[
                ("ready", ready.to_string()),
                ("desired", desired.to_string()),
            ],
        )
        .to_string(),
        Issue::PvcMissingStorageClass { storage_class } => crate::i18n::message(
            "messages.diagnostics_pvc_missing_sc",
            &[("storage_class", storage_class.clone())],
        )
        .to_string(),
        Issue::PvcPending { .. } => crate::i18n::text("PVC is pending").to_string(),
        Issue::MissingServiceAccount { service_account } => crate::i18n::message(
            "messages.diagnostics_missing_sa",
            &[("service_account", service_account.clone())],
        )
        .to_string(),
        Issue::BrokenRoleRef {
            role_kind,
            role_name,
        } => crate::i18n::message(
            "messages.diagnostics_broken_role_ref",
            &[
                ("role_kind", role_kind.clone()),
                ("role_name", role_name.clone()),
            ],
        )
        .to_string(),
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod integration_tests {
    use super::*;
    use crate::feature_test_support as support;
    use crate::feature_test_support::OpenTestWindow as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn diagnostics_handles_forbidden_resources_filters_rescan_navigation_and_i18n() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());

        let (fixture, session) = support::fixture(
            cx,
            "diagnostics-ui",
            vec![
                json!({
                    "apiVersion": "apps/v1",
                    "kind": "Deployment",
                    "metadata": {
                        "name": "api",
                        "namespace": "default",
                        "uid": "deploy-api",
                        "creationTimestamp": "2026-04-08T10:00:00Z"
                    },
                    "spec": {
                        "replicas": 1,
                        "template": {
                            "spec": {
                                "containers": [{
                                    "name": "api",
                                    "envFrom": [
                                        { "configMapRef": { "name": "missing-cfg" } },
                                        { "secretRef": { "name": "denied-secret" } }
                                    ]
                                }]
                            }
                        }
                    },
                    "status": { "availableReplicas": 1 }
                }),
                json!({
                    "apiVersion": "v1",
                    "kind": "Service",
                    "metadata": {
                        "name": "orphan-svc",
                        "namespace": "default",
                        "uid": "svc-orphan",
                        "creationTimestamp": "2026-04-08T10:00:00Z"
                    },
                    "spec": {
                        "selector": { "app": "orphan" },
                        "ports": [{ "port": 80 }]
                    }
                }),
                json!({
                    "apiVersion": "v1",
                    "kind": "Pod",
                    "metadata": {
                        "name": "crash-pod",
                        "namespace": "default",
                        "uid": "pod-crash",
                        "creationTimestamp": "2026-04-08T10:00:00Z"
                    },
                    "status": {
                        "phase": "Running",
                        "containerStatuses": [{
                            "name": "worker",
                            "ready": false,
                            "restartCount": 4,
                            "state": { "waiting": { "reason": "CrashLoopBackOff" } }
                        }]
                    }
                }),
            ],
        );
        fixture.deny("secrets");

        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                crate::feature_test_support::set_view_retention(window, false);
                cx.new(|cx| {
                    let mut view = ClusterView::new(
                        session,
                        Some("default".into()),
                        None,
                        None,
                        false,
                        window,
                        cx,
                    );
                    view.show_mode(Mode::Diagnostics, window, cx);
                    view
                })
            })
        });

        support::settle(cx, |cx| {
            view.read_with(cx, |view, _| !view.diagnostics_scanning())
        });

        let requested = Arc::new(std::sync::Mutex::new(None));
        let observed = requested.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, event: &ResourceRequested, _| {
                if let Some(target) = &event.target {
                    *observed.lock().unwrap() =
                        Some((event.kind.resource.kind.clone(), target.clone(), event.tab));
                }
            })
            .detach();
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find("diagnostics-skipped")
                    .is_some_and(|el| el.visible()),
                "forbidden Secrets should surface in the skipped banner"
            );
            assert_eq!(view.read(cx).filtered_diagnostics_count(), Some(3));
            assert!(window.try_find("diagnostic-finding-0").is_some());
            assert!(window.try_find("diagnostic-finding-2").is_some());
            assert!(window.try_find("diagnostic-finding-3").is_none());

            // Severity filtering: Critical = 2 (ConfigMap + CrashLoopBackOff), Warning = 1 (Service).
            window.click("diagnostics-sev-critical", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).filtered_diagnostics_count(), Some(2));

            window.click("diagnostics-sev-warning", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).filtered_diagnostics_count(), Some(1));

            window.click("diagnostics-sev-all", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).filtered_diagnostics_count(), Some(3));

            // Category filtering: Config = 1 (Deployment/api), then deep-link opens Configuration tab.
            window.click("diagnostics-cat-config", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).filtered_diagnostics_count(), Some(1));
            window.click("diagnostic-open-0", cx);
        })
        .unwrap();

        let (kind, target, tab) = requested.lock().unwrap().clone().expect("deep-link event");
        assert_eq!(kind, "Deployment");
        assert_eq!(target, ObjectRef::new(Some("default".into()), "api"));
        assert_eq!(tab, Some(DetailTab::Configuration));

        // Fixing the missing ConfigMap and clicking Rescan clears that finding.
        fixture.put(json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": { "name": "missing-cfg", "namespace": "default", "uid": "cm-1" },
            "data": { "k": "v" }
        }));
        cx.update_window(window, |_, window, cx| {
            window.click("diagnostics-cat-all", cx);
            window.render_frame(cx);
            window.click("diagnostics-rescan", cx);
        })
        .unwrap();
        support::settle(cx, |cx| {
            view.read_with(cx, |view, _| !view.diagnostics_scanning())
        });
        assert_eq!(
            view.read_with(cx, |view, _| view.filtered_diagnostics_count()),
            Some(2)
        );

        // Verify Simplified Chinese rendering of Diagnostics UI controls.
        cx.update_window(window, |_, window, cx| {
            crate::i18n::apply(crate::i18n::Language::SimplifiedChinese, cx);
            window.render_frame(cx);
            assert_eq!(window.find("diagnostics-rescan").label(), Some("重新扫描"));
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn diagnostic_deep_link_opens_target_object_on_requested_detail_tab() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());

        let (_fixture, session) = support::fixture(
            cx,
            "diagnostics-deep-link",
            vec![json!({
                "apiVersion": "apps/v1",
                "kind": "Deployment",
                "metadata": {
                    "name": "api",
                    "namespace": "default",
                    "uid": "deploy-api",
                    "creationTimestamp": "2026-04-08T10:00:00Z"
                },
                "spec": {
                    "replicas": 1,
                    "template": { "spec": { "containers": [{ "name": "api" }] } }
                }
            })],
        );
        let deploy_kind = session
            .discovery()
            .kinds()
            .iter()
            .find(|k| k.resource.group == "apps" && k.resource.kind == "Deployment")
            .cloned()
            .unwrap();

        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                crate::feature_test_support::set_view_retention(window, false);
                cx.new(|cx| {
                    let mut view = ClusterView::new(
                        session,
                        Some("default".into()),
                        Some(Arc::new(deploy_kind)),
                        None,
                        false,
                        window,
                        cx,
                    );
                    view.reveal_target(
                        ObjectRef::new(Some("default".into()), "api"),
                        DetailTab::Configuration,
                        window,
                        cx,
                    );
                    view
                })
            })
        });

        support::settle(cx, |cx| {
            view.read_with(cx, |view, cx| {
                view.detail.as_ref().is_some_and(|detail| {
                    detail.read(cx).target().name == "api"
                        && detail.read(cx).active_tab() == DetailTab::Configuration
                })
            })
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let detail = view.read(cx).detail.as_ref().unwrap();
            assert_eq!(detail.read(cx).active_tab(), DetailTab::Configuration);
        })
        .unwrap();
    }
}
