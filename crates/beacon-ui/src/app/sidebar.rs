//! Cluster tree sidebar and context display helpers.
use super::*;

impl BeaconApp {
    pub(super) fn context_entry(&self, id: &ClusterId) -> Option<&ContextEntry> {
        self.contexts.as_ref().ok()?.get(id)
    }

    pub(super) fn base_cluster_name<'a>(&'a self, id: &'a ClusterId) -> &'a str {
        if let Some(settings) = self.preferences.clusters.get(id.as_str())
            && !settings.alias.is_empty()
        {
            return &settings.alias;
        }
        self.context_entry(id)
            .map_or_else(|| id.display_name(), ContextEntry::display_name)
    }
    pub(super) fn cluster_display_name(&self, id: &ClusterId) -> String {
        let name = self.base_cluster_name(id);
        self.source_labels
            .get(id)
            .map_or_else(|| name.to_string(), |source| format!("{name} · {source}"))
    }

    pub(super) fn cluster_description(&self, id: &ClusterId) -> String {
        match self.context_entry(id) {
            Some(entry) => format!(
                "{}\nContext: {}\nCluster: {}",
                entry.label(),
                id.context_name(),
                entry.cluster
            ),
            None => crate::i18n::message(
                "messages.context",
                &[("value0", (id.context_name()).to_string())],
            )
            .to_string(),
        }
    }

    /// Stable cluster colours tie each tab to its row in the sidebar.
    pub(super) fn cluster_color(&self, id: &ClusterId, cx: &App) -> Hsla {
        let index = self
            .contexts
            .as_ref()
            .ok()
            .and_then(|contexts| contexts.entries().iter().position(|entry| &entry.id == id))
            .unwrap_or(0);
        crate::theme::cluster_color(index, cx.theme().is_dark())
    }

    pub(super) fn reveal_source(&mut self, id: &ClusterId, cx: &mut Context<Self>) {
        let source = crate::sources::store(cx)
            .read(cx)
            .catalog
            .source_for(id)
            .map_or_else(|| "unavailable".to_string(), |source| source.id.clone());
        if self.closed_sources.remove(&source) {
            cx.notify();
        }
    }

    fn toggle_source(&mut self, source: String, cx: &mut Context<Self>) {
        if !self.closed_sources.remove(&source) {
            self.closed_sources.insert(source);
        }
        cx.notify();
    }

    /// The cluster tree belongs to the window, not to a tab. The expanded
    /// cluster borrows only its resource navigation from the active view.
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.tabs.get(self.active).map(|tab| tab.cluster.clone());
        let (search, mut resources, searching) = self
            .cluster()
            .map(|cluster| {
                cluster.update(cx, |view, cx| {
                    (
                        Some(view.sidebar_search()),
                        view.sidebar_items(cx),
                        view.sidebar_search_active(),
                    )
                })
            })
            .unwrap_or((None, Vec::new(), false));
        let ids: Vec<ClusterId> = self
            .contexts
            .as_ref()
            .map(|contexts| {
                contexts
                    .entries()
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let catalog = crate::sources::store(cx).read(cx).catalog.clone();
        let multiple_sources = ids
            .iter()
            .map(|id| {
                catalog
                    .source_for(id)
                    .map_or("unavailable", |source| source.id.as_str())
            })
            .collect::<BTreeSet<_>>()
            .len()
            > 1;
        let source_labels = multiple_sources
            && self.preferences.context_display == crate::settings::ContextDisplay::SourceLabels;
        let mut rows = ids
            .into_iter()
            .map(|id| {
                let source_group = catalog
                    .source_for(&id)
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| "unavailable".into());
                let selected = active.as_ref() == Some(&id);
                let color = self.cluster_color(&id, cx);
                let connected = self.connections.read(cx).sessions.contains_key(&id);
                let can_export =
                    catalog.targets.contains_key(&id) && !self.cluster_exports.contains(&id);
                let target = id.clone();
                let menu_target = id.clone();
                let menu_view = cx.entity().downgrade();
                let can_disconnect = connected
                    || self
                        .tabs
                        .iter()
                        .any(|tab| tab.cluster == id && matches!(tab.state, TabState::Connecting));
                let is_eks = self
                    .context_entry(&id)
                    .is_some_and(|entry| entry.eks().is_some());
                let icon = self
                    .preferences
                    .clusters
                    .get(id.as_str())
                    .map(|c| c.icon.clone())
                    .unwrap_or_default();
                let favorite_cluster = self.preferences.favorites.clusters.contains(id.as_str());
                let mut description = self.cluster_description(&id);
                if let Some(source) = catalog.source_for(&id) {
                    description.push_str(&format!("\nSource: {}", source.name));
                    if let Some(context) = source
                        .contexts
                        .iter()
                        .find(|context| context.entry.id == id)
                    {
                        description.push_str(&format!(
                            "\nFile: {}\nAPI Server: {}",
                            context.file.display(),
                            context.server
                        ));
                    }
                } else if let Some(source) = self.source_labels.get(&id) {
                    description.push_str(&format!("\nSource: {source} (unavailable)"));
                }
                let source_name = source_labels.then(|| {
                    catalog
                        .source_for(&id)
                        .map(|source| {
                            if source.id == "system" {
                                "System".into()
                            } else {
                                source.name.clone()
                            }
                        })
                        .or_else(|| self.source_labels.get(&id).cloned())
                        .unwrap_or_else(|| "Unavailable".into())
                });
                let tooltip_id = SharedString::from(format!("cluster-info-{id}"));
                let file_label = catalog.source_for(&id).and_then(|source| {
                    source
                        .contexts
                        .iter()
                        .find(|context| context.entry.id == id)
                        .and_then(|context| {
                            context
                                .file
                                .strip_prefix(std::path::Path::new(&source.location))
                                .ok()
                        })
                        .filter(|file| !file.as_os_str().is_empty())
                        .map(|file| file.display().to_string())
                });
                let row = SidebarMenuItem::new(self.base_cluster_name(&id).to_string())
                    .accessibility_label(self.cluster_display_name(&id))
                    .label_style(div().truncate().style().clone())
                    .when(source_labels && file_label.is_some(), |row| {
                        row.min_h(px(44.))
                    })
                    .icon(crate::settings::icon(&icon).text_color(color))
                    .active(selected)
                    .click_to_open(true)
                    .default_open(selected)
                    .children(if selected {
                        std::mem::take(&mut resources)
                    } else {
                        Vec::new()
                    })
                    .suffix(move |_, cx| {
                        let description = description.clone();
                        h_flex()
                            .id(tooltip_id.clone())
                            .gap_2()
                            .text_color(cx.theme().muted_foreground)
                            .when_some(source_name.clone(), |row, source| {
                                row.child(
                                    v_flex()
                                        .id(format!("context-source-label-{id}"))
                                        .test_support()
                                        .max_w(px(80.))
                                        .min_w_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(cx.theme().muted)
                                        .text_xs()
                                        .child(div().truncate().child(source))
                                        .when_some(file_label.clone(), |label, file| {
                                            label.child(div().truncate().child(file))
                                        }),
                                )
                            })
                            .when(!source_labels, |row| {
                                row.when_some(file_label.clone(), |row, file| {
                                    row.child(div().text_xs().max_w(px(90.)).truncate().child(file))
                                })
                            })
                            .when(is_eks && !source_labels, |row| {
                                row.child(div().text_xs().child("EKS"))
                            })
                            .child(if connected {
                                div()
                                    .size(px(7.))
                                    .rounded_full()
                                    .bg(cx.theme().tone(Tone::Healthy))
                                    .into_any_element()
                            } else {
                                div().child("›").into_any_element()
                            })
                            .tooltip(move |window, cx| {
                                Tooltip::new(description.clone()).build(window, cx)
                            })
                    })
                    .context_menu(move |menu, _, _| {
                        let favorite_id = menu_target.clone();
                        let target = menu_target.clone();
                        let view = menu_view.clone();
                        let reconnect_target = menu_target.clone();
                        let reconnect_view = menu_view.clone();
                        let settings_target = menu_target.clone();
                        let terminal_target = menu_target.clone();
                        let terminal_view = menu_view.clone();
                        let export_target = menu_target.clone();
                        let export_view = menu_view.clone();
                        let permissions_target = menu_target.clone();
                        let permissions_connections = menu_view.clone();
                        menu.item(
                            PopupMenuItem::new(crate::i18n::text(if favorite_cluster {
                                "Remove favorite"
                            } else {
                                "Add to favorites"
                            }))
                            .on_click(move |_, _, cx| {
                                if let Err(error) =
                                    crate::global_search::toggle_cluster(&favorite_id, cx)
                                {
                                    tracing::error!(%error,"could not save cluster favorite");
                                }
                            }),
                        )
                        .when(crate::terminal::LOCAL_ENABLED, |menu| {
                            menu.item(
                                PopupMenuItem::new(crate::i18n::text("New local terminal"))
                                    .icon(gpui_kit::assets::IconName::Terminal)
                                    .disabled(!connected)
                                    .on_click(move |_, window, cx| {
                                        let _ = terminal_view.update(cx, |app, cx| {
                                            app.open_terminal(
                                                terminal_target.clone(),
                                                None,
                                                app.layout.focused,
                                                true,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                        })
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Cluster settings…")).on_click(
                                move |_, _, cx| {
                                    crate::preferences::cluster(settings_target.clone(), cx)
                                },
                            ),
                        )
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Export cluster…"))
                                .icon(gpui_kit::assets::IconName::Download)
                                .disabled(!can_export)
                                .on_click(move |_, window, cx| {
                                    let _ = export_view.update(cx, |app, cx| {
                                        app.export_cluster(export_target.clone(), window, cx)
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Permissions…"))
                                .disabled(!connected)
                                .on_click(move |_, _, cx| {
                                    let _ = permissions_connections.update(cx, |app, cx| {
                                        let session = app
                                            .connections
                                            .read(cx)
                                            .sessions
                                            .get(&permissions_target)
                                            .cloned();
                                        if let Some(session) = session {
                                            crate::permissions::open(
                                                session,
                                                beacon_kube::rbac::Subject::Current,
                                                beacon_kube::rbac::Query {
                                                    verb: "list".into(),
                                                    resource: "pods".into(),
                                                    ..Default::default()
                                                },
                                                cx,
                                            );
                                        }
                                    });
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Disconnect"))
                                .disabled(!can_disconnect)
                                .on_click(move |_, window, cx| {
                                    let _ = view
                                        .update(cx, |app, cx| app.disconnect(&target, window, cx));
                                }),
                        )
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Reconnect")).on_click(
                                move |_, window, cx| {
                                    let _ = reconnect_view.update(cx, |app, cx| {
                                        app.reconnect(reconnect_target.clone(), window, cx)
                                    });
                                },
                            ),
                        )
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.go_to(target.clone(), window, cx);
                    }));
                (source_group, row)
            })
            .collect::<Vec<_>>();
        let grouped = multiple_sources
            && self.preferences.context_display == crate::settings::ContextDisplay::SourceGroups;
        let sidebar_id = if searching {
            "cluster-tree-search"
        } else {
            "cluster-tree"
        };
        let search = search.map(|search| {
            div()
                .id("sidebar-filter")
                .test_support()
                .w_full()
                // Sidebar headers start at 0.75rem, the resource toolbar at 0.5rem.
                .mt(rems(-0.25))
                .child(
                    Input::new(&search)
                        .small()
                        .prefix(Icon::new(IconName::Search).small()),
                )
        });
        if !grouped {
            return Sidebar::new(sidebar_id)
                .collapsible(false)
                .w_full()
                .when_some(search, |sidebar, search| sidebar.header(search))
                .child(SidebarMenu::new().children(rows.into_iter().map(|(_, row)| row)))
                .into_any_element();
        }
        let mut groups = Vec::new();
        for source in &catalog.statuses {
            let mut group_rows = Vec::new();
            let mut index = 0;
            while index < rows.len() {
                if rows[index].0 == source.id {
                    group_rows.push(rows.remove(index).1);
                } else {
                    index += 1;
                }
            }
            if !group_rows.is_empty() {
                groups.push(crate::context_sidebar::SourceGroup::new(
                    source.id.clone(),
                    source.name.clone(),
                    if matches!(
                        self.preferences
                            .kubeconfigs
                            .sources
                            .iter()
                            .find(|entry| entry.id == source.id)
                            .map(|entry| &entry.kind),
                        Some(beacon_kube::sources::SourceKind::Directory { .. })
                    ) {
                        gpui_kit::assets::IconName::Folder
                    } else {
                        gpui_kit::assets::IconName::FileKey
                    },
                    self.closed_sources.contains(&source.id),
                    group_rows,
                    cx.listener({
                        let id = source.id.clone();
                        move |view, _, _, cx| {
                            view.toggle_source(id.clone(), cx);
                        }
                    }),
                ));
            }
        }
        if !rows.is_empty() {
            groups.push(crate::context_sidebar::SourceGroup::new(
                "unavailable".into(),
                "Source unavailable".into(),
                gpui_kit::assets::IconName::Unlink,
                self.closed_sources.contains("unavailable"),
                rows.into_iter().map(|(_, row)| row).collect(),
                cx.listener(|view, _, _, cx| view.toggle_source("unavailable".into(), cx)),
            ));
        }

        // Search replaces the section list. Give it separate keyed expansion
        // state, or its "Matches" row could inherit a different category's
        // open state and pass that state back when the query is cleared.
        Sidebar::new(sidebar_id)
            .collapsible(false)
            .w_full()
            .when_some(search, |sidebar, search| sidebar.header(search))
            .children(groups)
            .into_any_element()
    }
}
