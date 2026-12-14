//! Split workspace panes, tab bar rendering, and empty/connection states.
use super::*;

impl BeaconApp {
    pub(super) fn render_workspace(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let root = self.layout.root.clone();
        let content = self.render_node(&root, cx);
        if self.sidebar_collapsed {
            return content;
        }
        h_resizable("sidebar-split")
            .with_state(&self.sidebar_split)
            .child(
                resizable_panel()
                    .size(px(248.))
                    .size_range(px(168.)..px(480.))
                    .child(self.render_sidebar(cx)),
            )
            .child(
                resizable_panel()
                    .size_range(px(280.)..px(10000.))
                    .child(content),
            )
            .into_any_element()
    }

    fn render_node(&mut self, node: &Node, cx: &mut Context<Self>) -> AnyElement {
        match node {
            Node::Pane(pane) => self.render_pane(pane, cx),
            Node::Split {
                id,
                horizontal,
                first,
                second,
            } => {
                let state = self
                    .pane_splits
                    .entry(*id)
                    .or_insert_with(|| cx.new(|_| ResizableState::default()))
                    .clone();
                let first = self.render_node(first, cx);
                let second = self.render_node(second, cx);
                let min = if *horizontal { px(220.) } else { px(140.) };
                let group = if *horizontal {
                    h_resizable(("workspace-split", *id as usize))
                } else {
                    v_resizable(("workspace-split", *id as usize))
                };
                group
                    .with_state(&state)
                    .child(resizable_panel().size_range(min..px(10000.)).child(first))
                    .child(resizable_panel().size_range(min..px(10000.)).child(second))
                    .into_any_element()
            }
        }
    }

    fn render_pane(&self, pane: &Pane, cx: &mut Context<Self>) -> AnyElement {
        let pane_id = pane.id;
        let workspace_id = cx.entity_id();
        let drop = cx
            .global::<WorkspaceWindows>()
            .drop_target
            .filter(|target| target.window == workspace_id && target.pane == pane_id);
        v_flex()
            .id(("workspace-pane", pane_id as usize))
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .capture_any_mouse_down(
                cx.listener(move |app, _, window, cx| app.focus_pane(pane_id, window, cx)),
            )
            .on_prepaint(move |bounds, window, cx| {
                if let Some(entry) = cx.global::<WorkspaceWindows>().windows.get(&workspace_id) {
                    entry.panes.borrow_mut().insert(
                        pane_id,
                        Bounds::new(window.bounds().origin + bounds.origin, bounds.size),
                    );
                }
            })
            .child(self.render_tabs(pane, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.render_body(pane.active, cx)),
            )
            .when_some(drop, |pane, target| {
                pane.child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(cx.theme().primary.opacity(0.16))
                        .border_2()
                        .border_color(cx.theme().primary)
                        .when(target.split == Some(Direction::Left), |overlay| {
                            overlay.right(relative(0.5))
                        })
                        .when(target.split == Some(Direction::Right), |overlay| {
                            overlay.left(relative(0.5))
                        })
                        .when(target.split == Some(Direction::Up), |overlay| {
                            overlay.bottom(relative(0.5))
                        })
                        .when(target.split == Some(Direction::Down), |overlay| {
                            overlay.top(relative(0.5))
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(cx.theme().background)
                                .text_sm()
                                .child(crate::i18n::text(match target.split {
                                    Some(Direction::Left) => "Move to left split",
                                    Some(Direction::Right) => "Move to right split",
                                    Some(Direction::Up) => "Move to upper split",
                                    Some(Direction::Down) => "Move to lower split",
                                    None => "Merge into tab group",
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    pub(super) fn tab_title(&self, tab: &Tab, cx: &App) -> SharedString {
        if let Some(pod) = &tab.files_object {
            return format!(
                "{} · {}",
                crate::i18n::text("Files"),
                pod.metadata.name.as_deref().unwrap_or("Pod")
            )
            .into();
        }
        match &tab.state {
            TabState::Connected(view) => view.read(cx).title(),
            TabState::Files(view) => view.read(cx).title(),
            TabState::Disconnected | TabState::Connecting | TabState::Failed(_) => {
                if tab.initial_mode == Mode::Objects {
                    tab.initial_kind
                        .as_ref()
                        .map(|kind| SharedString::from(kind.resource.kind.clone()))
                        .unwrap_or_else(|| crate::i18n::text("Cluster"))
                } else {
                    crate::i18n::text(tab.initial_mode.label())
                }
            }
        }
    }

    fn render_tabs(&self, pane: &Pane, cx: &mut Context<Self>) -> impl IntoElement {
        let pane_id = pane.id;
        let workspace_id = cx.entity_id();
        let tabs = pane
            .tabs
            .iter()
            .filter_map(|id| self.index_of(*id).map(|index| &self.tabs[index]))
            .map(|tab| {
                let id = tab.id;
                let color = self.cluster_color(&tab.cluster, cx);
                let what = self.tab_title(tab, cx);
                let accessible_name =
                    format!("{what} · {}", self.cluster_display_name(&tab.cluster));
                let tooltip = match &tab.state {
                    TabState::Connecting => {
                        format!("{accessible_name}\n{}", crate::i18n::text("Connecting…"))
                    }
                    TabState::Disconnected => {
                        format!("{accessible_name}\n{}", crate::i18n::text("Disconnected"))
                    }
                    TabState::Failed(_) => {
                        format!("{accessible_name}\n{}", crate::i18n::text("Unavailable"))
                    }
                    _ => accessible_name.clone(),
                };
                let drag = DraggedTab {
                    source: cx.weak_entity(),
                    id,
                    title: accessible_name.clone().into(),
                };
                let menu_view = cx.weak_entity();
                let detached = !self.main_window;
                let item = TabItem::new(("resource-tab", id as usize))
                    .selected(pane.active == Some(id))
                    .accessibility_label(accessible_name)
                    .set_position(
                        pane.tabs.iter().position(|tab| *tab == id).unwrap_or(0) + 1,
                        pane.tabs.len(),
                    )
                    .h(px(28.))
                    .min_w(px(100.))
                    .flex_shrink_0()
                    .px_2()
                    .gap_2()
                    .text_sm()
                    .cursor_pointer()
                    .border_r_1()
                    .border_color(cx.theme().border)
                    .bg(if pane.active == Some(id) {
                        cx.theme().tab_active
                    } else {
                        cx.theme().tab_bar
                    })
                    .hover(|tab| tab.bg(cx.theme().tab_active))
                    .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(color))
                    .child(
                        div()
                            .id(("resource-tab-title", id as usize))
                            .test_support()
                            .whitespace_nowrap()
                            .flex_shrink_0()
                            .child(what),
                    )
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .on_prepaint(move |bounds, window, cx| {
                        if let Some(entry) =
                            cx.global::<WorkspaceWindows>().windows.get(&workspace_id)
                        {
                            entry.tabs.borrow_mut().insert(
                                id,
                                Bounds::new(window.bounds().origin + bounds.origin, bounds.size),
                            );
                        }
                    })
                    .on_drag(drag, |drag, _, _, cx| {
                        cx.global_mut::<WorkspaceWindows>().drag = Some(drag.clone());
                        cx.new(|_| DragLabel(drag.title.clone()))
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(index) = view.index_of(id) {
                            view.activate(index, window, cx);
                        }
                        view.focus.focus(window, cx);
                    }))
                    .child(
                        Button::new(SharedString::from(format!("close-tab-{id}")))
                            .xsmall()
                            .ghost()
                            .flex_shrink_0()
                            .label("×")
                            .tooltip(crate::i18n::text("Close tab"))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if let Some(index) = view.index_of(id) {
                                    view.close(index, window, cx);
                                }
                            })),
                    );
                div()
                    .id(("tab-menu", id as usize))
                    .flex_shrink_0()
                    .child(item)
                    .context_menu(move |menu, _, _| {
                        let duplicate = menu_view.clone();
                        let right = menu_view.clone();
                        let down = menu_view.clone();
                        let detach = menu_view.clone();
                        let merge = menu_view.clone();
                        let close = menu_view.clone();
                        menu.item(
                            PopupMenuItem::new(crate::i18n::text("Duplicate tab"))
                                .icon(IconName::Copy)
                                .on_click(move |_, window, cx| {
                                    let _ = duplicate.update(cx, |app, cx| {
                                        app.duplicate_tab(id, window, cx);
                                    });
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Split right — side by side"))
                                .on_click(move |_, window, cx| {
                                    let _ = right.update(cx, |app, cx| {
                                        app.split_tab(id, Direction::Right, window, cx)
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Split down — stacked")).on_click(
                                move |_, window, cx| {
                                    let _ = down.update(cx, |app, cx| {
                                        app.split_tab(id, Direction::Down, window, cx)
                                    });
                                },
                            ),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Move to new window")).on_click(
                                move |_, window, cx| {
                                    let _ = detach
                                        .update(cx, |app, cx| app.detach_tab(id, None, window, cx));
                                },
                            ),
                        )
                        .when(detached, |menu| {
                            menu.item(
                                PopupMenuItem::new(crate::i18n::text("Move to main window"))
                                    .on_click(move |_, window, cx| {
                                        let _ = merge.update(cx, |app, cx| {
                                            app.merge_to_main(id, window, cx)
                                        });
                                    }),
                            )
                        })
                        .separator()
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Close tab")).on_click(
                                move |_, window, cx| {
                                    let _ = close.update(cx, |app, cx| {
                                        if let Some(index) = app.index_of(id) {
                                            app.close(index, window, cx);
                                        }
                                    });
                                },
                            ),
                        )
                    })
            });
        let new_tab = Button::new(("new-tab", pane_id as usize))
            .xsmall()
            .ghost()
            .icon(IconName::Plus)
            .size(px(28.))
            .flex_shrink_0()
            .tooltip(crate::i18n::text("Open another tab in this pane"))
            .on_click(cx.listener(move |view, _, window, cx| {
                view.focus_pane(pane_id, window, cx);
                view.new_tab(window, cx);
            }));
        let choices: Vec<_> = pane
            .tabs
            .iter()
            .filter_map(|id| {
                self.index_of(*id)
                    .map(|index| (*id, self.tab_title(&self.tabs[index], cx)))
            })
            .collect();
        let menu_view = cx.weak_entity();
        h_flex()
            .h(px(if crate::scroll::DESKTOP_SCROLLBARS {
                44.
            } else {
                28.
            }))
            .items_start()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .bg(cx.theme().tab_bar)
            .child(
                Tabs::new(("cluster-tabs", pane_id as usize))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scrolls[&pane_id])
                    .when(crate::scroll::DESKTOP_SCROLLBARS, |tabs| {
                        tabs.pb_4().child(
                            gpui_kit::component::scroll::Scrollbar::horizontal(
                                &self.tab_scrolls[&pane_id],
                            )
                            .mode(gpui_kit::component::scroll::ScrollbarMode::Always),
                        )
                    })
                    .children(tabs),
            )
            .child(new_tab)
            .child(
                Button::new(("tab-list", pane_id as usize))
                    .xsmall()
                    .ghost()
                    .icon(IconName::ChevronDown)
                    .size(px(28.))
                    .flex_shrink_0()
                    .tooltip(crate::i18n::text("Tabs in this pane"))
                    .dropdown_menu(move |menu, _, _| {
                        choices.iter().fold(menu, |menu, (id, title)| {
                            let id = *id;
                            let app = menu_view.clone();
                            menu.item(PopupMenuItem::new(title.clone()).on_click(
                                move |_, window, cx| {
                                    let _ = app.update(cx, |app, cx| {
                                        if let Some(index) = app.index_of(id) {
                                            app.activate(index, window, cx);
                                            app.focus.focus(window, cx);
                                        }
                                    });
                                },
                            ))
                        })
                    }),
            )
    }

    fn connection_button(&self, tab: &Tab, cx: &mut Context<Self>) -> Option<Button> {
        let label = |key| {
            crate::i18n::message(key, &[("cluster", self.cluster_display_name(&tab.cluster))])
        };
        let button = match tab.state {
            TabState::Disconnected => {
                let tab_id = tab.id;
                Button::new("reconnect-cluster-connection")
                    .icon(IconName::RefreshCw)
                    .label(label("common.reconnect_cluster"))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(index) = view.index_of(tab_id)
                            && matches!(view.tabs[index].state, TabState::Disconnected)
                        {
                            let cluster = view.tabs[index].cluster.clone();
                            view.resume_connection(&cluster, cx);
                            view.sync_connection(&cluster, window, cx);
                        }
                    }))
            }
            TabState::Connecting => {
                let cluster = tab.cluster.clone();
                let attempt = self.connections.read(cx).pending_attempt(&cluster);
                let label = label("status.connecting_cluster");
                let action = crate::i18n::text("Cancel connection");
                Button::new("cancel-cluster-connection")
                    .accessibility_label(format!("{label} · {action}"))
                    .tooltip(action)
                    .child(Spinner::new().small())
                    .child(div().min_w_0().truncate().child(label))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(attempt) = attempt {
                            view.confirm_cancel_connection(&cluster, attempt, window, cx);
                        }
                    }))
            }
            _ => return None,
        };
        Some(button.outline().max_w_full())
    }

    fn render_body(&self, tab: Option<u64>, cx: &mut Context<Self>) -> AnyElement {
        let index = tab.and_then(|id| self.index_of(id));
        if let Some(view) = index.and_then(|index| self.view(index)) {
            return view.into_any_element();
        }
        if let Some(TabState::Files(files)) = index
            .and_then(|index| self.tabs.get(index))
            .map(|tab| &tab.state)
        {
            return files.clone().into_any_element();
        }
        let current = index.and_then(|index| self.tabs.get(index));
        let body = v_flex().size_full().items_center().justify_center().p_8();
        if let Some(button) = current.and_then(|tab| self.connection_button(tab, cx)) {
            return body.child(button).into_any_element();
        }
        let state = current.map(|tab| (&tab.cluster, &tab.state));
        let (tone, headline, detail) = match (state, &self.contexts) {
            (Some((id, TabState::Failed(diagnosis))), _) => (
                Tone::Critical,
                crate::i18n::message("status.connect_cluster_failed", &[("cluster", self.cluster_display_name(id))]).to_string(),
                diagnosis.clone(),
            ),
            (_, Err(error)) => (
                Tone::Critical,
                "Could not read kubeconfig".to_string(),
                error.clone(),
            ),
            (_, Ok(contexts)) if contexts.is_empty() && crate::sources::store(cx).read(cx).loaded.is_none() => (
                Tone::Progressing,
                "Loading kubeconfig sources".into(),
                "Reading local configuration. No cluster connection is started automatically.".into(),
            ),
            (_, Ok(contexts)) if contexts.is_empty() => (
                Tone::Warning,
                "Kubeconfig has no contexts".to_string(),
                "Add a kubeconfig file, folder, or pasted YAML in Kubeconfig sources.".to_string(),
            ),
            _ => (
                Tone::Unknown,
                if self.connections.read(cx).sessions.is_empty() { "No cluster selected" } else { "No tab open" }.to_string(),
                "Select a cluster in the sidebar, or use the cluster picker in the command palette.".to_string(),
            ),
        };

        body.gap_3()
            .child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .bg(cx.theme().tone_surface(tone))
                    .text_color(cx.theme().tone(tone))
                    .text_sm()
                    .when(tone == Tone::Progressing, |this| {
                        this.child(Spinner::new().small().color(cx.theme().tone(tone)))
                    })
                    .child(copyable_text(
                        "connection-headline",
                        crate::i18n::text(headline),
                    )),
            )
            .child(
                div()
                    .max_w(px(640.))
                    .text_sm()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(copyable_text(
                        "connection-detail",
                        if matches!(state, Some((_, TabState::Failed(_)))) || self.contexts.is_err()
                        {
                            detail.into()
                        } else {
                            crate::i18n::text(detail)
                        },
                    )),
            )
            .when_some(
                tab.filter(|_| matches!(state, Some((_, TabState::Failed(_))))),
                |body, tab_id| {
                    body.child(
                        Button::new("retry-cluster-connection")
                            .outline()
                            .small()
                            .label(crate::i18n::text("Retry connection"))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if let Some(index) = view.index_of(tab_id)
                                    && matches!(view.tabs[index].state, TabState::Failed(_))
                                {
                                    view.connect(index, window, cx);
                                }
                            })),
                    )
                },
            )
            .into_any_element()
    }
}
