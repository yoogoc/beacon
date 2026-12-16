use super::*;
use crate::feature_test_support as support;
use crate::feature_test_support::OpenTestWindow as _;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

fn fixture(cx: &mut TestAppContext) -> (beacon_kube::test_support::Fixture, Arc<ClusterSession>) {
    let objects = vec![
        json!({"apiVersion":"rbac.authorization.k8s.io/v1","kind":"Role","metadata":{"name":"logs","namespace":"team"},"rules":[{"verbs":["get"],"apiGroups":[""],"resources":["pods/log"],"resourceNames":["app"]}]}),
        json!({"apiVersion":"rbac.authorization.k8s.io/v1","kind":"RoleBinding","metadata":{"name":"runner-logs","namespace":"team"},"subjects":[{"kind":"ServiceAccount","name":"runner","namespace":"team"}],"roleRef":{"kind":"Role","name":"logs","apiGroup":rbac::GROUP}}),
        json!({"apiVersion":"rbac.authorization.k8s.io/v1","kind":"RoleBinding","metadata":{"name":"team-logs","namespace":"team"},"subjects":[{"kind":"Group","name":"team"}],"roleRef":{"kind":"Role","name":"logs","apiGroup":rbac::GROUP}}),
    ];
    let runtime = cx.read(|cx| Bridge::global(cx).handle());
    runtime.block_on(async move {
        let fixture = beacon_kube::test_support::Fixture::start(objects).await;
        let mut kinds = vec![
            support::kind("", "Pod", "pods"),
            support::kind("", "ServiceAccount", "serviceaccounts"),
        ];
        for (kind, plural) in [
            ("Role", "roles"),
            ("RoleBinding", "rolebindings"),
            ("ClusterRole", "clusterroles"),
            ("ClusterRoleBinding", "clusterrolebindings"),
        ] {
            let mut known = support::kind(rbac::GROUP, kind, plural);
            known.namespaced = !kind.starts_with("Cluster");
            kinds.push(known);
        }
        let session = Arc::new(ClusterSession::for_testing(
            beacon_kube::ClusterId::new("permissions"),
            fixture.url.clone(),
            kinds,
        ));
        (fixture, session)
    })
}
fn open(
    cx: &mut TestAppContext,
    session: Arc<ClusterSession>,
    subject: Subject,
) -> (AnyWindowHandle, Entity<Permissions>) {
    let query = Query {
        verb: "get".into(),
        resource: "pods".into(),
        subresource: "log".into(),
        namespace: Some("team".into()),
        name: Some("app".into()),
        ..Default::default()
    };
    let (window, view) = cx.open_test_window(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            crate::feature_test_support::set_view_retention(window, false);
            cx.new(|cx| Permissions::new(session, subject, query, window, cx))
        })
    });
    (window, view)
}
#[::core::prelude::v1::test]
fn serviceaccount_queries_exact_attributes_and_navigates_to_rules_then_switches_to_current_user() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (fixture, session) = fixture(cx);
    let (window, view) = open(
        cx,
        session,
        Subject::ServiceAccount {
            namespace: "team".into(),
            name: "runner".into(),
        },
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("permission-can-i").is_some());
        window.within("permission-pages").click(1usize, cx);
    })
    .unwrap();
    support::settle(cx, |cx| {
        view.read_with(cx, |view, _| !view.loading && view.grants.len() == 1)
    });
    view.read_with(cx, |view, _| {
        assert!(!view.grants[0].missing);
        assert_eq!(view.grants[0].rules[0]["resources"], json!(["pods/log"]));
    });
    let clicked = Arc::new(std::sync::Mutex::new(None));
    let observed = clicked.clone();
    let _subscription = cx.update(|cx| {
        cx.subscribe(&view, move |_, event: &OwnerRequested, _| {
            *observed.lock().unwrap() =
                Some((event.kind.resource.kind.clone(), event.target.clone()))
        })
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("permission-role", 0usize)).is_none());
        window.click(("permission-expand", 0usize), cx);
        window.click(("permission-role", 0usize), cx);
        window.within("permission-pages").click(0usize, cx);
        window.click("permission-can-i", cx);
    })
    .unwrap();
    assert_eq!(
        *clicked.lock().unwrap(),
        Some(("Role".into(), ObjectRef::new(Some("team".into()), "logs")))
    );
    support::settle(cx, |cx| {
        view.read_with(cx, |view, _| !view.checking && view.answer.is_some())
    });
    assert!(view.read_with(cx, |view, _| view.answer.as_ref().unwrap().0
        == Decision::Allowed));
    {
        let requests = fixture.requests.lock().unwrap();
        let (_, review) = requests
            .iter()
            .find(|(request, _)| request.contains("/subjectaccessreviews"))
            .unwrap();
        assert_eq!(review["spec"]["user"], "system:serviceaccount:team:runner");
        assert_eq!(
            review["spec"]["resourceAttributes"],
            json!({"verb":"get","group":"","resource":"pods","subresource":"log","namespace":"team","name":"app"})
        );
        assert!(
            review["spec"]["groups"]
                .as_array()
                .unwrap()
                .contains(&json!("system:serviceaccounts:team"))
        );
    }
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(("permission-subject-mode", 0usize), cx);
        window.within("permission-pages").click(1usize, cx);
    })
    .unwrap();
    support::settle(cx, |cx| {
        view.read_with(cx, |view, _| {
            !view.loading
                && view
                    .identity
                    .as_ref()
                    .and_then(|identity| identity.user.as_deref())
                    == Some("alice")
        })
    });
    assert_eq!(
        view.read_with(cx, |view, _| view.grants[0].binding.name.clone()),
        "team-logs"
    );
    cx.update_window(window, |_, window, cx| {
        window.within("permission-pages").click(0usize, cx);
        window.click("permission-can-i", cx);
    })
    .unwrap();
    support::settle(cx, |cx| {
        view.read_with(cx, |view, _| !view.checking && view.answer.is_some())
    });
    assert!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|(request, _)| request.contains("/selfsubjectaccessreviews"))
    );
    assert!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|(request, _)| request.starts_with("GET")
                || (request.starts_with("POST") && request.contains("review")))
    );
}
#[::core::prelude::v1::test]
fn forbidden_reviews_and_missing_sources_are_unknown_and_subject_changes_clear_results() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (fixture, session) = fixture(cx);
    fixture.deny("roles");
    fixture.deny("subjectaccessreviews");
    let (window, view) = open(cx, session, Subject::Group("team".into()));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.within("permission-pages").click(1usize, cx);
    })
    .unwrap();
    support::settle(cx, |cx| {
        view.read_with(cx, |view, _| !view.loading && view.grants.len() == 1)
    });
    view.read_with(cx, |view, _| {
        assert!(view.grants[0].missing);
        assert!(view.grants[0].rules.is_empty());
        assert!(view.errors[0].contains("403"));
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.within("permission-pages").click(0usize, cx);
        window.click("permission-can-i", cx);
    })
    .unwrap();
    support::settle(cx, |cx| {
        view.read_with(cx, |view, _| !view.checking && view.answer.is_some())
    });
    assert!(view.read_with(cx, |view, _| {
        view.answer.as_ref().unwrap().0 == Decision::Unknown
            && view
                .answer
                .as_ref()
                .unwrap()
                .1
                .contains("could not be evaluated")
    }));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(("permission-subject-mode", 2usize), cx);
    })
    .unwrap();
    view.read_with(cx, |view, _| {
        assert!(view.answer.is_none());
        assert!(view.grants.is_empty());
        assert!(view.dirty);
    });
}

#[::core::prelude::v1::test]
fn picking_scopes_reloads_names_and_unlisted_values_can_still_be_checked() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (fixture, session) = fixture(cx);
    fixture.put(json!({"apiVersion":"v1","kind":"Namespace","metadata":{"name":"apps"}}));
    fixture.put(json!({"apiVersion":"v1","kind":"ServiceAccount","metadata":{"name":"deployer","namespace":"apps"}}));
    fixture.put(
        json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":"worker","namespace":"apps"}}),
    );
    fixture.put(
        json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":"other-team","namespace":"team"}}),
    );
    let (window, view) = open(
        cx,
        session,
        Subject::ServiceAccount {
            namespace: "team".into(),
            name: "runner".into(),
        },
    );
    let pick = |cx: &mut TestAppContext, field: &str, label: &str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("permission-pick-{field}"), cx);
        })
        .unwrap();
        let index = |win: &Window| {
            (0..8usize).find(|i| {
                win.try_find(("permission-choice", *i))
                    .is_some_and(|row| row.label() == Some(label))
            })
        };
        support::render_until(cx, window, |win| index(win).is_some());
        cx.update_window(window, |_, window, cx| {
            window.click(("permission-choice", index(window).unwrap()), cx)
        })
        .unwrap();
    };
    pick(cx, "AccountNamespace", "apps");
    assert!(view.read_with(cx, |view, _| view.name.is_empty()));
    pick(cx, "Account", "deployer");
    pick(cx, "Namespace", "apps");
    assert!(view.read_with(cx, |view, _| view.object_name.is_empty()));
    pick(cx, "Object", "worker");
    fixture.deny("pods");
    cx.update_window(window, |_, window, cx| {
        window.click("permission-pick-Object", cx)
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| window.input("offline-name", cx))
        .unwrap();
    support::render_until(cx, window, |w| {
        w.try_find(("permission-choice", 0usize))
            .is_some_and(|r| r.label() == Some("Use “offline-name”"))
    });
    cx.update_window(window, |_, window, cx| {
        window.press("enter", cx);
    })
    .unwrap();
    assert_eq!(
        view.read_with(cx, |v, _| v.object_name.clone()),
        "offline-name"
    );
    cx.update_window(window, |_, window, cx| {
        window.click("permission-can-i", cx);
    })
    .unwrap();
    support::settle(cx, |cx| view.read_with(cx, |v, _| v.answer.is_some()));
    let requests = fixture.requests.lock().unwrap();
    let review = &requests
        .iter()
        .find(|(url, _)| url.contains("/subjectaccessreviews"))
        .unwrap()
        .1;
    assert_eq!(
        review["spec"]["user"],
        "system:serviceaccount:apps:deployer"
    );
    assert_eq!(review["spec"]["resourceAttributes"]["namespace"], "apps");
    assert_eq!(review["spec"]["resourceAttributes"]["name"], "offline-name");
    assert!(
        requests
            .iter()
            .any(|(url, _)| url.contains("/namespaces/apps/pods"))
    );
    assert!(
        requests
            .iter()
            .any(|(url, _)| url.contains("/namespaces/apps/serviceaccounts"))
    );
}

#[::core::prelude::v1::test]
fn known_and_typed_groups_can_be_combined_in_the_same_review() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (fixture, session) = fixture(cx);
    let (window, view) = open(
        cx,
        session,
        Subject::User {
            name: "casey".into(),
            groups: vec![],
        },
    );
    cx.update_window(window, |_, w, cx| {
        w.render_frame(cx);
        w.click("permission-pick-Groups", cx)
    })
    .unwrap();
    support::render_until(cx, window, |w| {
        w.try_find(("permission-choice", 1usize))
            .is_some_and(|r| r.label() == Some("team"))
    });
    cx.update_window(window, |_, w, cx| {
        w.click(("permission-choice", 1usize), cx)
    })
    .unwrap();
    cx.update_window(window, |_, w, cx| w.input("external,ops", cx))
        .unwrap();
    support::render_until(cx, window, |w| {
        w.try_find(("permission-choice", 0usize))
            .is_some_and(|r| r.label() == Some("Use “external,ops”"))
    });
    cx.update_window(window, |_, w, cx| w.press("enter", cx))
        .unwrap();
    cx.update_window(window, |_, w, cx| w.press("escape", cx))
        .unwrap();
    cx.update_window(window, |_, w, cx| w.click("permission-can-i", cx))
        .unwrap();
    support::settle(cx, |cx| view.read_with(cx, |v, _| v.answer.is_some()));
    let requests = fixture.requests.lock().unwrap();
    let review = &requests
        .iter()
        .find(|(url, _)| url.contains("/subjectaccessreviews"))
        .unwrap()
        .1;
    assert_eq!(review["spec"]["groups"], json!(["team", "external", "ops"]));
}
