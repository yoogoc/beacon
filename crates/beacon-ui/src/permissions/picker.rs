//! Permission attributes can be proposed even when the connected user cannot list them.
use super::*;
use crate::i18n::{message, text};
use beacon_kube::{ApiResource, GroupVersionKind, search};
use gpui_kit::component::{
    IndexPath,
    list::{List, ListDelegate, ListEvent, ListItem, ListState as MenuState},
    popover::Popover,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    AccountNamespace,
    Account,
    Namespace,
    Object,
    Subresource,
    User,
    Group,
    Groups,
}
impl Field {
    fn label(self) -> &'static str {
        match self {
            Self::AccountNamespace => "Account namespace",
            Self::Account => "Account name",
            Self::Namespace => "Target namespace",
            Self::Object => "Resource name",
            Self::Subresource => "Subresource",
            Self::User => "User name",
            Self::Group => "Group name",
            Self::Groups => "Groups",
        }
    }
    fn empty(self) -> &'static str {
        match self {
            Self::Namespace => "All namespaces / cluster scope",
            Self::Object => "Any resource name",
            Self::Subresource => "Main resource",
            Self::Groups => "No groups",
            _ => "Select or enter a name",
        }
    }
    fn optional(self) -> bool {
        matches!(
            self,
            Self::Namespace | Self::Object | Self::Subresource | Self::Groups
        )
    }
}

#[derive(Clone)]
enum Choice {
    Clear,
    Name(String),
    Custom(String),
}

struct Names {
    field: Field,
    options: Vec<String>,
    selected: Vec<String>,
    query: String,
    rows: Vec<Choice>,
    loading: bool,
    errors: Vec<String>,
}
impl Names {
    fn filter(&mut self) {
        self.rows.clear();
        let query = self.query.trim();
        if query.is_empty() && self.field.optional() {
            self.rows.push(Choice::Clear);
        }
        let lower = query.to_lowercase();
        self.rows.extend(
            self.options
                .iter()
                .filter(|name| name.to_lowercase().contains(&lower))
                .cloned()
                .map(Choice::Name),
        );
        if !query.is_empty() && !self.options.iter().any(|v| v == query) {
            self.rows.push(Choice::Custom(query.to_owned()));
        }
    }
}

impl ListDelegate for Names {
    type Item = ListItem;
    fn items_count(&self, _: usize, _: &App) -> usize {
        self.rows.len()
    }
    fn render_item(
        &mut self,
        index: IndexPath,
        _: &mut Window,
        _: &mut Context<MenuState<Self>>,
    ) -> Option<ListItem> {
        let (label, checked) = match self.rows.get(index.row)? {
            Choice::Clear => (text(self.field.empty()), self.selected.is_empty()),
            Choice::Name(name) => (name.clone().into(), self.selected.contains(name)),
            Choice::Custom(name) => (
                message("permissions.use_value", &[("name", name.clone())]),
                false,
            ),
        };
        Some(
            ListItem::new(("permission-choice", index.row))
                .accessibility_label(label.clone())
                .confirmed(checked)
                .check_icon(gpui_kit::component::Icon::new(
                    gpui_kit::assets::IconName::Check,
                ))
                .child(div().truncate().child(label)),
        )
    }
    fn perform_search(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<MenuState<Self>>,
    ) -> Task<()> {
        self.query = query.to_owned();
        self.filter();
        cx.defer_in(window, |list, window, cx| {
            if list.selected_index().is_none() && !list.delegate().rows.is_empty() {
                list.set_selected_index(Some(IndexPath::default()), window, cx);
            }
        });
        Task::ready(())
    }
    fn set_selected_index(
        &mut self,
        _: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<MenuState<Self>>,
    ) {
    }
    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<MenuState<Self>>,
    ) -> impl IntoElement {
        div()
            .p_2()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(text(if self.loading {
                "Loading…"
            } else {
                "Type a name to use it."
            }))
    }
}
pub(super) struct OpenPicker {
    field: Field,
    list: Entity<MenuState<Names>>,
    _events: Subscription,
    _request: Task<()>,
}

impl Permissions {
    fn selected_kind(&self, cx: &App) -> Option<&Kind> {
        let value = self.resource.read(cx).selected_value()?;
        let resource = self.resources.iter().find(|r| &r.value == value)?;
        self.session
            .discovery()
            .kinds()
            .iter()
            .find(|k| k.resource.group == resource.group && k.resource.plural == resource.plural)
    }
    pub(super) fn cluster_scoped(&self, cx: &App) -> bool {
        self.selected_kind(cx).is_some_and(|kind| !kind.namespaced)
    }

    fn values(&self, field: Field) -> Vec<String> {
        let value = match field {
            Field::AccountNamespace => &self.sa_namespace,
            Field::Account | Field::User | Field::Group => &self.name,
            Field::Namespace => &self.namespace,
            Field::Object => &self.object_name,
            Field::Subresource => &self.subresource,
            Field::Groups => return self.groups.clone(),
        };
        (!value.is_empty())
            .then(|| value.clone())
            .into_iter()
            .collect()
    }

    fn choose(
        &mut self,
        field: Field,
        choice: Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = match &choice {
            Choice::Clear => String::new(),
            Choice::Custom(v) | Choice::Name(v) => v.clone(),
        };
        if field != Field::Groups {
            self.picker = None;
        }
        match field {
            Field::AccountNamespace => {
                if self.sa_namespace != value {
                    self.name.clear();
                }
                self.sa_namespace = value;
            }
            Field::Namespace => {
                if self.namespace != value && !self.cluster_scoped(cx) {
                    self.object_name.clear();
                }
                self.namespace = value;
            }
            Field::Groups => self.choose_groups(choice, window, cx),
            Field::Account | Field::Group | Field::User => self.name = value,
            Field::Object | Field::Subresource => {
                if field == Field::Object {
                    self.object_name = value;
                } else {
                    self.subresource = value;
                }
                self.answer = None;
                self.checking = false;
                self._query = None;
                cx.notify();
                return;
            }
        }
        self.invalidate(cx);
    }

    fn choose_groups(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        match choice {
            Choice::Clear => self.groups.clear(),
            Choice::Name(name) if self.groups.contains(&name) => self.groups.retain(|g| g != &name),
            Choice::Name(name) => self.groups.push(name),
            Choice::Custom(value) => {
                for group in value.split(',').map(str::trim).filter(|g| !g.is_empty()) {
                    if !self.groups.iter().any(|g| g == group) {
                        self.groups.push(group.to_owned());
                    }
                }
            }
        }
        if let Some(picker) = &self.picker {
            picker.list.update(cx, |list, cx| {
                let names = list.delegate_mut();
                names.selected.clone_from(&self.groups);
                names.options.extend(self.groups.iter().cloned());
                names.options.sort();
                names.options.dedup();
                list.set_query("", window, cx);
                list.focus(window, cx);
                cx.notify();
            });
        }
    }

    fn open_picker(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.values(field);
        let list = cx.new(|cx| {
            let mut names = Names {
                field,
                options: selected.clone(),
                selected,
                query: String::new(),
                rows: vec![],
                loading: true,
                errors: vec![],
            };
            names.filter();
            MenuState::new(names, window, cx).searchable(true)
        });
        let events = cx.subscribe_in(
            &list,
            window,
            move |view, sender, event: &ListEvent, window, cx| {
                if view.picker.as_ref().is_none_or(|p| p.list != *sender) {
                    return;
                }
                match event {
                    ListEvent::Confirm(ix) => {
                        if let Some(choice) = sender.read(cx).delegate().rows.get(ix.row).cloned() {
                            view.choose(field, choice, window, cx);
                        }
                    }
                    ListEvent::Cancel => {
                        view.picker = None;
                        cx.notify();
                    }
                    _ => {}
                }
            },
        );
        let session = self.session.clone();
        let kind = self.selected_kind(cx).cloned();
        let namespace = match field {
            Field::Account => Some(self.sa_namespace.clone()),
            _ => (!self.namespace.is_empty()).then(|| self.namespace.clone()),
        };
        let work = Bridge::global(cx).run_cancellable(load_names(session, field, kind, namespace));
        let menu = list.clone();
        let request = cx.spawn_in(window, async move |view, cx| {
            let (names, errors) = work
                .result()
                .await
                .unwrap_or_else(|error| (vec![], vec![error.to_string()]));
            let _ = menu.update_in(cx, |state, window, cx| {
                let names_list = state.delegate_mut();
                names_list.options = names;
                names_list
                    .options
                    .extend(names_list.selected.iter().cloned());
                names_list.options.sort();
                names_list.options.dedup();
                names_list.errors = errors;
                names_list.loading = false;
                names_list.filter();
                let selected = names_list
                    .rows
                    .iter()
                    .position(|r| matches!(r,Choice::Name(v) if names_list.selected.contains(v)))
                    .unwrap_or(0);
                let cursor = (!names_list.rows.is_empty()).then_some(IndexPath::new(selected));
                state.set_selected_index(cursor, window, cx);
                cx.notify();
            });
            let _ = view.update(cx, |_, cx| cx.notify());
        });
        self.picker = Some(OpenPicker {
            field,
            list: list.clone(),
            _events: events,
            _request: request,
        });
        list.update(cx, |list, cx| list.focus(window, cx));
        cx.notify();
    }

    pub(super) fn choice_field(&self, field: Field, cx: &Context<Self>) -> Div {
        let active = self.picker.as_ref().filter(|p| p.field == field);
        let cluster_scope =
            field == Field::Namespace && self.page == Page::Check && self.cluster_scoped(cx);
        let value = self.values(field).join(", ");
        let label = if cluster_scope {
            text("Cluster scope")
        } else if value.is_empty() {
            text(field.empty())
        } else {
            value.into()
        };
        let menu = active.map(|p| p.list.clone());
        let toggle = Popover::new(SharedString::from(format!("permission-popup-{field:?}")))
            .p_1()
            .open(active.is_some())
            .when_some(menu.as_ref(), |popup, list| {
                popup.track_focus(&list.read(cx).focus_handle(cx))
            })
            .on_open_change(cx.listener(move |view, open, window, cx| {
                if *open {
                    view.open_picker(field, window, cx);
                } else if view.picker.as_ref().is_some_and(|p| p.field == field) {
                    view.picker = None;
                    cx.notify();
                }
            }))
            .trigger_style(StyleRefinement::default().w_full())
            .trigger(
                Button::new(SharedString::from(format!("permission-pick-{field:?}")))
                    .outline()
                    .disabled(cluster_scope)
                    .w_full()
                    .dropdown_caret(true)
                    .accessibility_label(format!("{} · {label}", text(field.label())))
                    .child(div().flex_1().min_w_0().truncate().child(label)),
            )
            .content(move |_, _, cx| {
                let mut panel = v_flex().w(px(280.)).max_w_full().gap_1();
                if let Some(list) = &menu {
                    let names = list.read(cx).delegate();
                    if names.loading || !names.errors.is_empty() {
                        panel = panel.child(
                            div()
                                .px_2()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(text(if names.loading {
                                    "Loading…"
                                } else {
                                    "Some names could not be loaded. You can enter a name."
                                })),
                        );
                    }
                    panel = panel.child(
                        div()
                            .h(px((44. + 32. * names.rows.len() as f32).clamp(85., 208.)))
                            .child(
                                List::new(list)
                                    .small()
                                    .search_placeholder(text("Search or enter a name")),
                            ),
                    );
                }
                panel
            });
        super::presentation::field(field.label(), toggle, cx)
    }
}

async fn load_names(
    session: Arc<ClusterSession>,
    field: Field,
    kind: Option<Kind>,
    scope: Option<String>,
) -> (Vec<String>, Vec<String>) {
    let core = |kind, plural| {
        ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk("", "v1", kind), plural)
    };
    let (resource, scope) = match field {
        Field::AccountNamespace | Field::Namespace => (core("Namespace", "namespaces"), None),
        Field::Account => {
            if scope.as_deref().is_none_or(str::is_empty) {
                return Default::default();
            }
            (core("ServiceAccount", "serviceaccounts"), scope)
        }
        Field::Object => {
            let Some(kind) = kind else {
                return Default::default();
            };
            (kind.resource, if kind.namespaced { scope } else { None })
        }
        Field::Subresource => {
            return (
                kind.map(|k| session.discovery().subresources(&k).to_vec())
                    .unwrap_or_default(),
                vec![],
            );
        }
        Field::User | Field::Group | Field::Groups => {
            return rbac::binding_subject_names(
                session,
                scope,
                if field == Field::User {
                    "User"
                } else {
                    "Group"
                },
            )
            .await;
        }
    };
    match search::objects_in(&session, &resource, scope.as_deref()).await {
        Ok(objects) => (
            objects.into_iter().map(|o| o.reference.name).collect(),
            vec![],
        ),
        Err(error) => (vec![], vec![error.user_message()]),
    }
}
