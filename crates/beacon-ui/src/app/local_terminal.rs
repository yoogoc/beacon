//! A local process is owned by its tab, including when the tab changes windows.
use super::*;

impl BeaconApp {
    pub(super) fn terminal_from_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            window.push_notification(
                crate::i18n::text("Connect to this cluster before opening a local terminal."),
                cx,
            );
            return;
        };
        let namespace = match &tab.state {
            TabState::Local(view) => Some(view.read(cx).namespace().to_owned()),
            TabState::Connected(view) if self.preferences.local_terminal.inherit_namespace => {
                view.read(cx).local_terminal_namespace()
            }
            _ => None,
        };
        self.open_terminal(
            tab.cluster.clone(),
            namespace,
            self.layout.focused,
            !matches!(tab.state, TabState::Local(_)),
            window,
            cx,
        );
    }

    pub(super) fn open_terminal(
        &mut self,
        cluster: ClusterId,
        namespace: Option<String>,
        pane: PaneId,
        prefer_split: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if !crate::terminal::LOCAL_ENABLED {
            return None;
        }
        let Some(session) = self.connections.read(cx).sessions.get(&cluster) else {
            window.push_notification(
                crate::i18n::text("Connect to this cluster before opening a local terminal."),
                cx,
            );
            return None;
        };
        let namespace = namespace.unwrap_or_else(|| session.terminal_namespace().to_owned());
        let view = cx.new(|cx| {
            crate::terminal::TerminalView::local(cluster.clone(), namespace.clone(), window, cx)
        });
        let id = cx.global::<WorkspaceWindows>().next_tab;
        cx.global_mut::<WorkspaceWindows>().next_tab += 1;

        let prefer_split = prefer_split
            && !self.tabs.get(self.active).is_some_and(|tab| {
                matches!(tab.state, TabState::Local(_)) && self.layout.owner(tab.id) == Some(pane)
            });
        let existing = self.terminal_panes.get(&pane).copied();
        let height = cx
            .global::<WorkspaceWindows>()
            .windows
            .get(&cx.entity_id())
            .and_then(|w| w.panes.borrow().get(&pane).map(|b| b.size.height))
            .unwrap_or(window.viewport_size().height);
        if prefer_split
            && existing.is_none()
            && height >= px(400.)
            && self.layout.split(pane, id, Direction::Down)
        {
            self.terminal_panes
                .insert(pane, (self.layout.focused, height * 0.4));
        } else {
            let destination = existing
                .filter(|(target, _)| {
                    prefer_split
                        && self.layout.pane(*target).is_some_and(|p| {
                            p.tabs.iter().any(|t| {
                                self.index_of(*t).is_some_and(|i| {
                                    matches!(self.tabs[i].state, TabState::Local(_))
                                })
                            })
                        })
                })
                .map_or(pane, |(target, _)| target);
            self.layout.insert(id, destination, None);
        }
        self.tabs.push(Tab {
            id,
            cluster,
            namespace: Some(namespace),
            initial_kind: None,
            initial_scope: None,
            initial_mode: Mode::Objects,
            state: TabState::Local(view),
            _navigation: None,
            _resource_requests: None,
            _files_requests: None,
            _overview_requests: None,
            files_object: None,
        });
        self.activate(self.tabs.len() - 1, window, cx);
        Some(id)
    }

    pub(super) fn focus_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Tab {
            state: TabState::Local(view),
            ..
        }) = self.tabs.get(self.active)
        {
            view.focus_handle(cx).focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }
}

#[cfg(all(unix, test, feature = "ui-tests", not(feature = "app-store")))]
mod tests {
    use super::*;
    use crate::feature_test_support::{self as support, OpenTestWindow as _};
    use gpui_kit::test::TestWindowExt as _;
    fn terminal(app: &BeaconApp, index: usize) -> Entity<crate::terminal::TerminalView> {
        let TabState::Local(term) = &app.tabs[index].state else {
            panic!("local tab expected")
        };
        term.clone()
    }

    #[::core::prelude::v1::test]
    fn local_terminals_keep_their_context_across_panes_moves_and_disconnects() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        let root = directory.path().join("local-terminals");
        let (_fixture, a) = support::fixture(cx, "prod", vec![]);
        let (_fixture2, b) = support::fixture(cx, "staging", vec![]);
        let (window, app) = cx.open_test_window(|cx| {
            let (a, b) = (a.clone(), b.clone());
            crate::settings::store(cx).update(cx, |s, _| {
                s.preferences.local_terminal.command = "/bin/cat".into()
            });
            gpui_kit::open_window(WindowOptions::default(), cx, move |w, cx| {
                support::set_view_retention(w, false);
                w.resize(size(px(1650.), px(920.)));
                cx.new(|cx| {
                    let mut app = BeaconApp::new(w, cx);
                    app.connections.update(cx, |state, _| {
                        state.sessions.insert(a.id().clone(), a.clone());
                        state.sessions.insert(b.id().clone(), b.clone());
                    });
                    app.open_kind(
                        a.id().clone(),
                        Some(Arc::new(support::kind("", "Pod", "pods"))),
                        Some(BTreeSet::from(["payments".into()])),
                        w,
                        cx,
                    );
                    app
                })
            })
        });
        support::render_until(cx, window, |w| w.try_find("open-local-terminal").is_some());
        let search_top = cx
            .update_window(window, |_, w, cx| {
                let top = w.find("resource-search").bounds().top();
                w.click("open-local-terminal", cx);
                top
            })
            .unwrap();
        support::render_until(cx, window, |w| w.try_find("terminal-grid").is_some());
        let (first, id) = app.read_with(cx, |app, cx| {
            assert_eq!(app.layout.panes().len(), 2);
            let view = terminal(app, 1);
            assert_eq!(view.read(cx).namespace(), "payments");
            assert!(view.read(cx).local_label().contains("prod"));
            assert_eq!(
                app.tab_title(&app.tabs[1], cx).as_ref(),
                "prod / Local terminal"
            );
            (view, app.tabs[1].id)
        });
        support::settle(cx, |_| root.read_dir().is_ok_and(|d| d.count() == 1));
        cx.update_window(window, |_, w, cx| {
            assert!(first.focus_handle(cx).is_focused(w));
            let top = w.find(("tab-strip", 0usize)).bounds();
            assert_eq!(top.top(), px(0.));
            assert_eq!(top.bottom(), w.find("workspace-title").bounds().bottom());
            assert_eq!(w.find_all(("tab-strip", 0usize)).len(), 1);
            assert_eq!(
                w.find(("tab-strip", 1usize)).bounds().top(),
                w.find(("workspace-pane", 1usize)).bounds().top()
            );
            assert_eq!(w.find("resource-search").bounds().top(), search_top);
            app.update(cx, |app, cx| {
                app.activate(0, w, cx);
                assert!(!first.focus_handle(cx).is_focused(w));
                app.open_kind(
                    b.id().clone(),
                    Some(Arc::new(support::kind("", "Pod", "pods"))),
                    Some(BTreeSet::from(["x".into(), "y".into()])),
                    w,
                    cx,
                );
                app.choose(Choice::Action(palette::Action::LocalTerminal), w, cx);
                assert_eq!(app.layout.panes().len(), 2);
                let staging = terminal(app, 3);
                assert_eq!(staging.read(cx).namespace(), "default");
                assert!(staging.read(cx).local_label().contains("staging"));
                assert!(first.read(cx).local_label().contains("prod"));
                assert_eq!(app.layout.owner(id), app.layout.owner(app.tabs[3].id));
                app.detach_tab(id, None, w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let (detached, handle) = cx.read(|cx| {
            let entry = cx
                .global::<WorkspaceWindows>()
                .windows
                .values()
                .find(|entry| !entry.main)
                .unwrap();
            (entry.view.upgrade().unwrap(), entry.handle)
        });
        support::render_until(cx, handle, |w| w.try_find("terminal-grid").is_some());
        assert_eq!(
            detached.read_with(cx, |app, _| terminal(app, 0).entity_id()),
            first.entity_id()
        );
        support::settle(cx, |_| root.read_dir().is_ok_and(|d| d.count() == 2));
        assert_eq!(cx.read(|cx| update_blockers(cx).shells), 2);
        cx.update_window(window, |_, w, cx| {
            app.update(cx, |app, cx| app.disconnect(a.id(), w, cx))
        })
        .unwrap();
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(first.read_with(cx, |v, _| v.is_active()));
        cx.update_window(window, |_, w, cx| {
            app.update(cx, |app, cx| app.disconnect(a.id(), w, cx))
        })
        .unwrap();
        cx.simulate_prompt_answer("Disconnect");
        support::settle(cx, |cx| !first.read_with(cx, |v, _| v.is_active()));
        support::settle(cx, |_| root.read_dir().is_ok_and(|d| d.count() == 1));
        assert_eq!(cx.read(|cx| update_blockers(cx).shells), 1);
        cx.update_window(window, |_, w, cx| {
            app.update(cx, |app, cx| app.close(app.active, w, cx))
        })
        .unwrap();
        cx.simulate_prompt_answer("Close");
        support::settle(cx, |_| root.read_dir().is_ok_and(|d| d.count() == 0));
    }

    #[::core::prelude::v1::test]
    fn local_terminal_reopens_only_on_request_with_the_updated_program() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        let (_fixture, session) = support::fixture(cx, "west", vec![]);
        let (window, app) = cx.open_test_window(|cx| {
            crate::settings::store(cx).update(cx, |s, _| {
                s.preferences.local_terminal.command = "/missing/fixture/program".into()
            });
            gpui_kit::open_window(WindowOptions::default(), cx, move |w, cx| {
                support::set_view_retention(w, false);
                cx.new(|cx| {
                    let mut app = BeaconApp::new(w, cx);
                    app.connections.update(cx, |state, _| {
                        state.sessions.insert(session.id().clone(), session.clone());
                    });
                    app.open_terminal(session.id().clone(), None, app.layout.focused, false, w, cx);
                    app
                })
            })
        });
        support::render_until(cx, window, |w| {
            w.try_find("reopen-local-terminal").is_some()
        });
        let term = app.read_with(cx, |a, _| terminal(a, 0));
        cx.update_window(window, |_, w, cx| {
            crate::settings::store(cx).update(cx, |s, _| {
                s.preferences.local_terminal.command = "/bin/cat".into()
            });
            assert!(!term.read(cx).is_active());
            w.click("reopen-local-terminal", cx);
        })
        .unwrap();
        support::settle(cx, |_| {
            directory
                .path()
                .join("local-terminals")
                .read_dir()
                .is_ok_and(|d| d.count() == 1)
        });
        assert!(term.read_with(cx, |v, _| v.is_active()));
        term.update(cx, |v, cx| v.stop_local(cx));
        support::settle(cx, |_| {
            directory
                .path()
                .join("local-terminals")
                .read_dir()
                .is_ok_and(|d| d.count() == 0)
        });
    }
}
