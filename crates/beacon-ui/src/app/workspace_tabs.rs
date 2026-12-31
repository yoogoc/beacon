//! Split workspace panes, tab bar rendering, and empty/connection states.
use super::*;
use crate::window_state::WORKSPACE_BAR_HEIGHT;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};

const SIDEBAR_WIDTH: Pixels = px(248.);
const SIDEBAR_RANGE: std::ops::Range<Pixels> = px(168.)..px(480.);
const CONTENT_MIN_WIDTH: Pixels = px(280.);
const TAB_HEIGHT: Pixels = px(32.);

impl BeaconApp {
    fn render_title_bar(
        &self,
        panes: &[&Pane],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Own the leading inset so the divider lines up with the resizable
        // sidebar, including the space reserved for AppKit's traffic lights.
        let mac = cfg!(target_os = "macos");
        let inset = if mac && !window.is_fullscreen() {
            px(88.)
        } else {
            px(10.)
        };
        let width = if self.sidebar_collapsed {
            if mac { inset + px(110.) } else { px(152.) }
        } else {
            // ResizableState reports the preferred width before flex applies
            // the content minimum when a detached window shrinks.
            self.sidebar_split
                .read(cx)
                .sizes()
                .first()
                .copied()
                .unwrap_or(SIDEBAR_WIDTH)
                .min(window.viewport_size().width - CONTENT_MIN_WIDTH)
                .clamp(SIDEBAR_RANGE.start, SIDEBAR_RANGE.end)
        };
        let toggle = crate::i18n::text(if self.sidebar_collapsed {
            "Expand sidebar"
        } else {
            "Collapse sidebar"
        });
        let leading = h_flex()
            .id("workspace-title")
            .test_support()
            .h_full()
            .w(width)
            .flex_shrink_0()
            .pl(inset)
            .pr(px(10.))
            .gap_2()
            .border_r_1()
            .border_color(cx.theme().title_bar_border)
            .when(!mac, |row| row.child(application_menu()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(width >= inset + px(106.), |title| title.child("Beacon")),
            )
            .child(
                Button::new("toggle-sidebar")
                    .occlude()
                    .ghost()
                    .small()
                    .icon(IconName::PanelLeft)
                    .accessibility_label(toggle.clone())
                    .tooltip(toggle)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.sidebar_collapsed = !app.sidebar_collapsed;
                        cx.notify();
                    })),
            );
        // Use the pane widths after flex layout, including any nested splits.
        // With the sidebar hidden the caption still occupies part of the first pane.
        let widths: Option<Vec<_>> = {
            let bounds = cx.global::<WorkspaceWindows>().windows[&cx.entity_id()]
                .panes
                .borrow();
            panes
                .iter()
                .map(|pane| bounds.get(&pane.id).map(|b| b.size.width))
                .collect()
        };
        let strips = panes
            .iter()
            .enumerate()
            .map(|(index, pane)| {
                let inset = if self.sidebar_collapsed && index == 0 {
                    width
                } else {
                    px(0.)
                };
                h_flex()
                    .h_full()
                    .flex_1()
                    .min_w(px(96.))
                    .overflow_hidden()
                    .when(index + 1 < panes.len(), |strip| {
                        strip
                            .border_r_1()
                            .border_color(cx.theme().title_bar_border)
                            .when_some(widths.as_ref(), |strip, widths| {
                                strip
                                    .flex_grow_0()
                                    .flex_basis((widths[index] - inset).max(px(96.)))
                            })
                    })
                    .child(self.render_tabs(pane, cx))
            })
            .collect::<Vec<_>>();
        TitleBar::new()
            .h(WORKSPACE_BAR_HEIGHT)
            .pl_0()
            .bg(cx.theme().workspace_bar())
            .on_close_window(
                cx.listener(|view, _, window, cx| view.request_close_window(window, cx)),
            )
            .child(
                // TitleBar allocates the space left by the system buttons.
                // Long tab names must never widen its caption hitbox.
                h_flex()
                    .absolute()
                    .inset_0()
                    .size_full()
                    .justify_between()
                    .child(leading)
                    .children(strips)
                    .when(cfg!(windows), |row| {
                        row.child(
                            div()
                                .h(px(24.))
                                .w(px(1.))
                                .flex_shrink_0()
                                .bg(cx.theme().border),
                        )
                    }),
            )
    }

    pub(super) fn render_workspace(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let root = self.layout.root.clone();
        let mut title_panes = Vec::new();
        let content = self.render_node(&root, Some(&mut title_panes), cx);
        let content = if self.sidebar_collapsed {
            content
        } else {
            h_resizable("sidebar-split")
                .with_state(&self.sidebar_split)
                .child(
                    resizable_panel()
                        .size(SIDEBAR_WIDTH)
                        .size_range(SIDEBAR_RANGE)
                        .child(self.render_sidebar(cx)),
                )
                .child(
                    resizable_panel()
                        .size_range(CONTENT_MIN_WIDTH..px(10000.))
                        .child(content),
                )
                .into_any_element()
        };
        v_flex()
            .size_full()
            .child(self.render_title_bar(&title_panes, window, cx))
            .child(div().flex_1().min_h_0().overflow_hidden().child(content))
            .child(self.render_status_bar(cx))
    }

    fn render_node<'a>(
        &mut self,
        node: &'a Node,
        mut title_panes: Option<&mut Vec<&'a Pane>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            Node::Pane(pane) => {
                let in_title = title_panes.is_some();
                if let Some(panes) = title_panes {
                    panes.push(pane);
                }
                self.render_pane(pane, in_title, cx)
            }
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
                let terminal_height = match (&**first, &**second) {
                    (Node::Pane(above), Node::Pane(below)) if !horizontal => self
                        .terminal_panes
                        .get(&above.id)
                        .filter(|(dest, _)| *dest == below.id)
                        .map(|(_, height)| *height),
                    _ => None,
                };
                // Only children touching the window's top edge share its title bar.
                let first = self.render_node(first, title_panes.as_deref_mut(), cx);
                let second =
                    self.render_node(second, if *horizontal { title_panes } else { None }, cx);
                let min = if *horizontal { px(220.) } else { px(140.) };
                let group = if *horizontal {
                    h_resizable(("workspace-split", *id as usize))
                } else {
                    v_resizable(("workspace-split", *id as usize))
                };
                group
                    .with_state(&state)
                    .child(resizable_panel().size_range(min..px(10000.)).child(first))
                    .child(
                        resizable_panel()
                            .when_some(terminal_height, |panel, height| panel.size(height))
                            .size_range(min..px(10000.))
                            .child(second),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_pane(&self, pane: &Pane, in_title: bool, cx: &mut Context<Self>) -> AnyElement {
        let pane_id = pane.id;
        let workspace_id = cx.entity_id();
        let drop = cx
            .global::<WorkspaceWindows>()
            .drop_target
            .filter(|target| target.window == workspace_id && target.pane == pane_id);
        v_flex()
            .id(("workspace-pane", pane_id as usize))
            .test_support()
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
                    let previous = entry.panes.borrow_mut().insert(
                        pane_id,
                        Bounds::new(window.bounds().origin + bounds.origin, bounds.size),
                    );
                    if in_title && previous.is_none_or(|p| p.size.width != bounds.size.width) {
                        cx.notify(workspace_id);
                    }
                }
            })
            .when(!in_title, |body| {
                body.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_shrink_0()
                        .h(WORKSPACE_BAR_HEIGHT)
                        .bg(cx.theme().workspace_bar())
                        .border_b_1()
                        .border_color(cx.theme().title_bar_border)
                        .child(self.render_tabs(pane, cx)),
                )
            })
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
        let cluster = self.base_cluster_name(&tab.cluster);
        let destination = if let Some(pod) = &tab.files_object {
            Some(SharedString::from(format!(
                "{} · {}",
                crate::i18n::text("Files"),
                pod.metadata.name.as_deref().unwrap_or("Pod")
            )))
        } else {
            match &tab.state {
                TabState::Connected(view) => {
                    let view = view.read(cx);
                    (!view.is_idle()).then(|| view.title())
                }
                TabState::Files(view) => Some(view.read(cx).title()),
                TabState::Local(_) => Some(crate::i18n::text("Local terminal")),
                TabState::Disconnected | TabState::Connecting | TabState::Failed(_) => {
                    if tab.initial_mode == Mode::Objects {
                        tab.initial_kind
                            .as_ref()
                            .map(|kind| SharedString::from(kind.resource.kind.clone()))
                    } else {
                        Some(crate::i18n::text(tab.initial_mode.label()))
                    }
                }
            }
        };
        match destination {
            Some(page) => format!("{cluster} / {page}").into(),
            None => cluster.to_owned().into(),
        }
    }

    fn render_tabs(&self, pane: &Pane, cx: &mut Context<Self>) -> impl IntoElement {
        let pane_id = pane.id;
        let workspace_id = cx.entity_id();
        let mut choices = Vec::with_capacity(pane.tabs.len());
        let tabs = pane
            .tabs
            .iter()
            .filter_map(|id| self.index_of(*id).map(|index| &self.tabs[index]))
            .enumerate()
            .map(|(index, tab)| {
                let id = tab.id;
                let selected = pane.active == Some(id);
                let color = self.cluster_color(&tab.cluster, cx);
                let what = self.tab_title(tab, cx);
                let accessible_name = match self.source_labels.get(&tab.cluster) {
                    Some(source) => format!("{what} · {source}"),
                    None => what.to_string(),
                };
                choices.push((id, accessible_name.clone()));
                let tooltip = match &tab.state {
                    TabState::Local(view) => format!("{what}\n{}", view.read(cx).local_label()),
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
                    .selected(selected)
                    .accessibility_label(accessible_name)
                    .set_position(index + 1, pane.tabs.len())
                    .group("workspace-tab")
                    .h(TAB_HEIGHT)
                    .flex_shrink_0()
                    .pl(px(10.))
                    .pr_1()
                    .gap(px(5.))
                    .text_sm()
                    .cursor_pointer()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(transparent_black())
                    .when(selected, |item| {
                        item.bg(cx.theme().tab_active)
                            .text_color(cx.theme().tab_active_foreground)
                            .font_weight(FontWeight::SEMIBOLD)
                            .border_color(cx.theme().border)
                            .shadow_xs()
                    })
                    .when(!selected, |item| {
                        item.text_color(cx.theme().foreground.opacity(0.74))
                            .hover(|tab| {
                                tab.bg(cx.theme().tab_active.opacity(0.6))
                                    .text_color(cx.theme().foreground)
                            })
                    })
                    .child(
                        Icon::new(gpui_kit::assets::IconName::Hexagon)
                            .size(px(17.))
                            .text_color(color),
                    )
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
                        // Offscreen tabs can extend behind another pane.
                        let visible = bounds.intersect(&window.content_mask().bounds);
                        if !visible.is_empty()
                            && let Some(entry) =
                                cx.global::<WorkspaceWindows>().windows.get(&workspace_id)
                        {
                            entry.tabs.borrow_mut().insert(
                                id,
                                Bounds::new(window.bounds().origin + visible.origin, visible.size),
                            );
                        }
                    })
                    .on_drag(drag, |drag, _, _, cx| {
                        cx.global_mut::<WorkspaceWindows>().drag = Some(drag.clone());
                        cx.new(|_| DragLabel(drag.title.clone()))
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        if let Some(index) = view.index_of(id) {
                            view.activate(index, window, cx);
                        }
                        view.focus_tab(window, cx);
                    }))
                    .child(
                        // Keep the space reserved so hovering never moves a tab.
                        div()
                            .flex_shrink_0()
                            .when(!selected, |slot| {
                                slot.invisible()
                                    .group_hover("workspace-tab", |slot| slot.visible())
                            })
                            .child(
                                Button::new(SharedString::from(format!("close-tab-{id}")))
                                    .xsmall()
                                    .ghost()
                                    .size(px(20.))
                                    .icon(gpui_kit::assets::IconName::X)
                                    .accessibility_label(crate::i18n::text("Close tab"))
                                    .tooltip(crate::i18n::text("Close tab"))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        if let Some(index) = view.index_of(id) {
                                            view.close(index, window, cx);
                                        }
                                    })),
                            ),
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
            })
            .collect::<Vec<_>>();
        let terminal = pane
            .active
            .and_then(|id| self.index_of(id))
            .and_then(|index| {
                let tab = &self.tabs[index];
                let TabState::Local(terminal) = &tab.state else {
                    return None;
                };
                Some(format!(
                    "{} · {} / {}",
                    crate::i18n::text("New local terminal"),
                    tab.cluster.context_name(),
                    terminal.read(cx).namespace()
                ))
            });
        let label = terminal.as_ref().map_or_else(
            || crate::i18n::text("Open another tab in this pane"),
            |v| SharedString::from(v.clone()),
        );
        let new_tab = Button::new(("new-tab", pane_id as usize))
            .occlude()
            .small()
            .ghost()
            .icon(IconName::Plus)
            .size(TAB_HEIGHT)
            .flex_shrink_0()
            .accessibility_label(label.clone())
            .tooltip(label)
            .on_click(cx.listener(move |view, _, window, cx| {
                view.focus_pane(pane_id, window, cx);
                if terminal.is_some() {
                    view.terminal_from_active(window, cx)
                } else {
                    view.new_tab(window, cx);
                }
            }));
        let menu_view = cx.weak_entity();
        let scroll = &self.tab_scrolls[&pane_id];
        h_flex()
            .h_full()
            .flex_1()
            .min_w_0()
            .px_2()
            .child(
                div()
                    .id(("tab-strip", pane_id as usize))
                    .test_support()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .on_prepaint(move |bounds, window, cx| {
                        if let Some(entry) =
                            cx.global::<WorkspaceWindows>().windows.get(&workspace_id)
                        {
                            entry.tab_bars.borrow_mut().insert(
                                pane_id,
                                Bounds::new(window.bounds().origin + bounds.origin, bounds.size),
                            );
                        }
                    })
                    .child(
                        // Only the occupied strip obscures the native caption.
                        // The scroll handler lives on the occluding element so
                        // wheel input over a tab still scrolls the whole list.
                        Tabs::new(("cluster-tabs", pane_id as usize))
                            .occlude()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .h_full()
                            .min_w_0()
                            .max_w_full()
                            .overflow_x_scroll()
                            .track_scroll(scroll)
                            .children(tabs),
                    )
                    .when(crate::scroll::DESKTOP_SCROLLBARS, |strip| {
                        strip.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .w_full()
                                .h(px(6.))
                                .occlude()
                                .child(
                                    Scrollbar::horizontal(scroll)
                                        .mode(ScrollbarMode::Always)
                                        .styles(|style| {
                                            style
                                                .track(|t| t.width(px(6.)))
                                                .thumb(|t| t.width(px(4.)).inset(px(1.)))
                                        }),
                                ),
                        )
                    }),
            )
            .child(new_tab)
            .child(
                div().occlude().flex_shrink_0().child(
                    Button::new(("tab-list", pane_id as usize))
                        .small()
                        .ghost()
                        .icon(IconName::ChevronDown)
                        .size(TAB_HEIGHT)
                        .flex_shrink_0()
                        .accessibility_label(crate::i18n::text("Tabs in this pane"))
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
                                                app.focus_tab(window, cx);
                                            }
                                        });
                                    },
                                ))
                            })
                        }),
                ),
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
        if let Some(TabState::Local(terminal)) = index.map(|i| &self.tabs[i].state) {
            return terminal.clone().into_any_element();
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
