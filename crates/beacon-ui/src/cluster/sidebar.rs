//! Cluster resource tree and Cluster tools sidebar entries.
use super::*;

impl ClusterView {
    pub(crate) fn sidebar_search(&self) -> Entity<InputState> {
        self.sidebar_search.clone()
    }

    pub(crate) fn sidebar_search_active(&self) -> bool {
        !self.sidebar_query.is_empty()
    }

    /// Resource navigation for the expanded cluster in the app's sidebar.
    /// A normal selection activates the existing tab for a kind or opens one;
    /// the context menu always asks the window to open a separate tab.
    pub(crate) fn sidebar_items(&mut self, cx: &mut Context<Self>) -> Vec<SidebarMenuItem> {
        let current = self
            .kind
            .as_ref()
            .filter(|_| self.mode == Mode::Objects)
            .map(|kind| kind.gvk());

        // A query replaces the sections with a flat ranked list: with a hundred
        // kinds, the answer to "where is it" should not be "in one of seven
        // collapsed groups".
        let sections: Vec<(SharedString, Vec<Entry>, bool, bool, Icon)> =
            if self.sidebar_query.is_empty() {
                self.catalog
                    .sections()
                    .iter()
                    .map(|(section, entries)| {
                        let open = section.starts_open()
                            || entries
                                .iter()
                                .any(|entry| current.as_ref() == Some(&entry.kind.gvk()));
                        (
                            section.label(),
                            entries.clone(),
                            open,
                            section.is_custom_group(),
                            crate::icons::section(section),
                        )
                    })
                    .collect()
            } else {
                let matches = self.catalog.search(&self.sidebar_query, &mut self.matcher);
                vec![(
                    SharedString::from("Matches"),
                    matches,
                    true,
                    false,
                    Icon::new(IconName::Search),
                )]
            };

        let (cluster_sections, custom_sections): (Vec<_>, Vec<_>) = sections
            .into_iter()
            .partition(|(_, _, _, custom, _)| !custom);

        let mode = self.mode;
        let tools = [Mode::Diagnostics, Mode::Releases, Mode::Forwards].map(|item| {
            SidebarMenuItem::new(crate::i18n::text(item.label()))
                .icon(match item {
                    Mode::Diagnostics => Icon::new(gpui_kit::assets::IconName::Activity),
                    Mode::Releases => Icon::new(IconName::Inbox),
                    _ => Icon::new(IconName::Network),
                })
                .active(mode == item)
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.show_mode(item, window, cx);
                }))
        });

        let menu = |sections: Vec<(SharedString, Vec<Entry>, bool, bool, Icon)>| {
            sections
                .into_iter()
                .map(|(label, entries, open, _, icon)| {
                    let controller_open = entries.iter().any(|entry| {
                        beacon_kube::argo::is_controller(
                            &entry.kind.resource.group,
                            &entry.kind.resource.kind,
                        ) && current.as_ref() == Some(&entry.kind.gvk())
                    });
                    let (controllers, entries): (Vec<_>, Vec<_>) =
                        entries.into_iter().partition(|entry| {
                            label.as_ref() == "Argo Workflows"
                                && beacon_kube::argo::is_controller(
                                    &entry.kind.resource.group,
                                    &entry.kind.resource.kind,
                                )
                        });
                    let item = |entry: Entry| {
                        let selected = current.as_ref() == Some(&entry.kind.gvk());
                        let kind = entry.kind.clone();
                        let menu_kind = kind.clone();
                        let menu_view = cx.entity().downgrade();
                        SidebarMenuItem::new(entry.label)
                            .active(selected)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.select_resource(kind.clone(), cx);
                            }))
                            .context_menu(move |menu, _, _| {
                                let view = menu_view.clone();
                                let kind = menu_kind.clone();
                                menu.item(
                                    PopupMenuItem::new(crate::i18n::text("Open in new tab"))
                                        .on_click(move |_, _, cx| {
                                            let _ = view.update(cx, |view, cx| {
                                                view.open_resource(kind.clone(), cx);
                                            });
                                        }),
                                )
                            })
                    };
                    let mut children: Vec<_> = entries.into_iter().map(item).collect();
                    if !controllers.is_empty() {
                        children.push(
                            SidebarMenuItem::new(crate::i18n::text("Controller resources"))
                                .icon(crate::icons::tools())
                                .click_to_toggle(true)
                                .default_open(controller_open)
                                .children(controllers.into_iter().map(item)),
                        );
                    }
                    SidebarMenuItem::new(label)
                        .icon(icon)
                        .click_to_toggle(true)
                        .default_open(open)
                        .children(children)
                })
                .collect::<Vec<_>>()
        };

        let custom_open = custom_sections.iter().any(|(_, entries, _, _, _)| {
            entries
                .iter()
                .any(|entry| current.as_ref() == Some(&entry.kind.gvk()))
        });

        // Keep the common sections directly under the cluster, as in a tree.
        // Only extensions get an extra heading, so the distinction is visible
        // without making Workloads and Config three levels deep.
        let overview_menu_view = cx.entity().downgrade();
        let mut items = vec![
            SidebarMenuItem::new(crate::i18n::text("Overview"))
                .icon(Icon::new(IconName::LayoutDashboard))
                .active(self.mode == Mode::Overview)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(OverviewRequested { new_tab: false })))
                .context_menu(move |menu, _, _| {
                    let view = overview_menu_view.clone();
                    menu.item(
                        PopupMenuItem::new(crate::i18n::text("Open in new tab")).on_click(
                            move |_, _, cx| {
                                let _ = view.update(cx, |_, cx| {
                                    cx.emit(OverviewRequested { new_tab: true })
                                });
                            },
                        ),
                    )
                }),
        ];
        items.extend(menu(cluster_sections));
        if !custom_sections.is_empty() {
            items.push(
                SidebarMenuItem::new(crate::i18n::text("Custom resources"))
                    .icon(crate::icons::custom())
                    .click_to_toggle(true)
                    .default_open(custom_open)
                    .children(menu(custom_sections)),
            );
        }
        items.push(
            SidebarMenuItem::new(crate::i18n::text("Cluster tools"))
                .icon(crate::icons::tools())
                .click_to_toggle(true)
                .default_open(matches!(
                    mode,
                    Mode::Diagnostics | Mode::Releases | Mode::Forwards
                ))
                .children(tools),
        );
        items
    }
}
