//! Server-backed Can I and an explainable binding → role → rule view.
use crate::scroll::OverflowScrollbars as _;
use crate::{
    bridge::Bridge, copyable_text::copyable_text, detail::OwnerRequested, theme::BeaconTheme as _,
};
use beacon_kube::{
    ClusterSession, Kind, ObjectRef,
    rbac::{self, Grant, Identity, Query, Subject},
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, TitleBar, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::{collections::HashSet, sync::Arc};

mod picker;
mod presentation;
use picker::{Field, OpenPicker};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Check,
    Bindings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Allowed,
    Denied,
    Unknown,
}

#[derive(Clone)]
struct Verb {
    value: String,
    label: &'static str,
}
impl SelectItem for Verb {
    type Value = String;
    fn value(&self) -> &String {
        &self.value
    }
    fn title(&self) -> SharedString {
        let label = crate::i18n::text(self.label);
        if label.is_empty() || label.eq_ignore_ascii_case(&self.value) {
            return self.value.clone().into();
        }
        format!("{label} ({})", self.value).into()
    }
}
type Picker = Entity<SelectState<SearchableVec<Verb>>>;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Current,
    ServiceAccount,
    User,
    Group,
}
fn input(value: &str, placeholder: &str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| {
        let mut input = crate::i18n::input(placeholder.to_owned(), window, cx);
        input.set_value(value.to_owned(), window, cx);
        input
    })
}
#[derive(Clone)]
struct Resource {
    label: String,
    group: String,
    plural: String,
    value: String,
}
impl SelectItem for Resource {
    type Value = String;
    fn title(&self) -> SharedString {
        self.label.clone().into()
    }
    fn value(&self) -> &String {
        &self.value
    }
    fn matches(&self, query: &str) -> bool {
        self.label.to_lowercase().contains(&query.to_lowercase())
            || self.plural.to_lowercase().contains(&query.to_lowercase())
    }
}
pub(crate) struct Permissions {
    session: Arc<ClusterSession>,
    mode: Mode,
    page: Page,
    advanced: bool,
    expanded: HashSet<usize>,
    picker: Option<OpenPicker>,
    name: String,
    sa_namespace: String,
    groups: Vec<String>,
    namespace: String,
    subresource: String,
    object_name: String,
    search: Entity<InputState>,
    verb: Picker,
    resource: Entity<SelectState<SearchableVec<Resource>>>,
    resources: Vec<Resource>,
    identity: Option<Identity>,
    grants: Vec<Grant>,
    visible: Vec<usize>,
    list: ListState,
    errors: Vec<String>,
    answer: Option<(Decision, String)>,
    loading: bool,
    checking: bool,
    dirty: bool,
    _load: Option<Task<()>>,
    _query: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}
impl EventEmitter<OwnerRequested> for Permissions {}
impl Permissions {
    pub(crate) fn new(
        session: Arc<ClusterSession>,
        subject: Subject,
        query: Query,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (mode, name, sa_namespace, groups) = match subject {
            Subject::Current => (Mode::Current, String::new(), "default".into(), Vec::new()),
            Subject::ServiceAccount { namespace, name } => {
                (Mode::ServiceAccount, name, namespace, Vec::new())
            }
            Subject::User { name, groups } => (Mode::User, name, "default".into(), groups),
            Subject::Group(name) => (Mode::Group, name, "default".into(), Vec::new()),
        };
        let namespace = query.namespace.unwrap_or_default();
        let subresource = query.subresource;
        let object_name = query.name.unwrap_or_default();
        let advanced = !subresource.is_empty() || !object_name.is_empty();
        let search = input("", "Filter rules by verb, resource or binding", window, cx);
        let verb = cx.new(|cx| {
            let selected = if query.verb.is_empty() {
                "get"
            } else {
                &query.verb
            };
            let mut verbs: Vec<_> = [
                ("get", "Read one"),
                ("list", "List"),
                ("watch", "Watch"),
                ("create", "Create"),
                ("update", "Replace"),
                ("patch", "Modify fields"),
                ("delete", "Delete"),
                ("deletecollection", "Delete collection"),
                ("bind", "Bind role"),
                ("escalate", "Escalate privileges"),
                ("impersonate", "Impersonate"),
            ]
            .into_iter()
            .map(|(value, label)| Verb {
                value: value.to_owned(),
                label,
            })
            .collect();
            if !verbs.iter().any(|verb| verb.value == selected) {
                verbs.push(Verb {
                    value: selected.to_owned(),
                    label: "",
                });
            }
            let mut state =
                SelectState::new(SearchableVec::new(verbs), None, window, cx).searchable(true);
            state.set_selected_value(&selected.to_owned(), window, cx);
            state
        });
        let mut resources: Vec<_> = session
            .discovery()
            .kinds()
            .iter()
            .map(|kind| Resource {
                label: kind.display_name(),
                group: kind.resource.group.clone(),
                plural: kind.resource.plural.clone(),
                value: format!("{}/{}", kind.resource.group, kind.resource.plural),
            })
            .collect();
        let selected = format!("{}/{}", query.group, query.resource);
        if !query.resource.is_empty()
            && !resources.iter().any(|resource| resource.value == selected)
        {
            resources.push(Resource {
                label: format!("{} · {}", query.resource, query.group),
                group: query.group,
                plural: query.resource,
                value: selected.clone(),
            });
        }
        resources.sort_by(|a, b| a.label.cmp(&b.label));
        let resource = cx.new(|cx| {
            let mut state =
                SelectState::new(SearchableVec::new(resources.clone()), None, window, cx)
                    .searchable(true);
            if resources.iter().any(|r| r.value == selected) {
                state.set_selected_value(&selected, window, cx);
            }
            state
        });
        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(&search, |view, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                view.filter(cx);
            }
        }));
        subscriptions.push(cx.subscribe(
            &verb,
            |view, _, _: &SelectEvent<SearchableVec<Verb>>, cx| {
                view.answer = None;
                view._query = None;
                view.checking = false;
                cx.notify();
            },
        ));
        let mut previous_resource = resource.read(cx).selected_value().cloned();
        subscriptions.push(cx.subscribe(
            &resource,
            move |view, state, _: &SelectEvent<SearchableVec<Resource>>, cx| {
                let selected = state.read(cx).selected_value().cloned();
                if previous_resource == selected {
                    return;
                }
                previous_resource = selected;
                view.subresource.clear();
                view.object_name.clear();
                view.picker = None;
                view.answer = None;
                view._query = None;
                view.checking = false;
                cx.notify();
            },
        ));
        Self {
            session,
            mode,
            picker: None,
            page: Page::Check,
            advanced,
            expanded: HashSet::new(),
            name,
            sa_namespace,
            groups,
            namespace,
            subresource,
            object_name,
            search,
            verb,
            resource,
            resources,
            identity: None,
            grants: vec![],
            visible: vec![],
            list: ListState::new(0, ListAlignment::Top, px(140.)),
            errors: vec![],
            answer: None,
            loading: false,
            checking: false,
            dirty: true,
            _load: None,
            _query: None,
            _subscriptions: subscriptions,
        }
    }
    fn invalidate(&mut self, cx: &mut Context<Self>) {
        self._load = None;
        self._query = None;
        self.loading = false;
        self.checking = false;
        self.identity = None;
        self.expanded.clear();
        self.grants.clear();
        self.visible.clear();
        self.list.reset(0);
        self.answer = None;
        self.errors.clear();
        self.dirty = true;
        cx.notify();
    }
    fn subject(&self) -> Result<Subject, String> {
        let name = self.name.trim().to_string();
        if self.mode != Mode::Current && name.is_empty() {
            return Err("Enter the subject name.".into());
        }
        let ns = self.sa_namespace.trim().to_string();
        Ok(match self.mode {
            Mode::Current => Subject::Current,
            Mode::ServiceAccount => {
                if ns.is_empty() {
                    return Err("Enter the ServiceAccount namespace.".into());
                }
                Subject::ServiceAccount {
                    namespace: ns,
                    name,
                }
            }
            Mode::User => Subject::User {
                name,
                groups: self.groups.clone(),
            },
            Mode::Group => Subject::Group(name),
        })
    }
    fn query(&self, cx: &App) -> Result<Query, String> {
        let selected = self
            .resource
            .read(cx)
            .selected_value()
            .ok_or("Choose a resource.")?;
        let resource = self
            .resources
            .iter()
            .find(|resource| &resource.value == selected)
            .ok_or("Resource is no longer available.")?;
        let optional = |field: &str| {
            let value = field.trim().to_string();
            (!value.is_empty()).then_some(value)
        };
        Ok(Query {
            verb: self
                .verb
                .read(cx)
                .selected_value()
                .cloned()
                .ok_or("Choose a verb.")?,
            group: resource.group.clone(),
            resource: resource.plural.clone(),
            subresource: self.subresource.trim().into(),
            namespace: if self.cluster_scoped(cx) {
                None
            } else {
                optional(&self.namespace)
            },
            name: optional(&self.object_name),
        })
    }
    fn inspect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let subject = match self.subject() {
            Ok(subject) => subject,
            Err(error) => {
                self.errors = vec![crate::i18n::text(error).to_string()];
                cx.notify();
                return;
            }
        };
        let namespace = self.namespace.trim().to_string();
        let namespace = (!namespace.is_empty()).then_some(namespace);
        self._load = None;
        self.loading = true;
        self.errors.clear();
        self.expanded.clear();
        self.grants.clear();
        self.visible.clear();
        self.list.reset(0);
        self.identity = None;
        self.dirty = false;
        let session = self.session.clone();
        let task = Bridge::global(cx).run_cancellable(async move {
            let identity = match subject.identity() {
                Some(identity) => Ok(identity),
                None => rbac::current_identity(&session)
                    .await
                    .map_err(|error| error.user_message()),
            };
            let catalog = rbac::catalog(session, namespace).await;
            let grants = identity
                .as_ref()
                .map(|identity| rbac::grants(identity, &catalog.objects))
                .unwrap_or_default();
            (identity, catalog.errors, grants)
        });
        self._load = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.result().await;
            let _ = view.update(cx, |view, cx| {
                view.loading = false;
                match result {
                    Ok((identity, errors, grants)) => {
                        view.errors = errors;
                        match identity {
                            Ok(identity) => view.identity = Some(identity),
                            Err(error) => view.errors.push(
                                crate::i18n::message(
                                    "permissions.identity_error",
                                    &[("error", error)],
                                )
                                .to_string(),
                            ),
                        }
                        view.grants = grants;
                    }
                    Err(error) => view.errors.push(error.to_string()),
                }
                view.filter(cx);
            });
        }));
        cx.notify();
    }
    fn check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (subject, query) = match self
            .subject()
            .and_then(|subject| self.query(cx).map(|query| (subject, query)))
        {
            Ok(values) => values,
            Err(error) => {
                self.answer = Some((Decision::Unknown, crate::i18n::text(error).to_string()));
                cx.notify();
                return;
            }
        };
        self._query = None;
        self.checking = true;
        self.answer = None;
        let session = self.session.clone();
        let mut resource = query.resource.clone();
        if !query.group.is_empty() {
            resource.push_str(&format!(".{}", query.group));
        }
        if let Some(name) = &query.name {
            resource.push_str(&format!("/{name}"));
        }
        if !query.subresource.is_empty() {
            resource.push_str(&format!("/{}", query.subresource));
        }
        let scope = query
            .namespace
            .clone()
            .unwrap_or_else(|| crate::i18n::text("All namespaces / cluster scope").to_string());
        let description = format!("{} {} · {}", query.verb, resource, scope);
        let task = Bridge::global(cx).run_cancellable(async move {
            rbac::can_i(&session, &subject, &query)
                .await
                .map_err(|error| error.user_message())
        });
        self._query = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.result().await;
            let _ = view.update(cx, |view, cx| {
                view.checking = false;
                view.answer = Some(match result {
                    Ok(Ok(answer)) => {
                        let mut text = description;
                        if let Some(reason) = answer.reason.filter(|s| !s.is_empty()) {
                            text.push_str(&format!("\n{reason}"));
                        }
                        let incomplete = answer
                            .evaluation_error
                            .as_ref()
                            .is_some_and(|s| !s.is_empty());
                        if let Some(error) = answer.evaluation_error.filter(|s| !s.is_empty()) {
                            text.push('\n');
                            text.push_str(&crate::i18n::message(
                                "permissions.evaluation_error",
                                &[("error", error)],
                            ));
                        }
                        (
                            if answer.allowed {
                                Decision::Allowed
                            } else if incomplete && !answer.denied.unwrap_or(false) {
                                Decision::Unknown
                            } else {
                                Decision::Denied
                            },
                            text,
                        )
                    }
                    Ok(Err(error)) => (
                        Decision::Unknown,
                        crate::i18n::message(
                            "messages.permission_could_not_be_evaluated_error",
                            &[("error", (error).to_string())],
                        )
                        .to_string(),
                    ),
                    Err(error) => (Decision::Unknown, error.to_string()),
                });
                cx.notify();
            });
        }));
        cx.notify();
    }
    fn filter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_lowercase();
        self.visible = self
            .grants
            .iter()
            .enumerate()
            .filter(|(_, grant)| {
                format!(
                    "{} {} {} {} {}",
                    grant.binding_kind,
                    grant.binding,
                    grant.role_kind,
                    grant.role,
                    serde_json::to_string(&grant.rules).unwrap_or_default()
                )
                .to_lowercase()
                .contains(&query)
            })
            .map(|(i, _)| i)
            .collect();
        self.list.reset(self.visible.len());
        cx.notify();
    }
}
pub(crate) fn open(session: Arc<ClusterSession>, subject: Subject, query: Query, cx: &mut App) {
    cx.defer(move |cx| {
        let navigate = session.id().clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(900.), px(620.)),
                cx,
            ))),
            window_min_size: Some(size(px(680.), px(580.))),
            ..TitleBar::window_options()
        };
        if let Err(error) = cx.open_window(options, |window, cx| {
            crate::i18n::window_title("Beacon — Permissions", window, cx);
            let view = cx.new(|cx| Permissions::new(session, subject, query, window, cx));
            cx.subscribe(&view, move |_, event: &OwnerRequested, cx| {
                crate::app::navigate_resource(
                    &navigate,
                    event.kind.clone(),
                    event.target.clone(),
                    cx,
                )
            })
            .detach();
            window.activate_window();
            cx.new(|cx| gpui_kit::component::Root::new(view, window, cx))
        }) {
            tracing::error!(%error,"could not open permissions");
        }
    });
}
pub(crate) fn for_resource(
    session: Arc<ClusterSession>,
    kind: Arc<Kind>,
    target: ObjectRef,
    error: Option<&str>,
    verb: &str,
    cx: &mut App,
) {
    let subject = if kind.resource.group.is_empty() && kind.resource.kind == "ServiceAccount" {
        Subject::ServiceAccount {
            namespace: target.namespace.clone().unwrap_or_else(|| "default".into()),
            name: target.name.clone(),
        }
    } else {
        Subject::Current
    };
    let query = error.and_then(rbac::denial).unwrap_or(Query {
        verb: verb.into(),
        group: kind.resource.group.clone(),
        resource: kind.resource.plural.clone(),
        namespace: target.namespace.clone(),
        name: Some(target.name),
        ..Default::default()
    });
    open(session, subject, query, cx);
}

pub(crate) fn error_link(
    id: impl Into<ElementId>,
    session: Arc<ClusterSession>,
    error: &str,
    fallback: Query,
) -> Option<AnyElement> {
    if !error.contains("403") && !error.to_lowercase().contains("forbidden") {
        return None;
    }
    let query = rbac::denial(error).unwrap_or(fallback);
    Some(
        Button::new(id)
            .small()
            .ghost()
            .label(crate::i18n::text("View permissions"))
            .on_click(move |_, _, cx| open(session.clone(), Subject::Current, query.clone(), cx))
            .into_any_element(),
    )
}

#[cfg(all(test, feature = "ui-tests"))]
mod integration_tests;
