//! Tab, window, and application close guards plus update-blocker checks.
use super::*;

/// Menu and global shortcut requests also confirm in the main workspace,
/// even when a separate settings or logs window currently holds focus.
pub(super) fn request_app_quit(cx: &mut App) {
    let target = cx
        .global::<WorkspaceWindows>()
        .windows
        .values()
        .find(|entry| entry.main)
        .map(|entry| (entry.handle, entry.view.clone()));
    if let Some((handle, view)) = target {
        let _ = handle.update(cx, |_, window, cx| {
            window.activate_window();
            let _ = view.update(cx, |view, cx| view.request_quit(window, cx));
        });
    }
}

pub(crate) struct UpdateBlockers {
    pub edits: Vec<String>,
    pub shells: usize,
    pub forwards: usize,
}
pub(crate) fn update_blockers(cx: &App) -> UpdateBlockers {
    let mut blockers = UpdateBlockers {
        edits: crate::helm_details::pending(cx),
        shells: 0,
        forwards: 0,
    };
    for entry in cx.global::<WorkspaceWindows>().windows.values() {
        if let Some(app) = entry.view.upgrade() {
            for tab in &app.read(cx).tabs {
                if let TabState::Connected(view) = &tab.state {
                    blockers.edits.extend(view.read(cx).pending_edits(cx));
                    blockers.shells += usize::from(view.read(cx).has_active_shell(cx));
                } else if let TabState::Local(view) = &tab.state {
                    blockers.shells += usize::from(view.read(cx).is_active());
                } else if let TabState::Files(view) = &tab.state {
                    blockers.edits.extend(view.read(cx).pending(cx));
                }
            }
        }
    }
    blockers.forwards = cx
        .global::<SharedConnections>()
        .0
        .read(cx)
        .sessions
        .values()
        .map(|s| s.forwards().len())
        .sum();
    blockers
}
pub(crate) fn return_to_editors(cx: &mut App) {
    let target = cx.global::<WorkspaceWindows>().windows.values().find_map(|entry| {
        let app = entry.view.upgrade()?;
        let index = app.read(cx).tabs.iter().position(|tab| {
            matches!(&tab.state, TabState::Connected(view) if !view.read(cx).pending_edits(cx).is_empty()) || matches!(&tab.state, TabState::Files(view) if view.read(cx).pending(cx).is_some())
        })?;
        Some((entry.handle, app, index))
    });
    if let Some((handle, app, index)) = target {
        let _ = handle.update(cx, |_, window, cx| {
            window.activate_window();
            app.update(cx, |app, cx| {
                app.activate(index, window, cx);
                if let Some(view) = app.view(index) {
                    view.update(cx, |view, cx| view.focus_pending_edits(window, cx));
                } else if let TabState::Files(view) = &app.tabs[index].state {
                    view.update(cx, |view, cx| view.focus_editor(window, cx));
                }
            });
        });
    }
}

impl BeaconApp {
    fn local_sessions(
        &self,
        cluster: Option<&ClusterId>,
        all_windows: bool,
        cx: &Context<Self>,
    ) -> Vec<(u64, String)> {
        let mut sessions = Vec::new();
        let mut collect = |app: &Self| {
            for tab in &app.tabs {
                if cluster.is_none_or(|id| *id == tab.cluster)
                    && let TabState::Local(term) = &tab.state
                    && term.read(cx).is_active()
                {
                    sessions.push((tab.id, term.read(cx).local_label()));
                }
            }
        };
        collect(self);
        if all_windows {
            for entry in cx.global::<WorkspaceWindows>().windows.values() {
                if entry.view.entity_id() != cx.entity_id()
                    && let Some(view) = entry.view.upgrade()
                {
                    collect(view.read(cx));
                }
            }
        }
        sessions.sort_by_key(|(id, _)| *id);
        sessions
    }

    fn with_sessions(text: &str, sessions: &[(u64, String)]) -> String {
        let mut detail = text.to_owned();
        if !sessions.is_empty() {
            detail.push_str("\n\n");
            detail.push_str(&crate::i18n::text("These local terminals will stop."));
            for (_, label) in sessions {
                detail.push_str("\n• ");
                detail.push_str(label);
            }
        }
        detail
    }

    pub(super) fn request_connection_change(
        &mut self,
        cluster: ClusterId,
        reconnect: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sessions = self.local_sessions(Some(&cluster), true, cx);
        if sessions.is_empty() {
            self.change_connection(cluster, reconnect, window, cx);
            return;
        }
        let action = if reconnect { "Reconnect" } else { "Disconnect" };
        let detail = Self::with_sessions(&self.cluster_display_name(&cluster), &sessions);
        let answer = window.prompt(
            PromptLevel::Warning,
            crate::i18n::text(action).as_ref(),
            Some(&detail),
            &[
                PromptButton::cancel(crate::i18n::text("Cancel").as_ref()),
                PromptButton::ok(crate::i18n::text(action).as_ref()),
            ],
            cx,
        );
        let current = self
            .connections
            .read(cx)
            .sessions
            .get(&cluster)
            .map(Arc::downgrade);
        cx.spawn_in(window, async move |this, cx| {
            if matches!(answer.await, Ok(1)) {
                let _ = this.update_in(cx, |app, window, cx| {
                    if !current.and_then(|old| old.upgrade()).is_some_and(|old| {
                        app.connections
                            .read(cx)
                            .sessions
                            .get(&cluster)
                            .is_some_and(|active| Arc::ptr_eq(active, &old))
                    }) {
                        return;
                    }
                    if app
                        .local_sessions(Some(&cluster), true, cx)
                        .iter()
                        .any(|s| !sessions.contains(s))
                    {
                        app.request_connection_change(cluster, reconnect, window, cx);
                    } else {
                        app.change_connection(cluster, reconnect, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn tab_close_warning(&self, tab: &Tab, cx: &App) -> Option<(&'static str, &'static str)> {
        match &tab.state {
            TabState::Local(term) if term.read(cx).is_active() => {
                Some(("Close local terminal?", "The running program will stop."))
            }
            TabState::Files(files) if files.read(cx).pending(cx).is_some() => Some((
                "Close Files?",
                "Unsaved edits will be discarded and the active file operation will be cancelled.",
            )),
            TabState::Connected(view)
                if !view.read(cx).pending_edits(cx).is_empty()
                    || view.read(cx).has_active_shell(cx) =>
            {
                Some((
                    "Close tab?",
                    "Unsaved edits will be discarded and active shells in this tab will stop.",
                ))
            }
            _ => None,
        }
    }

    pub(super) fn request_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.main_window {
            self.request_quit(window, cx);
            return;
        }
        let has_connected_blockers = self.tabs.iter().any(|tab| {
            matches!(&tab.state, TabState::Connected(view) if !view.read(cx).pending_edits(cx).is_empty() || view.read(cx).has_active_shell(cx))
        });
        let has_file_blockers = self.tabs.iter().any(|tab| {
            matches!(&tab.state, TabState::Files(files) if files.read(cx).pending(cx).is_some())
        });
        let sessions = self.local_sessions(None, false, cx);
        if has_connected_blockers || has_file_blockers || !sessions.is_empty() {
            let detail = if has_connected_blockers {
                "Unsaved edits will be discarded and active shells or file operations will stop."
            } else if has_file_blockers {
                "Unsaved file edits will be discarded and active file operations will stop."
            } else {
                "All tabs in this window will close."
            };
            let detail = Self::with_sessions(&crate::i18n::text(detail), &sessions);
            let answer = window.prompt(
                PromptLevel::Warning,
                crate::i18n::text("Close workspace?").as_ref(),
                Some(&detail),
                &[
                    PromptButton::cancel(crate::i18n::text("Cancel").as_ref()),
                    PromptButton::ok(crate::i18n::text("Close").as_ref()),
                ],
                cx,
            );
            cx.spawn_in(window, async move |this, cx| {
                if matches!(answer.await, Ok(1)) {
                    let _ = this.update_in(cx, |app, window, cx| {
                        for tab in &app.tabs {
                            if let TabState::Local(view) = &tab.state {
                                view.update(cx, |view, cx| view.stop_local(cx));
                            }
                            if let TabState::Files(view) = &tab.state {
                                view.update(cx, |view, cx| {
                                    view.close_dialogs(window, cx);
                                    view.stop(cx);
                                });
                            }
                        }
                        window.remove_window();
                    });
                }
            })
            .detach();
        } else {
            window.defer(cx, |window, _| window.remove_window());
        }
    }

    pub(super) fn close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(index)
            && let Some((title, detail)) = self.tab_close_warning(tab, cx)
        {
            let id = tab.id;
            let mut detail = crate::i18n::text(detail).to_string();
            if let TabState::Local(view) = &tab.state {
                detail.push('\n');
                detail.push_str(&view.read(cx).local_label());
            }
            let answer = window.prompt(
                PromptLevel::Warning,
                crate::i18n::text(title).as_ref(),
                Some(&detail),
                &[
                    PromptButton::cancel(crate::i18n::text("Cancel").as_ref()),
                    PromptButton::ok(crate::i18n::text("Close").as_ref()),
                ],
                cx,
            );
            cx.spawn_in(window, async move |this, cx| {
                if matches!(answer.await, Ok(1)) {
                    let _ = this.update_in(cx, |app, window, cx| {
                        if let Some(index) = app.index_of(id)
                            && let TabState::Files(view) = &app.tabs[index].state
                        {
                            view.update(cx, |view, cx| {
                                view.close_dialogs(window, cx);
                                view.stop(cx);
                            });
                        }
                        if let Some(index) = app.index_of(id)
                            && let TabState::Local(view) = &app.tabs[index].state
                        {
                            view.update(cx, |view, cx| view.stop_local(cx));
                        }
                        app.take_tab(id, window, cx);
                        app.close_empty_window(window, cx);
                    });
                }
            })
            .detach();
            return;
        }
        if let Some(id) = self.tabs.get(index).map(|tab| tab.id) {
            if let TabState::Files(view) = &self.tabs[index].state {
                view.update(cx, |view, cx| {
                    view.close_dialogs(window, cx);
                    view.stop(cx);
                });
            }
            self.take_tab(id, window, cx);
            self.close_empty_window(window, cx);
        }
    }

    pub(super) fn close_empty_window(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.main_window && self.tabs.is_empty() {
            window.defer(cx, |window, _| window.remove_window());
        }
    }

    pub(super) fn close_tab_or_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            if self.main_window {
                self.request_quit(window, cx);
            } else {
                self.close_empty_window(window, cx);
            }
        } else {
            self.close(self.active, window, cx);
        }
    }

    /// Keep the window and its sessions alive until an explicit confirmation.
    /// Repeated close requests share the same outstanding prompt.
    fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quit_prompt_open && window.has_active_dialog(cx) {
            return;
        }
        self.quit_prompt_open = true;
        let detail = Self::with_sessions(
            &crate::i18n::text(
                "All Beacon windows will close. Active cluster connections, shells and port forwards will stop. Unsaved edits will be discarded.",
            ),
            &self.local_sessions(None, true, cx),
        );
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let closed = view.clone();
            dialog
                .title(crate::i18n::text("Quit Beacon?"))
                .width(px(440.))
                .button_props(
                    DialogButtonProps::default()
                        .cancel_text(crate::i18n::text("Cancel"))
                        .show_cancel(true)
                        .ok_text(crate::i18n::text("Quit")),
                )
                .on_ok(|_, _, cx| {
                    cx.defer(|cx| {
                        let terminals = cx
                            .global::<WorkspaceWindows>()
                            .windows
                            .values()
                            .filter_map(|w| w.view.upgrade())
                            .flat_map(|app| {
                                app.read(cx)
                                    .tabs
                                    .iter()
                                    .filter_map(|tab| match &tab.state {
                                        TabState::Local(view) => Some(view.clone()),
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .collect::<Vec<_>>();
                        for term in terminals {
                            term.update(cx, |view, cx| view.stop_local(cx));
                        }
                        cx.quit();
                    });
                    true
                })
                .on_close(move |_, _, cx| {
                    let _ = closed.update(cx, |view, cx| {
                        view.quit_prompt_open = false;
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .id("quit-confirmation")
                        .test_support()
                        .text_sm()
                        .child(detail.clone())
                        .max_h(px(320.))
                        .overflow_y_scrollbar(),
                )
        });
        cx.notify();
    }
}
