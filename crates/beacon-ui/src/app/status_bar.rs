//! Bottom status bar and live watches/clusters activity popovers.
use super::*;

impl BeaconApp {
    fn set_activity_open(
        &mut self,
        menu: ActivityMenu,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !open && self.activity_open != Some(menu) {
            return;
        }
        self.activity_open = open.then_some(menu);
        self.activity_refresh = None;
        if open {
            // Only refresh the inspector while it is visible. This reads the
            // existing registry; it never lists resources or adds watches.
            self.activity_refresh = Some(cx.spawn_in(window, async |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    fn render_activity_menu(
        &self,
        menu: ActivityMenu,
        count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let opening = cx.entity().downgrade();
        let view = opening.clone();
        let (id, label, tooltip) = match menu {
            ActivityMenu::Watches => (
                "status-watches",
                "watches",
                "View watches in the current cluster",
            ),
            ActivityMenu::Clusters => ("status-clusters", "clusters", "View connected clusters"),
        };
        Popover::new(id)
            .anchor(Anchor::BottomRight)
            .open(self.activity_open == Some(menu))
            .on_open_change(move |open, window, cx| {
                let _ = opening.update(cx, |view, cx| {
                    view.set_activity_open(menu, *open, window, cx)
                });
            })
            .trigger(
                Button::new((id, 0usize))
                    .ghost()
                    .xsmall()
                    .h(px(20.))
                    .label(crate::i18n::message(
                        if label == "watches" {
                            "status.watches_count"
                        } else {
                            "status.clusters_count"
                        },
                        &[("count", count.to_string())],
                    ))
                    .tooltip(crate::i18n::text(tooltip)),
            )
            .content(move |_, _, cx| {
                let Some(app) = view.upgrade() else {
                    return div().into_any_element();
                };
                let app = app.read(cx);
                match menu {
                    ActivityMenu::Watches => match app.cluster() {
                        Some(cluster) => crate::activity::watches(cluster.read(cx).session(), cx),
                        None => crate::activity::panel(
                            "Watches (0)".into(),
                            "No connected cluster in the active tab.",
                            cx,
                        )
                        .into_any_element(),
                    },
                    ActivityMenu::Clusters => app.render_clusters(view.clone(), cx),
                }
            })
    }

    fn render_clusters(&self, view: WeakEntity<Self>, cx: &App) -> AnyElement {
        let mut sessions: Vec<_> = self.connections.read(cx).sessions.values().collect();
        sessions.sort_by_key(|session| session.id());
        let active = self.tabs.get(self.active).map(|tab| &tab.cluster);
        let rows = sessions.iter().map(|session| {
            let id = session.id().clone();
            let current = active == Some(&id);
            let tabs = self.tabs.iter().filter(|tab| tab.cluster == id).count();
            let health = session.health().borrow().clone();
            let target = id.clone();
            let view = view.clone();
            v_flex()
                .id(SharedString::from(format!("activity-cluster-{id}")))
                .gap_1()
                .p_2()
                .rounded_md()
                .cursor_pointer()
                .hover(|row| row.bg(cx.theme().muted))
                .when(current, |row| row.bg(cx.theme().muted))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(7.))
                                .rounded_full()
                                .bg(cx.theme().tone(crate::activity::health_tone(&health))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::MEDIUM)
                                .child(self.cluster_display_name(&id).to_string()),
                        )
                        .when(current, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(cx.theme().primary)
                                    .child(crate::i18n::text("Current")),
                            )
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "Kubernetes {} · {}",
                            session.version(),
                            session.server()
                        )),
                )
                .when_some(
                    self.context_entry(&id).and_then(ContextEntry::eks),
                    |row, eks| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("EKS · {} · {}", eks.region, eks.account_id)),
                        )
                    },
                )
                .child(div().text_xs().child(format!(
                    "{} · {tabs} tabs · {} watches · {} forwarding",
                    crate::i18n::text(health.label()),
                    session.active_watches(),
                    session.forwards().len(),
                )))
                .when_some(health.reason(), |row, reason| {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().tone(Tone::Warning))
                            .child(copyable_text("connection-reason", reason.to_string())),
                    )
                })
                .on_click(move |_, window, cx| {
                    let _ = view.update(cx, |app, cx| {
                        app.activity_open = None;
                        app.activity_refresh = None;
                        app.go_to(target.clone(), window, cx);
                    });
                })
        });
        crate::activity::panel(
            crate::i18n::message(
                "messages.clusters",
                &[("value0", (sessions.len()).to_string())],
            )
            .to_string(),
            "Connected sessions · click a cluster to open its tab",
            cx,
        )
        .child(
            div()
                .id("cluster-activity-list")
                .min_h_0()
                .overflow_y_scrollbar()
                .child(v_flex().gap_1().children(rows))
                .when(sessions.is_empty(), |list| {
                    list.child(crate::i18n::text("No connected clusters yet."))
                }),
        )
        .into_any_element()
    }

    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.tabs.get(self.active);
        let name = active.map(|tab| {
            if let Some(settings) = self.preferences.clusters.get(tab.cluster.as_str())
                && !settings.alias.is_empty()
            {
                return settings.alias.as_str();
            }
            self.context_entry(&tab.cluster)
                .map_or_else(|| tab.cluster.display_name(), ContextEntry::cluster_name)
        });
        let mut description = active
            .map(|tab| self.cluster_description(&tab.cluster))
            .unwrap_or_default();
        let (tone, status, watches) = match active.map(|tab| &tab.state) {
            None => (
                Tone::Unknown,
                if self.connections.read(cx).sessions.is_empty() {
                    "no cluster selected"
                } else {
                    "no tab open"
                }
                .to_string(),
                0,
            ),
            Some(TabState::Disconnected) => (
                Tone::Unknown,
                format!("{} · disconnected", name.unwrap_or_default()),
                0,
            ),
            Some(TabState::Connecting) => (
                Tone::Progressing,
                format!("{} · connecting", name.unwrap_or_default()),
                0,
            ),
            Some(TabState::Failed(reason)) => {
                description.push_str(&format!("\n{reason}"));
                (
                    Tone::Critical,
                    format!("{} · disconnected", name.unwrap_or_default()),
                    0,
                )
            }
            Some(TabState::Local(terminal)) => {
                let tab = &self.tabs[self.active];
                let session = self.connections.read(cx).sessions.get(&tab.cluster);
                let tone = session.map_or(Tone::Unknown, |s| {
                    crate::activity::health_tone(&s.health().borrow())
                });
                let status = format!(
                    "{} · {} · {}",
                    name.unwrap_or_default(),
                    crate::i18n::text("Local terminal"),
                    terminal.read(cx).namespace()
                );
                (tone, status, session.map_or(0, |s| s.active_watches()))
            }
            Some(TabState::Files(files)) => {
                let files = files.read(cx);
                let session = &files.session;
                description.push_str(&format!("\nAPI server: {}", session.server()));
                (
                    Tone::Healthy,
                    crate::i18n::message(
                        "messages.kubernetes_files",
                        &[
                            ("value0", (name.unwrap_or_default()).to_string()),
                            ("value1", (session.version()).to_string()),
                        ],
                    )
                    .to_string(),
                    session.active_watches(),
                )
            }
            Some(TabState::Connected(cluster)) => {
                let cluster = cluster.read(cx);
                let session = cluster.session();
                let health = cluster.health();
                description.push_str(&format!("\nAPI server: {}", session.server()));
                if let Some(reason) = health.reason() {
                    description.push_str(&format!("\n{reason}"));
                }
                let mut status = format!(
                    "{} · Kubernetes {} · {}",
                    name.unwrap_or_default(),
                    session.version(),
                    crate::i18n::text(health.label())
                );
                if self.tabs.len() > 1 {
                    status.push_str(&format!(" · {} tabs", self.tabs.len()));
                }
                let forwards = session.forwards().len();
                if forwards > 0 {
                    status.push_str(&format!(" · {forwards} forwarding"));
                }
                (
                    crate::activity::health_tone(health),
                    status,
                    session.active_watches(),
                )
            }
        };

        let has_update =
            crate::updates::maybe_store(cx).is_some_and(|store| store.read(cx).status.has_update());
        let update_color = cx.theme().resource_link();
        let copy_description = description.clone();
        h_flex()
            .w_full()
            .h(px(24.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().table_header())
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .id("app-version")
                            .test_support()
                            .child(format!("Beacon {}", env!("CARGO_PKG_VERSION"))),
                    )
                    .when(has_update, |version| {
                        version.child(
                            StatusButton::new("open-updates")
                                .h(px(18.))
                                .px_1p5()
                                .gap_1()
                                .rounded_full()
                                .bg(update_color.opacity(0.12))
                                .text_color(update_color)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .hover(move |button| button.bg(update_color.opacity(0.2)))
                                .accessibility_label(crate::i18n::text(
                                    "Update available — open Updates settings",
                                ))
                                .tooltip(|window, cx| {
                                    Tooltip::new(
                                        "A new version is available. Open Updates settings.",
                                    )
                                    .build(window, cx)
                                })
                                .child(
                                    Icon::new(gpui_kit::assets::IconName::Download).size(px(11.)),
                                )
                                .child(crate::i18n::text("Update"))
                                .on_click(|_, _, cx| crate::preferences::updates(cx)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(7.))
                            .rounded_full()
                            .bg(cx.theme().tone(tone)),
                    )
                    .child(
                        div()
                            .id("cluster-status")
                            .min_w_0()
                            .truncate()
                            .child(status)
                            .tooltip(move |window, cx| {
                                Tooltip::new(description.clone()).build(window, cx)
                            })
                            .context_menu(move |menu, _, _| {
                                menu.item(copy_item(
                                    "Copy connection details",
                                    copy_description.clone(),
                                ))
                            }),
                    )
                    .child(div().flex_shrink_0().child(self.render_activity_menu(
                        ActivityMenu::Watches,
                        watches,
                        cx,
                    )))
                    .child(div().flex_shrink_0().child(self.render_activity_menu(
                        ActivityMenu::Clusters,
                        self.connections.read(cx).sessions.len(),
                        cx,
                    ))),
            )
    }
}
