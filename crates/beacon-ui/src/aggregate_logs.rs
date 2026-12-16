//! Live logs for every container in a selector, including new replicas.
use crate::i18n::{Choice, text};
use crate::scroll::OverflowScrollbars as _;
use crate::{
    bridge::{Bridge, drain_into},
    copyable_text::copyable_text,
    pod_tools::{LogCanvas, LogLineWidths},
};
use beacon_kube::{
    ClusterSession, Delta, LogBuffer, LogEvent, LogOptions, ResourceStore, WatchKey,
    aggregate_logs::Source, labels::LabelSelector,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::combobox::{Combobox, ComboboxEvent, ComboboxState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, TitleBar, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

const ALL: &str = "All containers";
/// Cap simultaneous pod log streams so a broad selector cannot open hundreds
/// of concurrent HTTP/2 streams against the API server.
const MAX_CONCURRENT_STREAMS: usize = 32;
/// Bounded concurrency for exporting aggregated logs.
const MAX_CONCURRENT_DOWNLOADS: usize = 4;
struct Running {
    restart: i64,
    _task: Task<()>,
}
pub(crate) struct AggregateLogs {
    session: Arc<ClusterSession>,
    namespaces: Vec<Option<String>>,
    selector: LabelSelector,
    labels: Entity<ComboboxState<SearchableVec<String>>>,
    label_load: Option<Task<()>>,
    label_errors: Vec<String>,
    list_errors: Vec<String>,
    search: Entity<InputState>,
    workbench: Entity<crate::log_workbench::LogWorkbench>,
    since: Option<beacon_columns::Timestamp>,
    until: Option<beacon_columns::Timestamp>,
    container: Entity<SelectState<SearchableVec<Choice>>>,
    container_names: Vec<String>,
    selected_container: Option<String>,
    pods: Vec<ResourceStore>,
    streams: BTreeMap<Source, Running>,
    errors: BTreeMap<Source, String>,
    logs: LogBuffer,
    display: Rc<RefCell<crate::pod_logs::Display>>,
    scroll: UniformListScrollHandle,
    wrapped: ListState,
    widths: LogLineWidths,
    wrap: bool,
    follow: bool,
    previous: bool,
    loading: usize,
    omitted_streams: usize,
    message: Option<String>,
    downloading: bool,
    _watches: Vec<Task<()>>,
    _download: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) fn open(
    session: Arc<ClusterSession>,
    namespaces: Vec<Option<String>>,
    selector: String,
    window: &mut Window,
    cx: &mut App,
) {
    let opened = open_window(session, namespaces, &selector, window, cx);
    let parent = window.window_handle();
    cx.spawn(async move |cx| {
        if let Err(error) = opened.await {
            let _ = parent.update(cx, |_, window, cx| {
                window.push_notification(error.to_string(), cx)
            });
        }
    })
    .detach();
}

fn open_window(
    session: Arc<ClusterSession>,
    namespaces: Vec<Option<String>>,
    selector: &str,
    parent: &Window,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<AggregateLogs>)>> {
    let selector = match LabelSelector::parse(selector) {
        Ok(selector) => selector,
        Err(error) => return Task::ready(Err(anyhow::Error::msg(error))),
    };
    let bounds = Bounds::centered(
        parent.display(cx).map(|display| display.id()),
        size(px(1160.), px(700.)),
        cx,
    );
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(640.), px(360.))),
            ..TitleBar::window_options()
        },
        cx,
        move |window, cx| {
            #[cfg(all(test, feature = "ui-tests"))]
            crate::feature_test_support::set_view_retention(window, false);
            crate::i18n::window_title(
                format!("Aggregated logs · {}", session.id().display_name()),
                window,
                cx,
            );
            window.activate_window();
            cx.new(|cx| AggregateLogs::new(session, namespaces, selector, window, cx))
        },
    )
}

impl AggregateLogs {
    fn new(
        session: Arc<ClusterSession>,
        namespaces: Vec<Option<String>>,
        selector: LabelSelector,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected = selector.choices();
        let labels = cx.new(|cx| {
            let mut state =
                ComboboxState::new(SearchableVec::new(selected.clone()), vec![], window, cx)
                    .multiple(true)
                    .searchable(true);
            state.set_selected_values(&selected, window, cx);
            state
        });
        let search = cx.new(|cx| crate::i18n::input("Search all logs", window, cx));
        let container = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(vec![Choice::label(ALL)]),
                None,
                window,
                cx,
            )
            .searchable(true)
        });
        container.update(cx, |state, cx| {
            state.set_selected_value(&ALL.to_owned(), window, cx)
        });
        let display: Rc<RefCell<crate::pod_logs::Display>> = Rc::default();
        let workbench =
            crate::log_workbench::LogWorkbench::new(display.clone(), search.clone(), window, cx);
        let mut view = AggregateLogs {
            session,
            namespaces,
            selector,
            labels: labels.clone(),
            label_load: None,
            label_errors: vec![],
            list_errors: vec![],
            search: search.clone(),
            container: container.clone(),
            container_names: vec![ALL.into()],
            selected_container: None,
            pods: vec![],
            streams: BTreeMap::new(),
            errors: BTreeMap::new(),
            logs: LogBuffer::new(),
            display,
            workbench: workbench.clone(),
            since: None,
            until: None,
            scroll: UniformListScrollHandle::new(),
            wrapped: ListState::new(0, ListAlignment::Top, px(300.)),
            widths: LogLineWidths::default(),
            wrap: false,
            follow: true,
            previous: false,
            loading: 0,
            omitted_streams: 0,
            message: None,
            downloading: false,
            _watches: vec![],
            _download: None,
            _subscriptions: vec![],
        };
        view._subscriptions
            .push(cx.subscribe(&search, |view, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    view.follow = false;
                    view.update_display(cx);
                    cx.notify();
                }
            }));
        view._subscriptions.push(cx.subscribe_in(
            &container,
            window,
            |view, _, event: &SelectEvent<SearchableVec<Choice>>, window, cx| {
                if let SelectEvent::Confirm(Some(name)) = event {
                    view.selected_container = (name != ALL).then(|| name.clone());
                    view.clear_logs(cx);
                    view.streams.clear();
                    view.sync(window, cx);
                }
            },
        ));
        view._subscriptions.push(cx.subscribe_in(
            &workbench,
            window,
            |view, _, event, window, cx| {
                match event {
                    crate::log_workbench::Changed::Filter => {
                        view.follow = false;
                        view.update_display(cx);
                    }
                    crate::log_workbench::Changed::Range(since, until) => {
                        view.since = *since;
                        view.until = *until;
                        view.clear_logs(cx);
                        view.streams.clear();
                        view.sync(window, cx);
                    }
                }
                cx.notify();
            },
        ));
        view._subscriptions.push(cx.subscribe_in(
            &labels,
            window,
            |view, _, event: &ComboboxEvent<SearchableVec<String>>, window, cx| {
                if let ComboboxEvent::Change(choices) = event {
                    match LabelSelector::from_choices(choices) {
                        Ok(selector) => {
                            view.selector = selector;
                            view.load(window, cx);
                        }
                        Err(error) => window.push_notification(error, cx),
                    }
                }
            },
        ));
        view.refresh_labels(window, cx);
        view.load(window, cx);
        view
    }

    fn refresh_labels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let namespaces = self.namespaces.clone();
        let listing = Bridge::global(cx).run_cancellable(async move {
            let mut choices = BTreeSet::new();
            let mut errors = Vec::new();
            let pods = beacon_kube::resources::pod();
            for namespace in namespaces {
                match beacon_kube::search::objects_in(&session, &pods, namespace.as_deref()).await {
                    Ok(objects) => choices.extend(
                        objects
                            .into_iter()
                            .flat_map(|o| o.labels)
                            .map(|(key, value)| format!("{key}={value}")),
                    ),
                    Err(error) => errors.push(error.user_message()),
                }
            }
            (choices, errors)
        });
        self.label_load = Some(cx.spawn_in(window, async move |view, cx| {
            let (mut choices, errors) = listing
                .result()
                .await
                .unwrap_or_else(|e| (BTreeSet::new(), vec![e.to_string()]));
            let _ = view.update_in(cx, |view, window, cx| {
                view.label_load = None;
                view.label_errors = errors;
                view.labels.update(cx, |state, cx| {
                    let selected = state.selected_values();
                    let query = state.query(cx);
                    choices.extend(selected.iter().cloned());
                    state.set_items(
                        SearchableVec::new(choices.into_iter().collect::<Vec<_>>()),
                        window,
                        cx,
                    );
                    state.set_selected_values(&selected, window, cx);
                    if !query.is_empty() {
                        state.set_query(query, window, cx);
                    }
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn clear_logs(&mut self, cx: &mut Context<Self>) {
        self.workbench
            .read(cx)
            .line_preview
            .clone()
            .update(cx, |view, cx| view.close(cx));
        self.logs.clear();
        self.display.borrow_mut().reset_stream();
        self.widths = LogLineWidths::default();
        self.scroll = UniformListScrollHandle::new();
        self.wrapped.reset(0);
        self.errors.clear();
    }
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._watches.clear();
        self.streams.clear();
        self.omitted_streams = 0;
        self.clear_logs(cx);
        self.message = None;
        self.list_errors.clear();
        self.pods = self
            .namespaces
            .iter()
            .map(|_| ResourceStore::new())
            .collect();
        self.loading = 0;
        if self.selector.is_empty() {
            self.sync(window, cx);
            cx.notify();
            return;
        }
        let query = self.selector.to_string();
        self.loading = self.namespaces.len();
        for (index, namespace) in self.namespaces.clone().into_iter().enumerate() {
            let mut key = WatchKey::all(beacon_kube::resources::pod()).in_namespace(namespace);
            key.labels = Some(query.clone());
            let mut scope_settled = false;
            let mut last_error: Option<String> = None;
            self._watches.push(drain_into(
                cx,
                self.session.subscribe(key),
                move |view, batch, window, cx| {
                    let mut status_changed = false;
                    for delta in &batch {
                        match delta {
                            Delta::Reset(_) => {
                                if !scope_settled {
                                    scope_settled = true;
                                    view.loading = view.loading.saturating_sub(1);
                                }
                                if let Some(previous) = last_error.take()
                                    && let Some(pos) =
                                        view.list_errors.iter().position(|e| e == &previous)
                                {
                                    view.list_errors.remove(pos);
                                }
                                status_changed = true;
                            }
                            Delta::Error(error) => {
                                if !scope_settled {
                                    scope_settled = true;
                                    view.loading = view.loading.saturating_sub(1);
                                }
                                if last_error.as_deref() != Some(error.as_str()) {
                                    if let Some(previous) = last_error.replace(error.clone())
                                        && let Some(pos) =
                                            view.list_errors.iter().position(|e| e == &previous)
                                    {
                                        view.list_errors.remove(pos);
                                    }
                                    view.list_errors.push(error.clone());
                                }
                                status_changed = true;
                            }
                            _ => {}
                        }
                    }
                    if view.pods[index].apply_batch(batch) || status_changed {
                        view.sync(window, cx);
                        cx.notify();
                    }
                },
                window,
            ));
        }
        cx.notify();
    }
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let all = beacon_kube::aggregate_logs::sources(
            self.pods
                .iter()
                .flat_map(|store| store.iter().map(|(_, pod)| pod)),
            None,
        );
        let mut names = vec![ALL.to_owned()];
        names.extend(all.keys().map(|source| source.container.clone()));
        if self.loading > 0 {
            names.extend(self.selected_container.iter().cloned());
        }
        names[1..].sort();
        names.dedup();
        if self
            .selected_container
            .as_ref()
            .is_some_and(|name| !names.contains(name))
        {
            self.selected_container = None;
        }
        if names != self.container_names {
            self.container_names = names.clone();
            let selected = self
                .selected_container
                .clone()
                .unwrap_or_else(|| ALL.into());
            self.container.update(cx, |state, cx| {
                let mut items = vec![Choice::label(ALL)];
                items.extend(names.into_iter().skip(1).map(Choice::raw));
                state.set_items(SearchableVec::new(items), window, cx);
                state.set_selected_value(&selected, window, cx);
            });
        }
        let desired = beacon_kube::aggregate_logs::sources(
            self.pods
                .iter()
                .flat_map(|store| store.iter().map(|(_, pod)| pod)),
            self.selected_container.as_deref(),
        );
        let desired_count = desired.len();
        self.streams
            .retain(|source, running| desired.get(source) == Some(&running.restart));
        self.errors.retain(|source, _| desired.contains_key(source));
        for (source, restart) in desired {
            if self.streams.contains_key(&source) {
                continue;
            }
            if self.streams.len() >= MAX_CONCURRENT_STREAMS {
                break;
            }
            let stream = self.session.follow_logs(
                source.namespace.clone(),
                source.pod.clone(),
                LogOptions {
                    container: Some(source.container.clone()),
                    timestamps: true,
                    previous: self.previous,
                    since_time: self.since,
                    until_time: self.until,
                },
            );
            let identity = source.clone();
            let task = drain_into(
                cx,
                stream,
                move |view, event, _, cx| {
                    match event {
                        LogEvent::Waiting | LogEvent::Opened => {
                            view.errors.remove(&identity);
                        }
                        LogEvent::Lines(lines) => {
                            let tail = view.follow && view.at_tail();
                            view.logs.extend(
                                lines
                                    .into_iter()
                                    .map(|line| format!("{} {line}", identity.prefix())),
                            );
                            view.update_display(cx);
                            if tail {
                                view.latest();
                            }
                            view.errors.remove(&identity);
                        }
                        LogEvent::Failed(error) => {
                            view.errors.insert(identity.clone(), error);
                        }
                        LogEvent::Closed
                        | LogEvent::History { .. }
                        | LogEvent::HistoryFailed(_) => {}
                    }
                    cx.notify();
                },
                window,
            );
            self.streams.insert(
                source,
                Running {
                    restart,
                    _task: task,
                },
            );
        }
        self.omitted_streams = desired_count.saturating_sub(self.streams.len());
        cx.notify();
    }
    fn at_tail(&self) -> bool {
        if self.wrap {
            return self.wrapped.is_following_tail();
        }
        let handle = self.scroll.0.borrow();
        let offset = handle.base_handle.offset().y;
        let maximum = handle.base_handle.max_offset().y;
        maximum + offset <= px(24.)
    }
    fn latest(&self) {
        let count = self.display.borrow().rows.len();
        if count > 0 {
            self.scroll
                .scroll_to_item(count - 1, ScrollStrategy::Bottom);
            self.wrapped.scroll_to_end();
        }
    }
    fn update_display(&mut self, cx: &mut App) {
        let filter = self.workbench.read(cx).filter(cx);
        let change = self.display.borrow_mut().update_with(&self.logs, &filter);
        self.workbench.update(cx, |view, cx| view.refresh(cx));
        if change.reset {
            self.scroll = UniformListScrollHandle::new();
            self.wrapped.reset(self.display.borrow().rows.len());
        } else {
            if change.removed > 0 || change.prepended > 0 {
                self.wrapped.splice(0..change.removed, change.prepended);
            }
            if change.added > 0 {
                let count = self.wrapped.item_count();
                self.wrapped.splice(count..count, change.added);
            }
        }
    }
    fn download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.downloading {
            return;
        }
        let sources: Vec<_> = self.streams.keys().cloned().collect();
        if sources.is_empty() {
            return;
        }
        let choosing = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a folder for aggregated logs".into()),
        });
        let bridge = Bridge::global(cx).clone();
        let session = self.session.clone();
        let previous = self.previous;
        let since_time = self.since;
        let until_time = self.until;
        self.downloading = true;
        self.message = Some("Choose a download folder…".into());
        self._download = Some(cx.spawn_in(window, async move |this, cx| {
            let folder = match choosing.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => paths[0].clone(),
                Ok(Ok(_)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.downloading = false;
                        view.message = Some("Download cancelled.".into());
                        cx.notify();
                    });
                    return;
                }
                other => {
                    let _ = this.update(cx, |view, cx| {
                        view.downloading = false;
                        view.message = Some(
                            crate::i18n::message(
                                "messages.could_not_choose_a_folder_other",
                                &[("other", format!("{:?}", other))],
                            )
                            .to_string(),
                        );
                        cx.notify();
                    });
                    return;
                }
            };
            let directory = folder.join(format!(
                "Beacon-logs-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
            ));
            let destination = directory.clone();
            let _ = this.update(cx, |view, cx| {
                view.message = Some("Downloading complete available logs for each source…".into());
                cx.notify();
            });
            let downloading = bridge.run_cancellable(async move {
                tokio::fs::create_dir(&destination)
                    .await
                    .map_err(|error| error.to_string())?;
                use futures::stream::{self, StreamExt as _};
                let results: Vec<_> = stream::iter(sources)
                    .map(|source| {
                        let session = session.clone();
                        let destination = destination.clone();
                        async move {
                            let path = destination.join(format!(
                                "{}_{}_{}_{}.log",
                                source.namespace, source.pod, source.container, source.uid
                            ));
                            let options = LogOptions {
                                container: Some(source.container.clone()),
                                previous,
                                timestamps: true,
                                since_time,
                                until_time,
                            };
                            session
                                .download_logs(
                                    source.namespace.clone(),
                                    source.pod.clone(),
                                    options,
                                    path,
                                )
                                .await
                                .map_err(|error| format!("{} {error}", source.prefix()))
                        }
                    })
                    .buffer_unordered(MAX_CONCURRENT_DOWNLOADS)
                    .collect()
                    .await;
                let mut failures = Vec::new();
                let mut count = 0;
                for result in results {
                    match result {
                        Ok(_) => count += 1,
                        Err(error) => failures.push(error),
                    }
                }
                Ok::<_, String>((count, failures))
            });
            let result = downloading.result().await;
            let _ = this.update(cx, |view, cx| {
                view.downloading = false;
                view.message = Some(match result {
                    Ok(Ok((count, failures))) => crate::i18n::message(
                        "messages.saved_count_files_to",
                        &[
                            ("count", (count).to_string()),
                            ("value0", (directory.display()).to_string()),
                            (
                                "value1",
                                (if failures.is_empty() {
                                    String::new()
                                } else {
                                    format!("\n{}", failures.join("\n"))
                                })
                                .to_string(),
                            ),
                        ],
                    )
                    .to_string(),
                    Ok(Err(error)) => error,
                    Err(error) => error.to_string(),
                });
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl AggregateLogs {
    fn label_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let labels_loading = self.label_load.is_some();
        let labels = self.labels.downgrade();
        h_flex()
            .gap_2()
            .child(div().text_sm().child(text("Pod labels")))
            .child(
                div()
                    .id("aggregate-labels")
                    .test_support()
                    .h(px(28.))
                    .w(px(432.))
                    .min_w_0()
                    .child(
                        Combobox::new(&self.labels)
                            .w_full()
                            .small()
                            .when(!self.selector.is_empty(), |combo| {
                                combo.footer(move |_, _| {
                                    let labels = labels.clone();
                                    Button::new("aggregate-clear-labels")
                                        .ghost()
                                        .small()
                                        .label(text("Clear selection"))
                                        .on_click(move |_, _, cx| {
                                            let _ = labels
                                                .update(cx, |state, cx| state.clear_selection(cx));
                                        })
                                })
                            })
                            .placeholder(text("Select Pod labels"))
                            .search_placeholder(text("Search Pod labels"))
                            .check_icon(IconName::Check)
                            .empty(move |_, cx| {
                                div()
                                    .p_2()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text(if labels_loading {
                                        "Loading…"
                                    } else {
                                        "No matching labels."
                                    }))
                            }),
                    ),
            )
            .child(
                Button::new("aggregate-refresh-labels")
                    .small()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .tooltip(text("Refresh Pod labels"))
                    .accessibility_label(text("Refresh Pod labels"))
                    .disabled(labels_loading)
                    .on_click(cx.listener(|view, _, window, cx| view.refresh_labels(window, cx))),
            )
    }
}

impl Render for AggregateLogs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = LogCanvas {
            workbench: Some(self.workbench.clone()),
            display: self.display.clone(),
            wrap: self.wrap,
            wrapped: &self.wrapped,
            unwrapped: &self.scroll,
            widths: &mut self.widths,
        }
        .render(window, cx);
        let controls = v_flex().px_3().py_2().gap_2().flex_shrink_0()
            .child(self.label_picker(cx))
            .child(h_flex().id("aggregate-log-toolbar").w_full().overflow_x_scrollbar().gap_2().flex_shrink_0()
                .child(div().w(px(210.)).flex_shrink_0().child(Select::new(&self.container).small().title_prefix(crate::i18n::text("Container: "))))
                .child(div().w(px(180.)).flex_shrink_0().child(Input::new(&self.search).small()))
                .child(Button::new("aggregate-pause").small().ghost().label(crate::i18n::text(if self.follow { "Pause follow" } else { "Resume follow" })).on_click(cx.listener(|view, _, _, cx| { view.follow = !view.follow; if view.follow { view.latest(); } cx.notify(); })))
                .child(Button::new("aggregate-latest").small().ghost().label(crate::i18n::text("Latest")).on_click(cx.listener(|view, _, _, cx| { view.follow = true; view.latest(); cx.notify(); })))
                .child(Button::new("aggregate-wrap").small().ghost().label(crate::i18n::text("Wrap")).on_click(cx.listener(|view, _, _, cx| { view.wrap = !view.wrap; if view.follow { view.latest(); } cx.notify(); })))
                .child(Button::new("aggregate-previous").small().ghost().selected(self.previous).label(text("Previous")).on_click(cx.listener(|view, _, window, cx| { view.previous = !view.previous; view.clear_logs(cx); view.streams.clear(); view.sync(window, cx); })))
                .child(Button::new("aggregate-copy").small().ghost().label(crate::i18n::text("Copy")).tooltip(crate::i18n::text("Copy matching retained raw lines; field projection does not remove original data")).on_click(cx.listener(|view, _, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(view.display.borrow().text())))))
                .child(Button::new("aggregate-download").small().ghost().label(crate::i18n::text("Export all…")).tooltip(crate::i18n::text("Download complete available logs for every current source; active time bounds apply")).disabled(self.downloading || self.streams.is_empty()).on_click(cx.listener(|view, _, window, cx| view.download(window, cx))))
                .when(self.downloading, |bar| bar.child(Button::new("aggregate-cancel-download").small().ghost().label(crate::i18n::text("Cancel download")).on_click(cx.listener(|view, _, _, cx| { view._download = None; view.downloading = false; view.message = Some("Download cancelled. Completed files remain in the selected folder.".into()); cx.notify(); }))))
                .child(div().whitespace_nowrap().text_sm().child(crate::i18n::message("messages.pods_sources_lines_dropped", &[("value0", (self.pods.iter().map(ResourceStore::len).sum::<usize>()).to_string()), ("value1", (self.streams.len()).to_string()), ("value2", (self.display.borrow().rows.len()).to_string()), ("value3", (self.logs.dropped()).to_string())]).to_string())))
            .child(self.workbench.clone());
        v_flex()
            .id("aggregate-logs-window")
            .test_support()
            .size_full()
            .min_size_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(|_: &crate::app::CloseTab, window, _| window.remove_window())
            .child(
                TitleBar::new().child(
                    h_flex().gap_2().child(text("Aggregated logs")).child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.session.id().display_name().to_owned()),
                    ),
                ),
            )
            .child(controls)
            .children(
                self.label_errors
                    .iter()
                    .enumerate()
                    .map(|(ix, error)| copyable_text(("label-load-error", ix), error.clone())),
            )
            .children(
                self.list_errors
                    .iter()
                    .enumerate()
                    .map(|(ix, error)| copyable_text(("aggregate-list-error", ix), error.clone())),
            )
            .when(
                !self.list_errors.is_empty() || !self.errors.is_empty(),
                |view| {
                    view.child(
                        Button::new("aggregate-retry")
                            .small()
                            .label(text("Retry"))
                            .on_click(cx.listener(|view, _, window, cx| view.load(window, cx))),
                    )
                },
            )
            .when(
                !self.selector.is_empty()
                    && self.loading == 0
                    && self.list_errors.is_empty()
                    && self.pods.iter().all(ResourceStore::is_empty),
                |view| {
                    view.child(
                        div()
                            .px_3()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(text("No matching Pods")),
                    )
                },
            )
            .children(
                self.message
                    .as_ref()
                    .map(|message| copyable_text("aggregate-message", message.clone())),
            )
            .when(self.loading > 0, |view| {
                view.child(crate::i18n::text("Loading matching Pods…"))
            })
            .when(self.omitted_streams > 0, |view| {
                let shown = self.streams.len();
                let total = shown + self.omitted_streams;
                view.child(
                    div()
                        .id("aggregate-stream-limit")
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(
                            crate::i18n::message(
                                "messages.aggregate_stream_limit",
                                &[
                                    ("shown", shown.to_string()),
                                    ("total", total.to_string()),
                                    ("limit", MAX_CONCURRENT_STREAMS.to_string()),
                                ],
                            )
                            .to_string(),
                        ),
                )
            })
            .children(
                self.errors
                    .iter()
                    .enumerate()
                    .map(|(index, (source, error))| {
                        copyable_text(
                            ("aggregate-stream-error", index),
                            format!("{} {error}", source.prefix()),
                        )
                    }),
            )
            .child(if self.selector.is_empty() {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text("Select Pod labels above to start streaming logs."))
                    .into_any_element()
            } else {
                div().flex_1().min_size_0().child(body).into_any_element()
            })
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod integration_tests {
    use super::*;
    use crate::feature_test_support as support;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn searched_labels_change_streams_immediately_in_a_separate_window() {
        let cx = &mut support::context();
        let pods = [("frontend","web","prod"),("worker","api","dev"),("scheduler","api","prod")]
            .map(|(name,app,env)| json!({"apiVersion":"v1","kind":"Pod",
                "metadata":{"name":name,"uid":name,"namespace":"team","labels":{"app":app,"env":env}},
                "spec":{"containers":[{"name":"main"}]},"status":{"containerStatuses":[{"name":"main","state":{"running":{}}}]}}));
        let (_fixture, session) = support::fixture(cx, "logs-picker", pods.to_vec());
        let parent = support::window(cx);
        let opened = cx
            .update_window(parent, |_, w, cx| {
                open_window(session, vec![Some("team".into())], "", w, cx)
            })
            .unwrap();
        let (logs_window, view) = cx.foreground_executor().block_test(opened).unwrap();
        assert_ne!(parent, logs_window);
        support::settle(cx, |cx| {
            view.read_with(cx, |v, _| v.label_load.is_none() && v.streams.is_empty())
        });
        cx.update_window(logs_window, |_, w, cx| {
            w.render_frame(cx);
            w.click("aggregate-labels", cx);
        })
        .unwrap();
        let select = |cx: &mut TestAppContext, label: &str| {
            cx.update_window(logs_window, |_, w, cx| {
                w.press("secondary-a", cx);
                w.input(label, cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(logs_window, |_, w, cx| {
                w.render_frame(cx);
                w.press("down", cx);
                w.press("enter", cx);
            })
            .unwrap();
        };
        for (label, count) in [
            ("app=web", 1),
            ("app=api", 3),
            ("env=prod", 2),
            ("app=web", 1),
        ] {
            select(cx, label);
            support::settle(cx, |cx| {
                view.read_with(cx, |v, _| {
                    v.loading == 0 && v.logs.len() == count && v.streams.len() == count
                })
            });
        }
        assert!(view.read_with(cx, |v, _| {
            v.logs.to_text().contains("[team/scheduler:main]")
        }));
        cx.update_window(logs_window, |_, w, cx| {
            w.click("aggregate-clear-labels", cx)
        })
        .unwrap();
        support::settle(cx, |cx| {
            view.read_with(cx, |v, _| {
                v.selector.is_empty()
                    && v.streams.is_empty()
                    && v.logs.is_empty()
                    && v._watches.is_empty()
            })
        });
        cx.update_window(logs_window, |_, w, _| w.remove_window())
            .unwrap();
        cx.update_window(parent, |_, w, cx| {
            w.render_frame(cx);
            assert!(w.try_find("aggregate-logs-window").is_none());
        })
        .unwrap();
    }
    #[::core::prelude::v1::test]
    fn structured_filters_inspect_source_and_ranges_reach_every_aggregate_stream() {
        let cx = &mut support::context();
        let pod = json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":"web","namespace":"default","uid":"aggregate-structured","labels":{"app":"web"}},"spec":{"containers":[{"name":"app"},{"name":"sidecar"}]},"status":{"containerStatuses":[{"name":"app","state":{"running":{}}},{"name":"sidecar","state":{"running":{}}}]}});
        let (fixture, session) = support::fixture(cx, "structured-aggregate", vec![pod]);
        let window = support::window(cx);
        let opened = cx
            .update_window(window, |_, window, cx| {
                open_window(session, vec![Some("default".into())], "app=web", window, cx)
            })
            .unwrap();
        let (window, view) = cx.foreground_executor().block_test(opened).unwrap();
        support::settle(cx, |cx| view.read_with(cx, |view, _| view.logs.len() == 2));
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| { view.logs.extend(["[default/web:app] 2026-10-10T10:00:00Z {\"level\":\"error\",\"msg\":\"failed\"}", "[default/web:sidecar] 2026-10-10T10:00:01Z level=info msg=ready"].map(str::to_string)); view.update_display(cx); });
            window.render_frame(cx); window.click("log-level-Error", cx); window.render_frame(cx);
        }).unwrap();
        assert_eq!(
            view.read_with(cx, |view, _| view.display.borrow().rows.len()),
            1
        );
        assert_eq!(
            view.read_with(cx, |view, _| view.display.borrow().rows[0]
                .record
                .source
                .clone())
                .as_deref(),
            Some("default/web:app")
        );
        cx.update_window(window, |_, _, cx| {
            let workbench = view.read(cx).workbench.clone();
            workbench.update(cx, |_, cx| {
                cx.emit(crate::log_workbench::Changed::Range(
                    Some("2026-10-09T00:00:00Z".parse().unwrap()),
                    Some("2026-10-11T00:00:00Z".parse().unwrap()),
                ))
            });
        })
        .unwrap();
        support::settle(cx, |_| {
            fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(uri, _)| uri.contains("sinceTime"))
                .count()
                == 2
        });
        assert_eq!(view.read_with(cx, |view, _| view.streams.len()), 2);
    }

    #[::core::prelude::v1::test]
    fn matching_new_pods_and_restarted_containers_join_live_logs() {
        let cx = &mut support::context();
        let pod = json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":"web-1","namespace":"default","uid":"one","resourceVersion":"1","labels":{"app":"web"}},"spec":{"containers":[{"name":"app","image":"busybox"}]},"status":{"phase":"Running","containerStatuses":[{"name":"app","restartCount":0,"state":{"running":{}}}]}});
        let (fixture, session) = support::fixture(cx, "aggregate-fixture", vec![pod.clone()]);
        let window = support::window(cx);
        let opened = cx
            .update_window(window, |_, window, cx| {
                open_window(session, vec![Some("default".into())], "app=web", window, cx)
            })
            .unwrap();
        let (window, view) = cx.foreground_executor().block_test(opened).unwrap();
        support::settle(cx, |cx| {
            view.read_with(cx, |view, _| view.logs.len() == 1) && fixture.watchers() > 0
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("aggregate-download").visible());
            window.click("aggregate-pause", cx);
        })
        .unwrap();
        assert!(!view.read_with(cx, |view, _| view.follow));
        let mut next = pod.clone();
        next["metadata"]["name"] = json!("web-2");
        next["metadata"]["uid"] = json!("two");
        fixture.put(next);
        support::settle(cx, |cx| {
            view.read_with(cx, |view, _| {
                view.streams.len() == 2 && view.logs.len() == 2
            })
        });
        let mut restart = pod;
        restart["metadata"]["resourceVersion"] = json!("2");
        restart["status"]["containerStatuses"][0]["restartCount"] = json!(1);
        fixture.put(restart);
        support::settle(cx, |cx| view.read_with(cx, |view, _| view.logs.len() == 3));
        let logs = view.read_with(cx, |view, _| view.logs.to_text());
        assert!(logs.contains("[default/web-1:app]"));
        assert!(logs.contains("[default/web-2:app]"));
        cx.update_window(window, |_, window, cx| {
            window.click("aggregate-wrap", cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert!(view.read_with(cx, |view, _| view.wrap));
        // The downloaded snapshot includes all sources, independent of search.
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.search
                    .update(cx, |input, cx| input.set_value("no-match", window, cx))
            });
            window.render_frame(cx);
            window.click("aggregate-download", cx);
        })
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().to_owned();
        cx.simulate_path_prompt_response(move |options| {
            assert!(options.directories && !options.files && !options.multiple);
            Some(vec![destination])
        });
        support::settle(cx, |cx| view.read_with(cx, |view, _| !view.downloading));
        let output = std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let files = std::fs::read_dir(output)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 2);
        for file in files {
            assert!(
                std::fs::read_to_string(file)
                    .unwrap()
                    .contains("fixture log")
            );
        }
    }
}
