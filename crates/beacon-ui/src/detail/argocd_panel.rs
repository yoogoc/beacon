//! Argo CD Application detail view, reverse-tracking badge, live diff, and
//! Refresh/Sync actions.
use super::*;
use beacon_kube::argocd::{self, ApplicationSummary, ManagedResource, RefreshMode, SyncOptions};
use gpui_kit::component::Icon;

#[derive(Default)]
pub(super) struct ArgoCdState {
    owner: Option<(Arc<Kind>, ObjectRef)>,
    owner_hint: Option<argocd::ManagedBy>,
    _owner_task: Option<Task<()>>,
    only_attention: bool,
    sync_open: bool,
    sync_prune: bool,
    sync_dry_run: bool,
    sync_force: bool,
    busy: bool,
    status: Option<(Tone, String)>,
    _action_task: Option<Task<()>>,
    _diff_task: Option<Task<()>>,
}

impl DetailView {
    pub(super) fn resolve_argocd_owner(&mut self, cx: &mut Context<Self>) {
        if argocd::is_application(&self.kind.resource.group, &self.kind.resource.kind) {
            self.argocd.owner = None;
            self.argocd.owner_hint = None;
            self.argocd._owner_task = None;
            return;
        }
        let has_argocd = self
            .session
            .discovery()
            .kinds()
            .iter()
            .any(|kind| argocd::is_application(&kind.resource.group, &kind.resource.kind));
        if !has_argocd {
            self.argocd.owner = None;
            self.argocd.owner_hint = None;
            self.argocd._owner_task = None;
            return;
        }
        let next_hint = argocd::managed_by(&self.object);
        if next_hint == self.argocd.owner_hint {
            return;
        }
        self.argocd.owner_hint = next_hint.clone();
        self.argocd.owner = None;
        self.argocd._owner_task = None;
        let Some(managed) = next_hint else {
            return;
        };
        let session = self.session.clone();
        let resolving = Bridge::global(cx)
            .run(async move { argocd::resolve_application(session, &managed).await });
        self.argocd._owner_task = Some(cx.spawn(async move |this, cx| {
            let Ok(resolved) = resolving.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.argocd.owner = resolved;
                cx.notify();
            });
        }));
    }

    pub(super) fn render_argocd_owner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (kind, target) = self.argocd.owner.as_ref()?.clone();
        let label = target.to_string();
        Some(
            h_flex()
                .id("argocd-managed-by")
                .test_support()
                .w_full()
                .py_2p5()
                .gap_2()
                .items_center()
                .flex_wrap()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(IconName::GitCompareArrows).xsmall())
                .child(crate::i18n::text("Managed by Argo CD"))
                .child(
                    Button::new("argocd-open-owner")
                        .link()
                        .xsmall()
                        .label(label)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(OwnerRequested {
                                kind: kind.clone(),
                                target: target.clone(),
                            });
                        })),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_argocd_application(&self, cx: &mut Context<Self>) -> AnyElement {
        let summary = argocd::parse_application(&self.object);
        let may_patch = crate::actions::may_apply(&self.kind, self.rules.as_deref());
        let op_running = summary
            .operation
            .as_ref()
            .is_some_and(argocd::OperationState::is_running);

        let mut sections = v_flex()
            .id("argocd-application-panel")
            .test_support()
            .w_full()
            .min_w_0();

        // Status + Refresh / Sync action strip
        sections = sections.child(self.render_argocd_actions(&summary, may_patch, op_running, cx));

        // Sources & Destination overview
        sections = sections.child(self.render_argocd_metadata(&summary, cx));

        // Conditions warning block (only when present)
        if !summary.conditions.is_empty() {
            sections = sections.child(self.render_argocd_conditions(&summary, cx));
        }

        // Managed resources list with attention filter, click-to-open, and Diff
        sections = sections.child(self.render_argocd_resources(&summary, cx));

        sections.into_any_element()
    }

    fn render_argocd_actions(
        &self,
        summary: &ApplicationSummary,
        may_patch: bool,
        op_running: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sync_label = summary.sync_status.label().to_owned();
        let sync_tone = crate::status::tone(&sync_label);
        let health_label = summary.health_status.label().to_owned();
        let health_tone = crate::status::tone(&health_label);
        let busy = self.argocd.busy;

        let mut block = self.overview_block("argocd-actions-section", cx).child(
            h_flex()
                .w_full()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(self.status_badge("argocd-sync-badge", &sync_label, sync_tone, cx))
                        .child(self.status_badge(
                            "argocd-health-badge",
                            &health_label,
                            health_tone,
                            cx,
                        ))
                        .when_some(summary.auto_sync.as_ref(), |row, auto| {
                            let mut parts = vec![crate::i18n::text("Auto-sync").to_string()];
                            if auto.prune {
                                parts.push(crate::i18n::text("Prune").to_string());
                            }
                            if auto.self_heal {
                                parts.push(crate::i18n::text("Self-heal").to_string());
                            }
                            row.child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(cx.theme().muted)
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(parts.join(" · ")),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Button::new("argocd-refresh")
                                .xsmall()
                                .outline()
                                .icon(IconName::RotateCcw)
                                .disabled(!may_patch || busy)
                                .label(crate::i18n::text(if busy {
                                    "Refreshing…"
                                } else {
                                    "Refresh"
                                }))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.trigger_argocd_refresh(RefreshMode::Normal, window, cx);
                                })),
                        )
                        .child(
                            Button::new("argocd-hard-refresh")
                                .xsmall()
                                .ghost()
                                .disabled(!may_patch || busy)
                                .label(crate::i18n::text("Hard refresh"))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.trigger_argocd_refresh(RefreshMode::Hard, window, cx);
                                })),
                        )
                        .child(
                            Button::new("argocd-sync-toggle")
                                .xsmall()
                                .primary()
                                .disabled(!may_patch || busy || op_running)
                                .label(crate::i18n::text(if op_running {
                                    "Syncing…"
                                } else {
                                    "Sync…"
                                }))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.argocd.sync_open = !view.argocd.sync_open;
                                    cx.notify();
                                })),
                        ),
                ),
        );

        if let Some(health_msg) = &summary.health_message {
            block = block.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().tone(health_tone))
                    .child(copyable_text("argocd-health-message", health_msg.clone())),
            );
        }

        if let Some(op) = &summary.operation {
            let op_tone = match op.phase.as_str() {
                "Running" | "Terminating" => Tone::Progressing,
                "Succeeded" => Tone::Healthy,
                "Failed" | "Error" => Tone::Critical,
                _ => Tone::Unknown,
            };
            let mut line = h_flex()
                .id("argocd-operation-state")
                .test_support()
                .flex_wrap()
                .gap_2()
                .items_center()
                .text_xs()
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(crate::i18n::text("Operation")),
                )
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().tone(op_tone))
                        .child(op.phase.clone()),
                );
            if let Some(rev) = &op.revision {
                let short = if rev.len() > 7 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                    &rev[..7]
                } else {
                    rev.as_str()
                };
                line = line.child(
                    div()
                        .font_family("monospace")
                        .text_color(cx.theme().muted_foreground)
                        .child(short.to_owned()),
                );
            }
            if let Some(message) = &op.message {
                line = line.child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(copyable_text("argocd-op-message", message.clone())),
                );
            }
            block = block.child(line);
        }

        if self.argocd.sync_open {
            block = block.child(self.render_argocd_sync_review(summary, may_patch, op_running, cx));
        }

        if let Some((tone, message)) = &self.argocd.status {
            block = block.child(
                v_flex()
                    .id("argocd-action-status")
                    .test_support()
                    .gap_1()
                    .text_xs()
                    .text_color(cx.theme().tone(*tone))
                    .child(copyable_text("argocd-status-text", message.clone()))
                    .children(crate::permissions::error_link(
                        "argocd-permissions",
                        self.session.clone(),
                        message,
                        beacon_kube::rbac::Query {
                            verb: "patch".into(),
                            group: self.kind.resource.group.clone(),
                            resource: self.kind.resource.plural.clone(),
                            namespace: self.target.namespace.clone(),
                            name: Some(self.target.name.clone()),
                            ..Default::default()
                        },
                    )),
            );
        }

        block.into_any_element()
    }

    fn status_badge(
        &self,
        id: &'static str,
        label: &str,
        tone: Tone,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .id(id)
            .test_support()
            .gap_1p5()
            .px_2()
            .py_0p5()
            .rounded_md()
            .bg(cx.theme().tone_surface(tone))
            .text_color(cx.theme().tone(tone))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .items_center()
            .child(div().size(px(6.)).rounded_full().bg(cx.theme().tone(tone)))
            .child(crate::i18n::text(label))
    }

    fn render_argocd_sync_review(
        &self,
        summary: &ApplicationSummary,
        may_patch: bool,
        op_running: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let out_of_sync: Vec<&ManagedResource> = summary
            .resources
            .iter()
            .filter(|res| res.sync_status.is_out_of_sync() || res.requires_pruning)
            .collect();
        let busy = self.argocd.busy;
        let prune = self.argocd.sync_prune;
        let dry_run = self.argocd.sync_dry_run;
        let force = self.argocd.sync_force;

        let toggle_chip = |id: &'static str,
                           label: &'static str,
                           active: bool,
                           on_toggle: fn(&mut ArgoCdState)| {
            let btn = Button::new(id).xsmall().label(crate::i18n::text(label));
            let btn = if active { btn.primary() } else { btn.outline() };
            btn.on_click(cx.listener(move |view, _, _, cx| {
                on_toggle(&mut view.argocd);
                cx.notify();
            }))
        };

        v_flex()
            .id("argocd-sync-review")
            .test_support()
            .w_full()
            .p_3()
            .gap_2p5()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.opacity(0.35))
            .child(if out_of_sync.is_empty() {
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(crate::i18n::text("All resources are currently synced."))
                    .into_any_element()
            } else {
                v_flex()
                    .gap_1()
                    .child(
                        div().text_xs().font_weight(FontWeight::MEDIUM).child(
                            crate::i18n::message(
                                "messages.argocd_out_of_sync_summary",
                                &[("count", out_of_sync.len().to_string())],
                            )
                            .to_string(),
                        ),
                    )
                    .children(out_of_sync.iter().take(10).enumerate().map(|(i, res)| {
                        let target = res.object_ref();
                        h_flex()
                            .id(("argocd-sync-item", i))
                            .gap_2()
                            .text_xs()
                            .font_family("monospace")
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{} · {target}", res.kind))
                            .when(res.requires_pruning, |row| {
                                row.child(
                                    div()
                                        .text_color(cx.theme().tone(Tone::Warning))
                                        .child(crate::i18n::text("Prune required")),
                                )
                            })
                    }))
                    .into_any_element()
            })
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1p5()
                            .child(toggle_chip("argocd-opt-prune", "Prune", prune, |s| {
                                s.sync_prune = !s.sync_prune;
                            }))
                            .child(toggle_chip("argocd-opt-dry-run", "Dry run", dry_run, |s| {
                                s.sync_dry_run = !s.sync_dry_run;
                            }))
                            .child(toggle_chip("argocd-opt-force", "Force", force, |s| {
                                s.sync_force = !s.sync_force;
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("argocd-sync-cancel")
                                    .xsmall()
                                    .ghost()
                                    .label(crate::i18n::text("Cancel"))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.argocd.sync_open = false;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("argocd-sync-confirm")
                                    .xsmall()
                                    .primary()
                                    .disabled(!may_patch || busy || op_running)
                                    .label(crate::i18n::text("Confirm sync"))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.trigger_argocd_sync(window, cx);
                                    })),
                            ),
                    ),
            )
    }

    fn render_argocd_metadata(
        &self,
        summary: &ApplicationSummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rows: Vec<(String, Option<String>)> = vec![
            (
                crate::i18n::text("Project").to_string(),
                summary.project.clone(),
            ),
            (
                crate::i18n::text("Destination").to_string(),
                summary.destination_label(),
            ),
            (
                crate::i18n::text("Revision").to_string(),
                summary.short_revision(),
            ),
        ];

        for (idx, source) in summary.sources.iter().enumerate() {
            let mut details = vec![source.repo_url.clone()];
            if let Some(rev) = &source.target_revision {
                details.push(format!("@{rev}"));
            }
            if let Some(path) = &source.path {
                details.push(path.clone());
            } else if let Some(chart) = &source.chart {
                details.push(chart.clone());
            }
            let label = if summary.sources.len() == 1 {
                crate::i18n::text("Sources").to_string()
            } else {
                format!("{} #{}", crate::i18n::text("Sources"), idx + 1)
            };
            rows.push((label, Some(details.join(" · "))));
        }

        self.overview_block("argocd-source-section", cx)
            .child(self.field_rows(&rows, cx))
            .into_any_element()
    }

    fn render_argocd_conditions(
        &self,
        summary: &ApplicationSummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.overview_block("argocd-conditions-section", cx)
            .child(self.heading("Conditions", cx))
            .children(summary.conditions.iter().enumerate().map(|(i, cond)| {
                v_flex()
                    .id(("argocd-condition", i))
                    .gap_0p5()
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().tone_surface(Tone::Warning))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().tone(Tone::Warning))
                            .child(cond.kind.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .child(copyable_text("argocd-cond-msg", cond.message.clone())),
                    )
            }))
            .into_any_element()
    }

    fn render_argocd_resources(
        &self,
        summary: &ApplicationSummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let total = summary.resources.len();
        let attention_count = summary
            .resources
            .iter()
            .filter(|res| res.needs_attention())
            .count();
        let only_attention = self.argocd.only_attention;

        let visible: Vec<&ManagedResource> = summary
            .resources
            .iter()
            .filter(|res| !only_attention || res.needs_attention())
            .collect();

        let filter_btn = Button::new("argocd-filter-attention")
            .xsmall()
            .label(format!(
                "{} ({attention_count})",
                crate::i18n::text("OutOfSync / Unhealthy")
            ));
        let filter_btn = if only_attention {
            filter_btn.primary()
        } else {
            filter_btn.outline()
        };

        let header = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(self.heading(
                format!("{} ({total})", crate::i18n::text("Managed resources")),
                cx,
            ))
            .child(filter_btn.on_click(cx.listener(|view, _, _, cx| {
                view.argocd.only_attention = !view.argocd.only_attention;
                cx.notify();
            })));

        let body: AnyElement = if total == 0 {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(crate::i18n::text("No managed resources reported."))
                .into_any_element()
        } else if visible.is_empty() {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(crate::i18n::text(
                    "All managed resources are synced and healthy.",
                ))
                .into_any_element()
        } else {
            v_flex()
                .id("argocd-resources")
                .test_support()
                .w_full()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden()
                .children(
                    visible
                        .into_iter()
                        .enumerate()
                        .map(|(index, res)| self.render_managed_resource_row(index, res, cx)),
                )
                .into_any_element()
        };

        self.overview_block("argocd-resources-section", cx)
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn render_managed_resource_row(
        &self,
        index: usize,
        res: &ManagedResource,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sync_label = res.sync_status.label().to_owned();
        let sync_tone = crate::status::tone(&sync_label);
        let health_label = res.health_status.as_ref().map(|h| h.label().to_owned());
        let health_tone = health_label
            .as_deref()
            .map(crate::status::tone)
            .unwrap_or(Tone::Unknown);
        let target = res.object_ref();
        let kind_match = self
            .session
            .discovery()
            .kinds()
            .iter()
            .find(|k| k.resource.group == res.group && k.resource.kind == res.kind)
            .cloned()
            .map(Arc::new);
        let is_missing = matches!(res.health_status, Some(argocd::HealthStatus::Missing));

        let label = format!("{} · {target}", res.kind);
        let title_el: AnyElement = match kind_match.clone() {
            Some(kind) if !is_missing => Link::new(("argocd-res-open", index))
                .accessibility_label(label.clone())
                .cursor_pointer()
                .font_family("monospace")
                .text_xs()
                .text_color(cx.theme().resource_link())
                .hover(|this| this.underline())
                .child(label)
                .on_activate(cx.listener(move |_, _, _, cx| {
                    cx.emit(OwnerRequested {
                        kind: kind.clone(),
                        target: target.clone(),
                    });
                }))
                .into_any_element(),
            _ => div()
                .font_family("monospace")
                .text_xs()
                .text_color(cx.theme().foreground)
                .child(label)
                .into_any_element(),
        };

        let diff_target = res.object_ref();
        h_flex()
            .id(format!("argocd-resource-{index}"))
            .test_support()
            .w_full()
            .px_2p5()
            .py_2()
            .gap_2()
            .items_center()
            .when(index > 0, |row| {
                row.border_t_1().border_color(cx.theme().border)
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(title_el)
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .child(
                                div()
                                    .text_color(cx.theme().tone(sync_tone))
                                    .child(crate::i18n::text(&sync_label)),
                            )
                            .when_some(health_label, |row, health| {
                                row.child(
                                    div()
                                        .text_color(cx.theme().tone(health_tone))
                                        .child(crate::i18n::text(&health)),
                                )
                            })
                            .when(res.hook, |row| {
                                row.child(
                                    div()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(crate::i18n::text("Hook")),
                                )
                            })
                            .when(res.requires_pruning, |row| {
                                row.child(
                                    div()
                                        .text_color(cx.theme().tone(Tone::Warning))
                                        .child(crate::i18n::text("Prune required")),
                                )
                            })
                            .when_some(res.sync_wave.filter(|&w| w != 0), |row, wave| {
                                row.child(
                                    div().text_color(cx.theme().muted_foreground).child(
                                        crate::i18n::message(
                                            "messages.argocd_sync_wave",
                                            &[("wave", wave.to_string())],
                                        )
                                        .to_string(),
                                    ),
                                )
                            }),
                    )
                    .when_some(res.health_message.clone(), |col, msg| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(msg),
                        )
                    }),
            )
            .when_some(kind_match.filter(|_| !is_missing), |row, kind| {
                row.child(
                    Button::new(format!("argocd-resource-diff-{index}"))
                        .xsmall()
                        .ghost()
                        .label(crate::i18n::text("Diff"))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.open_argocd_resource_diff(
                                kind.clone(),
                                diff_target.clone(),
                                window,
                                cx,
                            );
                        })),
                )
            })
            .into_any_element()
    }

    fn trigger_argocd_refresh(
        &mut self,
        mode: RefreshMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.argocd.busy || !crate::actions::may_apply(&self.kind, self.rules.as_deref()) {
            return;
        }
        self.argocd.busy = true;
        self.argocd.status = None;
        cx.notify();

        let session = self.session.clone();
        let resource = self.kind.resource.clone();
        let target = self.target.clone();
        let task = Bridge::global(cx).run(async move {
            session
                .refresh_argocd_application(resource, target, mode)
                .await
        });

        self.argocd._action_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.argocd.busy = false;
                match result {
                    Ok(Ok(updated)) => {
                        view.refresh(
                            Arc::new(beacon_kube::store::slim_for_resource(
                                updated,
                                &view.kind.resource,
                            )),
                            view.rules.clone(),
                            cx,
                        );
                        view.argocd.status = Some((
                            Tone::Healthy,
                            crate::i18n::text(match mode {
                                RefreshMode::Normal => "Refresh requested.",
                                RefreshMode::Hard => "Hard refresh requested.",
                            })
                            .to_string(),
                        ));
                    }
                    Ok(Err(error)) => {
                        view.argocd.status = Some((Tone::Critical, error.user_message()));
                    }
                    Err(error) => {
                        view.argocd.status = Some((Tone::Critical, error.to_string()));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn trigger_argocd_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.argocd.busy || !crate::actions::may_apply(&self.kind, self.rules.as_deref()) {
            return;
        }
        let options = SyncOptions {
            prune: self.argocd.sync_prune,
            dry_run: self.argocd.sync_dry_run,
            force: self.argocd.sync_force,
            revision: None,
        };
        self.argocd.busy = true;
        self.argocd.status = None;
        cx.notify();

        let session = self.session.clone();
        let resource = self.kind.resource.clone();
        let target = self.target.clone();
        let task = Bridge::global(cx).run(async move {
            session
                .sync_argocd_application(resource, target, options)
                .await
        });

        self.argocd._action_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.argocd.busy = false;
                match result {
                    Ok(Ok(updated)) => {
                        view.argocd.sync_open = false;
                        view.refresh(
                            Arc::new(beacon_kube::store::slim_for_resource(
                                updated,
                                &view.kind.resource,
                            )),
                            view.rules.clone(),
                            cx,
                        );
                        view.argocd.status = Some((
                            Tone::Healthy,
                            crate::i18n::text("Sync started.").to_string(),
                        ));
                    }
                    Ok(Err(error)) => {
                        view.argocd.status = Some((Tone::Critical, error.user_message()));
                    }
                    Err(error) => {
                        view.argocd.status = Some((Tone::Critical, error.to_string()));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn open_argocd_resource_diff(
        &mut self,
        kind: Arc<Kind>,
        target: ObjectRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session.clone();
        let resource = kind.resource.clone();
        let target_clone = target.clone();
        let fetching = Bridge::global(cx).run(async move {
            let live = session
                .get_object(resource, target_clone.namespace, target_clone.name)
                .await?;
            Ok::<_, beacon_kube::Error>(argocd::live_vs_last_applied(&live))
        });

        self.argocd._diff_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = fetching.await;
            let _ = this.update_in(cx, |view, window, cx| {
                match result {
                    Ok(Ok(Some((desired, live)))) => {
                        match crate::yaml_review::Preview::apply(desired, live) {
                            Ok(preview) => {
                                let context = format!(
                                    "{} · {} · {}",
                                    view.session.id().display_name(),
                                    kind.resource.kind,
                                    target
                                );
                                let review = crate::yaml_review::open(
                                    preview, context, false, false, window, cx,
                                );
                                review.update(cx, |review, _| review.read_only());
                            }
                            Err(error) => {
                                view.argocd.status = Some((Tone::Critical, error));
                            }
                        }
                    }
                    Ok(Ok(None)) => {
                        view.argocd.status = Some((
                            Tone::Warning,
                            crate::i18n::text(
                                "No last-applied configuration on this resource to diff against.",
                            )
                            .to_string(),
                        ));
                    }
                    Ok(Err(error)) => {
                        view.argocd.status = Some((Tone::Critical, error.user_message()));
                    }
                    Err(error) => {
                        view.argocd.status = Some((Tone::Critical, error.to_string()));
                    }
                }
                cx.notify();
            });
        }));
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod integration_tests {
    use super::*;
    use crate::feature_test_support as support;
    use crate::feature_test_support::OpenTestWindow as _;
    use beacon_kube::{ClusterId, test_support::Fixture};
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    fn argocd_fixture(
        cx: &mut TestAppContext,
        id: &str,
        objects: Vec<Value>,
    ) -> (Fixture, Arc<ClusterSession>) {
        let runtime = cx.read(|cx| crate::bridge::Bridge::global(cx).handle());
        runtime.block_on(async move {
            let fixture = Fixture::start(objects).await;
            let kinds = vec![
                support::kind("argoproj.io", "Application", "applications"),
                support::kind("argoproj.io", "ApplicationSet", "applicationsets"),
                support::kind("argoproj.io", "AppProject", "appprojects"),
                support::kind("apps", "Deployment", "deployments"),
                support::kind("", "ConfigMap", "configmaps"),
                support::kind("", "Service", "services"),
            ];
            let session = Arc::new(ClusterSession::for_testing(
                ClusterId::new(id),
                fixture.url.clone(),
                kinds,
            ));
            (fixture, session)
        })
    }

    fn sample_application() -> Value {
        json!({
            "apiVersion": "argoproj.io/v1alpha1",
            "kind": "Application",
            "metadata": {
                "name": "payments",
                "namespace": "argocd",
                "uid": "app-uid-1",
                "resourceVersion": "10",
                "creationTimestamp": "2026-04-08T10:00:00Z"
            },
            "spec": {
                "project": "core",
                "source": {
                    "repoURL": "https://github.com/acme/gitops.git",
                    "targetRevision": "main",
                    "path": "apps/payments"
                },
                "destination": {
                    "name": "in-cluster",
                    "namespace": "prod"
                },
                "syncPolicy": {
                    "automated": { "prune": true, "selfHeal": true }
                }
            },
            "status": {
                "sync": { "status": "OutOfSync", "revision": "abcdef1234567890" },
                "health": { "status": "Degraded", "message": "Deployment prod/payments is degraded" },
                "operationState": {
                    "phase": "Succeeded",
                    "message": "successfully synced",
                    "syncResult": { "revision": "abcdef1234567890" }
                },
                "resources": [
                    {
                        "group": "",
                        "version": "v1",
                        "kind": "ConfigMap",
                        "namespace": "prod",
                        "name": "app-cfg",
                        "status": "OutOfSync",
                        "requiresPruning": true
                    },
                    {
                        "group": "apps",
                        "version": "v1",
                        "kind": "Deployment",
                        "namespace": "prod",
                        "name": "payments",
                        "status": "OutOfSync",
                        "health": { "status": "Degraded" }
                    },
                    {
                        "group": "",
                        "version": "v1",
                        "kind": "Service",
                        "namespace": "prod",
                        "name": "payments",
                        "status": "Synced",
                        "health": { "status": "Healthy" }
                    }
                ]
            }
        })
    }

    #[::core::prelude::v1::test]
    fn argocd_application_panel_filters_resources_opens_diff_and_runs_refresh_and_sync() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());

        let desired_cm = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": { "name": "app-cfg", "namespace": "prod" },
            "data": { "mode": "desired" }
        });
        let live_cm = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {
                "name": "app-cfg",
                "namespace": "prod",
                "uid": "cm-uid-1",
                "resourceVersion": "5",
                "annotations": {
                    "kubectl.kubernetes.io/last-applied-configuration": desired_cm.to_string()
                }
            },
            "data": { "mode": "drifted" }
        });

        let app_json = sample_application();
        let (fixture, session) = argocd_fixture(cx, "argocd-ui", vec![app_json.clone(), live_cm]);
        let app_kind = Arc::new(support::kind("argoproj.io", "Application", "applications"));
        let app_obj: Arc<DynamicObject> = Arc::new(serde_json::from_value(app_json).unwrap());

        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                crate::feature_test_support::set_view_retention(window, false);
                cx.new(|cx| DetailView::new(session, app_kind, app_obj, None, window, cx))
            })
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("argocd-application-panel").is_some());
            assert!(window.try_find("argocd-resource-0").is_some());
            assert!(window.try_find("argocd-resource-2").is_some());
            assert!(window.try_find("argocd-resource-3").is_none());

            // Toggle attention filter: 3 resources -> 2 OutOfSync/Degraded resources.
            window.click("argocd-filter-attention", cx);
            window.render_frame(cx);
            assert!(window.try_find("argocd-resource-0").is_some());
            assert!(window.try_find("argocd-resource-1").is_some());
            assert!(window.try_find("argocd-resource-2").is_none());

            // Trigger normal refresh.
            window.click("argocd-refresh", cx);
        })
        .unwrap();

        support::settle(cx, |cx| !view.read_with(cx, |v, _| v.argocd.busy));
        assert_eq!(
            fixture
                .object("Application", "payments")
                .pointer("/metadata/annotations/argocd.argoproj.io~1refresh"),
            Some(&json!("normal"))
        );

        // Open Sync review, toggle Prune + Force, and confirm sync.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("argocd-sync-toggle", cx);
            window.render_frame(cx);
            assert!(window.try_find("argocd-sync-review").is_some());
            window.click("argocd-opt-prune", cx);
            window.click("argocd-opt-force", cx);
            window.click("argocd-sync-confirm", cx);
        })
        .unwrap();

        support::settle(cx, |cx| !view.read_with(cx, |v, _| v.argocd.busy));
        let synced = fixture.object("Application", "payments");
        assert_eq!(synced.pointer("/operation/sync/prune"), Some(&json!(true)));
        assert_eq!(
            synced.pointer("/operation/sync/syncStrategy/apply/force"),
            Some(&json!(true))
        );
        assert!(!view.read_with(cx, |v, _| v.argocd.sync_open));

        // Open Desired vs Live Diff for ConfigMap/app-cfg (index 0 in attention-sorted list).
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("argocd-resource-diff-0", cx);
        })
        .unwrap();
        support::render_until(cx, window, |window| {
            window
                .try_find("cancel-yaml-review")
                .is_some_and(|el| el.visible())
        });
        cx.update_window(window, |_, window, cx| {
            assert_eq!(
                window.find("confirm-yaml-review").disabled(),
                Some(true),
                "read-only Argo CD diff must disable the write confirmation button"
            );
            window.click("cancel-yaml-review", cx);
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn tracked_resource_shows_managed_by_argo_cd_link_and_navigates_to_application() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());

        let deploy_json = json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {
                "name": "payments",
                "namespace": "prod",
                "uid": "deploy-uid-1",
                "annotations": {
                    "argocd.argoproj.io/tracking-id": "payments:apps/Deployment:prod/payments"
                }
            },
            "spec": { "replicas": 2 }
        });
        let (_fixture, session) = argocd_fixture(
            cx,
            "argocd-reverse-track",
            vec![sample_application(), deploy_json.clone()],
        );
        let deploy_kind = Arc::new(support::kind("apps", "Deployment", "deployments"));
        let deploy_obj: Arc<DynamicObject> = Arc::new(serde_json::from_value(deploy_json).unwrap());

        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                crate::feature_test_support::set_view_retention(window, false);
                cx.new(|cx| DetailView::new(session, deploy_kind, deploy_obj, None, window, cx))
            })
        });

        support::settle(cx, |cx| view.read_with(cx, |v, _| v.argocd.owner.is_some()));

        let navigated = Arc::new(std::sync::Mutex::new(None));
        let observed = navigated.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, event: &OwnerRequested, _| {
                *observed.lock().unwrap() =
                    Some((event.kind.resource.kind.clone(), event.target.clone()));
            })
            .detach();
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("argocd-managed-by").is_some());
            window.click("argocd-open-owner", cx);
        })
        .unwrap();

        let (kind, target) = navigated.lock().unwrap().clone().expect("owner event");
        assert_eq!(kind, "Application");
        assert_eq!(target, ObjectRef::new(Some("argocd".into()), "payments"));
    }
}
