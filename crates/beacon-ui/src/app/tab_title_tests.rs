use super::*;
use crate::feature_test_support as support;
use crate::feature_test_support::OpenTestWindow as _;
use gpui_kit::test::TestWindowExt as _;

fn tab(id: u64, kind: &str) -> Tab {
    Tab {
        id,
        cluster: ClusterId::new("tab-title-fixture"),
        namespace: None,
        initial_kind: Some(Arc::new(support::kind("", kind, "resources"))),
        initial_scope: None,
        initial_mode: Mode::Objects,
        state: TabState::Connecting,
        _navigation: None,
        _resource_requests: None,
        _files_requests: None,
        _overview_requests: None,
        files_object: None,
    }
}

#[::core::prelude::v1::test]
fn retry_from_a_failed_tab_reuses_an_available_session() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (_fixture, session) = support::fixture(cx, "retry-tab-fixture", vec![]);
    let (window, app) = cx.open_test_window(|cx| {
        let session = session.clone();
        gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            crate::feature_test_support::set_view_retention(window, false);
            cx.new(|cx| {
                let mut app = BeaconApp::new(window, cx);
                app.open(session.id().clone(), window, cx);
                app
            })
        })
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("retry-cluster-connection").visible());
        let tab_id = app.read(cx).tabs[0].id;
        // A different window can finish connecting before this click arrives.
        app.read(cx).connections.clone().update(cx, |state, _| {
            state.sessions.insert(session.id().clone(), session.clone());
        });
        window.click("retry-cluster-connection", cx);
        window.render_frame(cx);
        assert!(window.try_find("retry-cluster-connection").is_none());
        let app = app.read(cx);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].id, tab_id);
        assert!(matches!(app.tabs[0].state, TabState::Connected(_)));
    })
    .unwrap();
}

#[::core::prelude::v1::test]
fn a_disconnected_tab_reconnects_in_place_and_only_cancels_after_confirmation() {
    use beacon_kube::sources::ConnectionConfig;
    use serde_json::json;

    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    // Leave discovery pending until the UI cancels it.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let cluster = ClusterId::new("preview");
    let config = serde_json::from_value(json!({
        "clusters": [{"name":"preview","cluster":{"server":format!("http://{}", server.local_addr().unwrap())}}],
        "contexts": [{"name":"preview","context":{"cluster":"preview","user":"demo"}}],
        "users": [{"name":"demo","user":{}}]
    })).unwrap();
    let (window, app) = cx.open_test_window(|cx| {
        crate::sources::store(cx).update(cx, |sources, _| {
            Arc::make_mut(&mut sources.catalog).targets.insert(
                cluster.clone(),
                ConnectionConfig {
                    config: Arc::new(config),
                    context: "preview".into(),
                },
            );
        });
        let cluster = cluster.clone();
        gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            crate::feature_test_support::set_view_retention(window, false);
            cx.new(|cx| {
                let mut app = BeaconApp::new(window, cx);
                app.disconnect(&cluster, window, cx);
                app.open(cluster.clone(), window, cx);
                app
            })
        })
    });
    let tab_id = app.read_with(cx, |app, _| app.tabs[0].id);
    let reconnect = "reconnect-cluster-connection";
    let connecting = "cancel-cluster-connection";
    let pending = |cx: &App| app.read(cx).connections.read(cx).pending_attempt(&cluster);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find(reconnect).label(), Some("Reconnect to preview"));
        window.click(reconnect, cx);
        let attempt = pending(cx).unwrap();
        window.click(connecting, cx);
        assert_eq!(window.find("cancel").label(), Some("Keep connecting"));
        assert_eq!(window.find("ok").label(), Some("Cancel connection"));
        window.click("cancel", cx);
        assert!(!window.has_active_dialog(cx));
        assert_eq!(pending(cx), Some(attempt));

        window.click(connecting, cx);
        window.press("escape", cx);
        assert!(!window.has_active_dialog(cx));
        assert_eq!(pending(cx), Some(attempt));

        window.click(connecting, cx);
        app.update(cx, |app, cx| app.reconnect(cluster.clone(), window, cx));
        assert_ne!(pending(cx).unwrap(), attempt);
        window.render_frame(cx);
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        assert!(!window.has_active_dialog(cx));
        assert!(pending(cx).is_some());
        crate::i18n::apply(crate::i18n::Language::SimplifiedChinese, cx);
        window.click(connecting, cx);
        assert_eq!(window.find("cancel").label(), Some("继续连接"));
        assert_eq!(window.find("ok").label(), Some("取消连接"));
        window.click("ok", cx);
        assert!(!window.has_active_dialog(cx));
        assert!(pending(cx).is_none());
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find(reconnect).label(), Some("重新连接 preview"));
        assert_eq!(app.read(cx).tabs.len(), 1);
        assert_eq!(app.read(cx).tabs[0].id, tab_id);
        window.remove_window();
    })
    .unwrap();
}

#[::core::prelude::v1::test]
fn tab_titles_preserve_the_destination_through_connection_states() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (window, app) = cx.open_test_window(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            cx.new(|cx| BeaconApp::new(window, cx))
        })
    });
    cx.update_window(window, |_, _, cx| {
        app.update(cx, |app, cx| {
            let mut tab = tab(0, "ValidatingAdmissionPolicyBinding");
            for state in [
                TabState::Connecting,
                TabState::Failed("Authentication failed".into()),
                TabState::Disconnected,
            ] {
                tab.state = state;
                assert_eq!(
                    app.tab_title(&tab, cx),
                    "tab-title-fixture / ValidatingAdmissionPolicyBinding"
                );
                tab.initial_kind = None;
                assert_eq!(app.tab_title(&tab, cx), "tab-title-fixture");
                for mode in [
                    Mode::Overview,
                    Mode::Diagnostics,
                    Mode::Releases,
                    Mode::Forwards,
                ] {
                    tab.initial_mode = mode;
                    assert_eq!(
                        app.tab_title(&tab, cx).as_ref(),
                        format!("tab-title-fixture / {}", mode.label())
                    );
                }
                tab.initial_mode = Mode::Objects;
                tab.initial_kind = Some(Arc::new(support::kind(
                    "admissionregistration.k8s.io",
                    "ValidatingAdmissionPolicyBinding",
                    "validatingadmissionpolicybindings",
                )));
            }
            tab.initial_kind = None;
            crate::i18n::apply(crate::i18n::Language::SimplifiedChinese, cx);
            assert_eq!(app.tab_title(&tab, cx), "tab-title-fixture");
            tab.initial_mode = Mode::Forwards;
            assert_eq!(
                app.tab_title(&tab, cx).as_ref(),
                format!("tab-title-fixture / {}", crate::i18n::text("Port Forwards"))
            );
        });
    })
    .unwrap();
}

#[::core::prelude::v1::test]
fn unified_tabs_follow_the_sidebar_and_keep_controls_separate_from_the_caption() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (_fixture, session) = support::fixture(cx, "prod-us", vec![]);
    let (window, app) = cx.open_test_window(|cx| {
        gpui_kit::open_window(
            crate::window_state::workspace_window_options(),
            cx,
            move |window, cx| {
                cx.new(|cx| {
                    let mut app = BeaconApp::new(window, cx);
                    app.connections.update(cx, |state, _| {
                        state.sessions.insert(session.id().clone(), session.clone());
                    });
                    app.open(session.id().clone(), window, cx);
                    app.open_kind(
                        session.id().clone(),
                        Some(Arc::new(support::kind("", "Pod", "pods"))),
                        None,
                        window,
                        cx,
                    );
                    app
                })
            },
        )
    });
    cx.simulate_window_resize(window, size(px(1200.), px(640.)));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let title = window.find("workspace-title").bounds();
        let pane = window.find(("workspace-pane", 0usize)).bounds();
        let first = ("resource-tab", 0usize);
        let second = ("resource-tab", 1usize);
        assert_eq!(window.find(first).label(), Some("prod-us"));
        assert_eq!(window.find(second).label(), Some("prod-us / Pod"));
        assert_eq!(title.right(), pane.left());
        assert_eq!(pane.top(), crate::window_state::WORKSPACE_BAR_HEIGHT);
        assert!(title.right() <= window.find(first).bounds().left());
        assert!(window.find(second).bounds().bottom() < pane.top());
        assert!(window.find("close-tab-1").visible());
        assert!(!window.try_find("close-tab-0").is_some_and(|b| b.visible()));
        assert_eq!(
            window.find("sidebar-filter").bounds().center().y,
            window.find("resource-search").bounds().center().y
        );
        #[cfg(target_os = "macos")]
        assert!(window.try_find("view-menu").is_none());
        #[cfg(windows)]
        {
            assert!(window.find("view-menu").visible());
            assert!(
                window.find(("tab-list", 0usize)).bounds().right()
                    <= window.find("window-controls").bounds().left()
            );
        }
        let original = window.find(second).bounds();
        window.hover(first, cx);
        window.render_frame(cx);
        assert!(window.find("close-tab-0").visible());
        assert_eq!(window.find(second).bounds(), original);
        window.click(first, cx);
        assert_eq!(app.read(cx).layout.active(), Some(0));
        window.click(("tab-list", 0usize), cx);
        window.render_frame(cx);
        assert!(window.find("popup-menu").visible());
        window.press("escape", cx);
        window.click("toggle-sidebar", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find(("workspace-pane", 0usize)).bounds().left(),
            px(0.)
        );
        window.click("toggle-sidebar", cx);
        window.render_frame(cx);
        app.read(cx)
            .sidebar_split
            .clone()
            .update(cx, |split, cx| split.resize_panel(0, px(310.), window, cx));
        window.render_frame(cx);
        assert_eq!(
            window.find("workspace-title").bounds().right(),
            window.find(("workspace-pane", 0usize)).bounds().left()
        );
        window.click(("new-tab", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(app.read(cx).tabs.len(), 3);
        window.click("close-tab-2", cx);
        assert_eq!(app.read(cx).tabs.len(), 2);
    })
    .unwrap();
    for width in [2300., 720., 560.] {
        cx.simulate_window_resize(window, size(px(width), px(640.)));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            if width == 720. {
                // Stretch the sidebar before shrinking to the detached window minimum.
                app.read(cx)
                    .sidebar_split
                    .clone()
                    .update(cx, |split, cx| split.resize_panel(0, px(440.), window, cx));
                window.render_frame(cx);
            }
            let divider = window.find("workspace-title").bounds().right();
            let pane = window.find(("workspace-pane", 0usize)).bounds();
            assert!(
                (divider - pane.left()).abs() <= px(1.),
                "width {width}, divider {divider:?}, pane {pane:?}"
            );
        })
        .unwrap();
    }
}

#[::core::prelude::v1::test]
fn dragging_tabs_reorders_the_caption_and_side_by_side_strips_follow_the_divider() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (window, app) = cx.open_test_window(|cx| {
        gpui_kit::open_window(
            crate::window_state::workspace_window_options(),
            cx,
            move |window, cx| {
                cx.new(|cx| {
                    let mut app = BeaconApp::new(window, cx);
                    app.tabs = vec![tab(0, "Pod"), tab(1, "Service")];
                    app.layout.insert(0, 0, None);
                    app.layout.insert(1, 0, None);
                    app.sync_layout(window, cx);
                    app
                })
            },
        )
    });
    cx.simulate_window_resize(window, size(px(1250.), px(650.)));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.drag_to(("resource-tab", 1usize), ("resource-tab", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        app.update(cx, |app, cx| {
            assert_eq!(app.layout.pane(0).unwrap().tabs, [1, 0]);
            assert!(app.layout.move_tab(1, 0, None, Some(Direction::Right)));
            app.sync_layout(window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);
        for id in [0usize, 1] {
            let strip = window.find(("tab-strip", id)).bounds();
            let tab = window.find(("resource-tab", id)).bounds();
            assert_eq!(strip.top(), px(0.));
            assert_eq!(
                strip.bottom(),
                window.find("workspace-title").bounds().bottom()
            );
            assert!(strip.contains(&tab.center()));
            let drop =
                BeaconApp::drag_target(window.bounds().origin + tab.center(), app.entity_id(), cx)
                    .unwrap();
            assert_eq!(drop.pane, id as u64);
            assert_eq!(drop.before, Some(id as u64));
            assert_eq!(drop.split, None);
        }
        let split = app.read(cx).pane_splits.values().next().unwrap().clone();
        split.update(cx, |state, cx| state.resize_panel(0, px(390.), window, cx));
        for collapsed in [false, true, false] {
            if app.read(cx).sidebar_collapsed != collapsed {
                window.click("toggle-sidebar", cx);
            }
            window.render_frame(cx);
            window.render_frame(cx);
            let right = window.find(("workspace-pane", 1usize)).bounds();
            let strip = window.find(("tab-strip", 1usize)).bounds();
            assert!(
                (strip.left() - right.left() - px(8.)).abs() <= px(1.),
                "right pane {right:?}, strip {strip:?}"
            );
        }
        window.click("close-tab-1", cx);
        window.render_frame(cx);
        assert_eq!(window.find(("tab-strip", 0usize)).bounds().top(), px(0.));
    })
    .unwrap();
}

#[::core::prelude::v1::test]
fn stacked_and_nested_panes_only_show_the_top_rows_tabs_in_the_caption() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (window, app) = cx.open_test_window(|cx| {
        gpui_kit::open_window(
            crate::window_state::workspace_window_options(),
            cx,
            |window, cx| {
                cx.new(|cx| {
                    let mut app = BeaconApp::new(window, cx);
                    app.tabs = vec![tab(0, "Pod"), tab(1, "Service"), tab(2, "Job")];
                    app.layout.insert(0, 0, None);
                    app.layout.split(0, 1, Direction::Down);
                    app.layout.split(1, 2, Direction::Right);
                    app.sync_layout(window, cx);
                    app
                })
            },
        )
    });
    cx.simulate_window_resize(window, size(px(1280.), px(830.)));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let top = window.find(("tab-strip", 0usize)).bounds();
        assert_eq!(top.top(), px(0.));
        assert_eq!(
            top.bottom(),
            window.find("workspace-title").bounds().bottom()
        );
        for id in [0usize, 1, 3] {
            assert_eq!(window.find_all(("tab-strip", id)).len(), 1);
        }
        for id in [1usize, 3] {
            let pane = window.find(("workspace-pane", id)).bounds();
            assert_eq!(window.find(("tab-strip", id)).bounds().top(), pane.top());
        }
        window.click(("resource-tab", 0usize), cx);
        assert_eq!(app.read(cx).layout.focused, 0);
        window.click("close-tab-0", cx);
        window.render_frame(cx);
        window.render_frame(cx);
        for id in [1usize, 3] {
            assert_eq!(window.find_all(("tab-strip", id)).len(), 1);
            assert_eq!(window.find(("tab-strip", id)).bounds().top(), px(0.));
        }
    })
    .unwrap();
}

#[::core::prelude::v1::test]
fn tab_titles_expand_without_wrapping_and_overflow_stays_scrollable() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (window, app) = cx.open_test_window(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            crate::feature_test_support::set_view_retention(window, false);
            cx.new(|cx| {
                let mut app = BeaconApp::new(window, cx);
                app.contexts = Ok(Contexts::default());
                app.sidebar_collapsed = true;
                let mut files = tab(1, "Pod");
                files.files_object = Some(Arc::new(serde_json::from_value(serde_json::json!({
                    "apiVersion": "v1", "kind": "Pod",
                    "metadata": {"name": "dashboard-workflow-controller-very-long-resource-name-7fbf859bbf"}
                })).unwrap()));
                app.tabs = vec![tab(0, "ValidatingAdmissionPolicyBinding"), files, tab(2, "Pod")];
                for id in 0..3 {
                    app.layout.insert(id, app.layout.focused, None);
                }
                app.layout.select(0);
                app.sync_layout(window, cx);
                app
            })
        })
    });
    for width in [1100., 650., 420.] {
        cx.simulate_window_resize(window, size(px(width), px(600.)));
        cx.update_window(window, |_, window, cx| {
            assert_eq!(window.viewport_size().width, px(width));
            let scroll = app.read(cx).tab_scrolls[&0].clone();
            scroll.set_offset(Point::default());
            window.render_frame(cx);
            window.render_frame(cx);
            for id in 0..3usize {
                let tab = window.find(("resource-tab", id));
                let title = window.find(("resource-tab-title", id)).bounds();
                assert_eq!(tab.bounds().size.height, px(32.));
                assert!(title.size.height <= tab.bounds().size.height);
                assert!(title.left() > tab.bounds().left());
                assert!(title.right() < tab.bounds().right());
                if id == 0 {
                    let close = window.find("close-tab-0").bounds();
                    assert!(title.right() <= close.left());
                    assert!(close.right() <= tab.bounds().right());
                }
                if id < 2 {
                    assert!(title.size.width > px(190.), "long title was constrained");
                }
            }
            let plus = window.find(("new-tab", 0usize)).bounds();
            let list = window.find(("tab-list", 0usize)).bounds();
            assert!(
                list.right() <= window.viewport_size().width,
                "tab list {list:?} at width {width}"
            );
            assert_eq!(plus.right(), list.left());
            if width <= 650. {
                assert!(scroll.max_offset().x > px(0.));
                if width == 650. {
                    app.update(cx, |app, cx| app.activate(2, window, cx));
                    window.render_frame(cx);
                    let tab = window.find(("resource-tab", 2usize)).bounds();
                    assert!(tab.right() <= plus.left());
                    assert!(tab.left() >= window.find(("tab-strip", 0usize)).bounds().left());
                    app.update(cx, |app, cx| app.activate(0, window, cx));
                    window.render_frame(cx);
                }
                scroll.set_offset(point(-scroll.max_offset().x, px(0.)));
                window.render_frame(cx);
                assert!(window.find(("resource-tab", 2usize)).visible());
                assert!(window.find(("resource-tab", 2usize)).bounds().right() <= plus.left());
            }
        })
        .unwrap();
    }
}
