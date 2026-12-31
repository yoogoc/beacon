use super::*;
use crate::feature_test_support as support;
use crate::feature_test_support::OpenTestWindow as _;
use beacon_kube::test_support::Fixture;
use gpui_kit::test::TestWindowExt as _;
use std::{cell::Cell, rc::Rc};

const DRAFT: &str = "apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: frontend
  namespace: test
spec:
  defaultBackend:
    service:
      name: web
      port:
        number: 80
";

fn open(cx: &mut TestAppContext) -> (Fixture, AnyWindowHandle, Entity<CreateView>) {
    let (fixture, session) = support::fixture(cx, "create-ingress", vec![]);
    let mut kind = support::kind("networking.k8s.io", "Ingress", "ingresses");
    kind.verbs.push("create".into());
    let (window, view) = cx.open_test_window(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            support::set_view_retention(window, false);
            cx.new(|cx| CreateView::new(session, Arc::new(kind), Some("default"), window, cx))
        })
    });
    cx.update_window(window, |_, window, cx| {
        window.resize(size(px(1280.), px(900.)));
        view.read(cx).editor.clone().update(cx, |editor, cx| {
            editor.set_value(DRAFT, window, cx);
        });
    })
    .unwrap();
    (fixture, window, view)
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    support::render_until(cx, window, |window| {
        window.try_find(id).is_some_and(|button| button.visible())
    });
    cx.update_window(window, |_, window, cx| window.click(id, cx))
        .unwrap();
}

fn posts(fixture: &Fixture) -> Vec<String> {
    fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(line, _)| line.starts_with("POST /apis/networking.k8s.io/"))
        .map(|(line, _)| line.clone())
        .collect()
}

#[::core::prelude::v1::test]
fn a_missing_create_response_unlocks_the_draft_without_resubmitting() {
    check_unconfirmed_create(true);
}

#[::core::prelude::v1::test]
fn stopping_a_create_does_not_close_the_draft_when_a_late_response_arrives() {
    check_unconfirmed_create(false);
}

fn check_unconfirmed_create(timeout: bool) {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (fixture, window, view) = open(cx);
    cx.update(|cx| {
        cx.subscribe(&view, |_, _: &CreateEvent, _| panic!("draft was closed"))
            .detach();
    });
    let release = fixture.hold_next_create_response();
    click(cx, window, "confirm-create-resource");
    click(cx, window, "confirm-yaml-review");
    support::settle(cx, |_| posts(&fixture).len() == 1);
    assert!(view.read_with(cx, |view, _| view.is_running()));
    if timeout {
        cx.executor().advance_clock(REQUEST_TIMEOUT);
    } else {
        click(cx, window, "stop-create-request");
    }
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert!(!view.is_running());
        if timeout {
            assert!(matches!(view.status, Status::TimedOut { dry_run: false }));
        } else {
            assert!(matches!(view.status, Status::Stopped));
        }
        assert_eq!(view.editor.read(cx).value().as_ref(), DRAFT);
    });
    assert_eq!(
        fixture.object("Ingress", "frontend")["metadata"]["namespace"],
        "test"
    );
    let _ = release.send(());
    click(cx, window, "validate-create-resource");
    support::settle(cx, |cx| view.read_with(cx, |view, _| !view.is_running()));
    assert!(view.read_with(
        cx,
        |view, _| matches!(&view.status, Status::Failed(error) if error.contains("409"))
    ));
    assert_eq!(
        posts(&fixture)
            .iter()
            .filter(|line| !line.contains("dryRun"))
            .count(),
        1
    );
}

#[::core::prelude::v1::test]
fn stopping_validation_keeps_the_manifest_for_review_and_creation() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (fixture, window, view) = open(cx);
    let created = Rc::new(Cell::new(0));
    let observed = created.clone();
    cx.update(|cx| {
        cx.subscribe(&view, move |_, event: &CreateEvent, _| {
            assert!(matches!(event, CreateEvent::Created(_)));
            observed.set(observed.get() + 1);
        })
        .detach();
    });
    let release = fixture.hold_next_create_response();
    click(cx, window, "validate-create-resource");
    support::settle(cx, |_| posts(&fixture).len() == 1);
    assert!(posts(&fixture)[0].contains("dryRun=All"));
    click(cx, window, "stop-create-request");
    assert!(view.read_with(cx, |view, cx| {
        !view.is_running() && view.editor.read(cx).value().as_ref() == DRAFT
    }));
    let _ = release.send(());
    click(cx, window, "confirm-create-resource");
    assert_eq!(posts(&fixture).len(), 1);
    click(cx, window, "confirm-yaml-review");
    support::settle(cx, |_| created.get() == 1);
    assert!(view.read_with(cx, |view, _| matches!(view.status, Status::Idle)));
    assert_eq!(posts(&fixture).len(), 2);
    assert_eq!(
        fixture.object("Ingress", "frontend")["spec"]["defaultBackend"]["service"]["name"],
        "web"
    );
}

#[::core::prelude::v1::test]
fn a_validation_timeout_allows_a_new_dry_run() {
    let cx = &mut support::context();
    let directory = tempfile::tempdir().unwrap();
    support::workspace(cx, directory.path());
    let (fixture, window, view) = open(cx);
    let release = fixture.hold_next_create_response();
    click(cx, window, "validate-create-resource");
    support::settle(cx, |_| posts(&fixture).len() == 1);
    cx.executor().advance_clock(REQUEST_TIMEOUT);
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| matches!(
        view.status,
        Status::TimedOut { dry_run: true }
    )));
    let _ = release.send(());
    click(cx, window, "validate-create-resource");
    support::settle(cx, |cx| {
        view.read_with(cx, |view, _| matches!(view.status, Status::Validated))
    });
    assert_eq!(posts(&fixture).len(), 2);
    assert!(
        posts(&fixture)
            .iter()
            .all(|line| line.contains("dryRun=All"))
    );
}
