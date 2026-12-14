//! The root view: the tabs, the chrome around them, and the connections.
//!
//! Everything cluster-shaped lives in [`ClusterView`]. What is here is the part
//! that exists before, between and around connections -- which contexts there
//! are, which tabs are open on them, and what went wrong if one failed.
//!
//! A tab is a view into one cluster. Several tabs may point at the same
//! cluster, and each has its own kind, namespace, filter and detail panel, so
//! "Pods here and Deployments there" is two tabs rather than two windows.
//! What a tab does *not* own is the connection: [`ClusterSession`] is keyed by
//! cluster in the shared connection registry, so a second tab on a cluster
//! costs a view and nothing else.

use crate::scroll::OverflowScrollbars as _;
use crate::shortcuts::platform_key;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::Arc,
};

use beacon_kube::{
    ClusterId, ClusterSession, Kind,
    config::{ContextEntry, Contexts},
};
use gpui_kit::base::{Button as StatusButton, Tab as TabItem, Tabs};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::sidebar::{Sidebar, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, TitleBar, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_logs;
use crate::cluster::{ClusterView, Mode, NavigationChanged, OverviewRequested, ResourceRequested};
use crate::connections::{Connections, SharedConnections};
use crate::copyable_text::{copy_item, copyable_text};
use crate::palette::{self, Choice, Palette, PaletteEvent};
use crate::theme::{BeaconTheme as _, Tone, toggle_mode};
use crate::workspace::{Direction, Node, Pane, PaneId, Workspace};
use gpui_kit::base::ElementExt as _;

mod cluster_export;

gpui_kit::actions!(
    beacon,
    [
        TogglePalette,
        GlobalSearch,
        OpenAppLogs,
        OpenShortcuts,
        OpenPrivacyPolicy,
        OpenSettings,
        OpenKubeconfigSources,
        CheckForUpdates,
        Quit,
        NewTab,
        CloseTab,
        NextTab,
        PreviousTab,
        SplitRight,
        SplitDown,
        DetachTab,
        MergeToMain,
        CloseDetail
    ]
);

fn application_menu() -> impl IntoElement {
    // Block the caption hitbox around the entire popover trigger. Occluding
    // only its Button hides the parent mouse-down handler that opens the menu.
    div().id("application-menu-controls").occlude().child(
        Button::new("view-menu")
            .ghost()
            .small()
            .label(crate::i18n::text("Menu"))
            .dropdown_menu(|menu, _, _| {
                menu.menu(crate::i18n::text("Settings…"), Box::new(OpenSettings))
                    .menu(
                        crate::i18n::text("Search & favorites…"),
                        Box::new(GlobalSearch),
                    )
                    .menu(
                        crate::i18n::text("Kubeconfig sources…"),
                        Box::new(OpenKubeconfigSources),
                    )
                    .menu(
                        crate::i18n::text("Check for updates…"),
                        Box::new(CheckForUpdates),
                    )
                    .menu(crate::i18n::text("App logs"), Box::new(OpenAppLogs))
                    .menu(
                        crate::i18n::text("Keyboard shortcuts"),
                        Box::new(OpenShortcuts),
                    )
                    .menu(
                        crate::i18n::text("Privacy policy"),
                        Box::new(OpenPrivacyPolicy),
                    )
            }),
    )
}

pub(crate) fn rebuild_menus(cx: &mut App) {
    let _ = &cx;
    #[cfg(target_os = "macos")]
    cx.set_menus([
        Menu::new("Beacon").items([
            MenuItem::action(crate::i18n::text("Settings…"), OpenSettings),
            MenuItem::action(
                crate::i18n::text("Kubeconfig sources…"),
                OpenKubeconfigSources,
            ),
            MenuItem::action(crate::i18n::text("Check for updates…"), CheckForUpdates),
            MenuItem::separator(),
            MenuItem::os_submenu(crate::i18n::text("Services"), SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(crate::i18n::text("Quit Beacon"), Quit),
        ]),
        Menu::new(crate::i18n::text("File"))
            .items([MenuItem::action(crate::i18n::text("Close"), CloseTab)]),
        Menu::new(crate::i18n::text("View")).items([
            MenuItem::action(crate::i18n::text("Search & favorites…"), GlobalSearch),
            MenuItem::action(crate::i18n::text("Split right"), SplitRight),
            MenuItem::action(crate::i18n::text("Split down"), SplitDown),
            MenuItem::action(crate::i18n::text("Move tab to new window"), DetachTab),
            MenuItem::action(crate::i18n::text("Move tab to main window"), MergeToMain),
            MenuItem::separator(),
            MenuItem::action(crate::i18n::text("App logs"), OpenAppLogs),
        ]),
        Menu::new(crate::i18n::text("Help")).items([
            MenuItem::action(crate::i18n::text("Keyboard shortcuts"), OpenShortcuts),
            MenuItem::separator(),
            MenuItem::action(crate::i18n::text("Privacy policy"), OpenPrivacyPolicy),
        ]),
    ]);
}

/// Installs the keys everything else is reachable from.
///
/// Bound without a context, so they work wherever focus happens to be -- the
/// palette is no use if it only opens when nothing is selected, and neither is
/// a tab shortcut that stops working once you click into the table.
pub fn init(log_directory: PathBuf, cx: &mut App) {
    let connections = cx.new(|_| Connections::default());
    cx.set_global(SharedConnections(connections));
    cx.set_global(WorkspaceWindows::default());
    crate::settings::init(cx);
    crate::sources::init(cx);
    crate::preferences::init(cx);
    app_logs::init(log_directory, cx);
    cx.on_action(|_: &OpenSettings, cx| crate::preferences::application(cx));
    cx.on_action(|_: &OpenKubeconfigSources, cx| crate::preferences::sources(cx));
    cx.on_action(|_: &CheckForUpdates, cx| {
        crate::preferences::updates(cx);
        crate::updates::store(cx).update(cx, |view, cx| view.check(cx));
    });
    crate::shortcuts::init(cx);
    cx.on_action(|_: &OpenShortcuts, cx| crate::shortcuts::open(cx));
    cx.on_action(|_: &OpenPrivacyPolicy, cx| {
        let url = if cx.global::<crate::i18n::LocaleState>().locale == "zh-CN" {
            "https://yoogoc.github.io/beacon/privacy/zh-CN/"
        } else {
            "https://yoogoc.github.io/beacon/privacy/"
        };
        cx.open_url(url);
    });
    cx.on_action(|_: &OpenAppLogs, cx| app_logs::open(cx));
    cx.on_action(|_: &Quit, cx| cx.defer(request_app_quit));

    rebuild_menus(cx);

    cx.bind_keys([
        KeyBinding::new("f1", OpenShortcuts, None),
        KeyBinding::new(platform_key("cmd-,", "ctrl-,"), OpenSettings, None),
        KeyBinding::new(platform_key("cmd-q", "ctrl-q"), Quit, None),
        KeyBinding::new(platform_key("cmd-k", "ctrl-k"), TogglePalette, None),
        KeyBinding::new(
            platform_key("cmd-shift-f", "ctrl-shift-f"),
            GlobalSearch,
            None,
        ),
        KeyBinding::new(
            platform_key("cmd-shift-l", "ctrl-shift-l"),
            OpenAppLogs,
            None,
        ),
        KeyBinding::new(platform_key("cmd-t", "ctrl-t"), NewTab, None),
        KeyBinding::new(platform_key("cmd-w", "ctrl-w"), CloseTab, None),
        // Not `cmd-shift-[` and friends: ctrl-tab is the one pair that means
        // the same thing on all three platforms.
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new(
            platform_key("cmd-alt-right", "ctrl-alt-right"),
            SplitRight,
            None,
        ),
        KeyBinding::new(
            platform_key("cmd-alt-down", "ctrl-alt-down"),
            SplitDown,
            None,
        ),
        // The one key here that is *not* global. Escape belongs to whatever
        // has focus -- a shell, a search box -- and only reaches the cluster
        // view when nothing nearer wanted it.
        // Modal sheets and popup menus consume Escape before the workspace.
        // A global binding would override their more specific cancel actions.
        KeyBinding::new(
            "escape",
            CloseDetail,
            Some("BeaconWorkspace && !Sheet && !PopupMenu"),
        ),
    ]);
    // Contextual terminal bindings must follow globals: GPUI resolves the
    // newest matching binding first (notably F1 and Ctrl+Shift+F).
    crate::terminal::init(cx);
}

/// Menu and global shortcut requests also confirm in the main workspace,
/// even when a separate settings or logs window currently holds focus.
fn request_app_quit(cx: &mut App) {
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

/// One tab: a cluster, and a view into it once it has connected.
struct Tab {
    /// Stable for the life of the tab. The bar identifies tabs by position, so
    /// a close button needs something that does not move when the tab to its
    /// left goes away.
    id: u64,
    cluster: ClusterId,
    /// What the kubeconfig said this context's namespace is, passed to the
    /// view when it is built.
    namespace: Option<String>,
    /// A resource selection starts this tab on its chosen kind.
    initial_kind: Option<Arc<Kind>>,
    /// Carry the source tab's namespace selection into a resource tab.
    initial_scope: Option<BTreeSet<String>>,
    initial_mode: Mode,
    state: TabState,
    /// Keep the app's sidebar and tab label in sync with this view's selection.
    _navigation: Option<Subscription>,
    _resource_requests: Option<Subscription>,
    _files_requests: Option<Subscription>,
    _overview_requests: Option<Subscription>,
    files_object: Option<Arc<beacon_kube::DynamicObject>>,
}

enum TabState {
    Disconnected,
    Connecting,
    Connected(Entity<ClusterView>),
    Files(Entity<crate::pod_files::FilesView>),
    Failed(String),
}

#[derive(Default)]
struct WorkspaceWindows {
    windows: HashMap<EntityId, WorkspaceWindow>,
    next_tab: u64,
    drag: Option<DraggedTab>,
    drop_target: Option<TabDropTarget>,
}
impl Global for WorkspaceWindows {}

pub(crate) fn navigate_resource(
    cluster: &ClusterId,
    kind: Arc<Kind>,
    target: beacon_kube::ObjectRef,
    cx: &mut App,
) {
    let workspace = cx
        .global::<WorkspaceWindows>()
        .windows
        .values()
        .find(|entry| entry.main)
        .or_else(|| cx.global::<WorkspaceWindows>().windows.values().next())
        .map(|entry| (entry.handle, entry.view.clone()));
    if let Some((handle, app)) = workspace {
        let cluster = cluster.clone();
        let _ = handle.update(cx, |_, window, cx| {
            let _ = app.update(cx, |app, cx| {
                if !app.connections.read(cx).sessions.contains_key(&cluster) {
                    return;
                }
                app.go_to_kind(
                    cluster,
                    kind,
                    target.namespace.iter().cloned().collect(),
                    window,
                    cx,
                );
                if let Some(view) = app.cluster() {
                    view.update(cx, |view, cx| view.reveal_owner(target, window, cx));
                }
                window.activate_window();
            });
        });
    }
}

struct WorkspaceWindow {
    view: WeakEntity<BeaconApp>,
    handle: AnyWindowHandle,
    main: bool,
    // Hit-test geometry is written during rendering. Keep it outside tracked
    // global mutations so measuring a frame does not invalidate retained views.
    bounds: Cell<Bounds<Pixels>>,
    panes: RefCell<HashMap<PaneId, Bounds<Pixels>>>,
    tabs: RefCell<HashMap<u64, Bounds<Pixels>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TabDropTarget {
    window: EntityId,
    pane: PaneId,
    before: Option<u64>,
    split: Option<Direction>,
}

#[derive(Clone)]
struct DraggedTab {
    source: WeakEntity<BeaconApp>,
    id: u64,
    title: SharedString,
}
struct DragLabel(SharedString);
impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .shadow_md()
            .bg(cx.theme().tab_active)
            .text_color(cx.theme().foreground)
            .border_1()
            .border_color(cx.theme().primary)
            .text_sm()
            .child(self.0.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivityMenu {
    Watches,
    Clusters,
}

pub struct BeaconApp {
    /// The window's baseline focus.
    ///
    /// Without this nothing in Beacon is ever focused: `TableState` holds a
    /// focus handle but never tracks it, so clicking a row focuses nothing,
    /// and GPUI dispatches a keystroke down the path from the *focused* node.
    /// With no focused node that path is the window root alone, every
    /// `on_action` in this file and in ClusterView sits outside it, and not
    /// one keyboard shortcut fires -- ⌘K included, which is why the palette
    /// could only ever be opened from instrumentation.
    focus: FocusHandle,
    /// The tab bar's scroll, kept for one thing: `max_offset` is how the bar
    /// says its tabs no longer fit. See [`Self::render_tabs`].
    tab_scrolls: HashMap<PaneId, ScrollHandle>,
    layout: Workspace,
    pane_splits: HashMap<u64, Entity<ResizableState>>,
    main_window: bool,
    sidebar_collapsed: bool,
    sidebar_split: Entity<ResizableState>,
    contexts: Result<Contexts, String>,
    source_labels: HashMap<ClusterId, String>,
    closed_sources: BTreeSet<String>,
    preferences: crate::settings::Preferences,

    /// Every cluster connected in this session, shared by every tab on it.
    ///
    /// A session is a client, a discovery cache, a permission cache and any
    /// port forwards -- all cheap to hold and slow to rebuild. They outlive
    /// the tabs that opened them, which is what makes reopening one instant.
    /// The *watches* belong to the views, so closing a tab stops what it was
    /// watching.
    connections: Entity<Connections>,
    cancel_confirmation: Option<CancelConfirmation>,
    cluster_exports: BTreeSet<ClusterId>,

    tabs: Vec<Tab>,
    /// Index into `tabs`. Meaningless, and never read, while `tabs` is empty.
    active: usize,

    palette: Entity<Palette>,
    palette_open: bool,
    activity_open: Option<ActivityMenu>,
    activity_refresh: Option<Task<()>>,
    quit_prompt_open: bool,
    _subscriptions: Vec<Subscription>,
}

struct CancelConfirmation {
    cluster: ClusterId,
    attempt: u64,
    focus: WeakFocusHandle,
}

impl BeaconApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::i18n::follow_system(window, cx);
        Self::new_workspace(true, window, cx)
    }

    fn new_workspace(main_window: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let source_store = crate::sources::store(cx);
        let contexts = Ok(source_store.read(cx).catalog.contexts.clone());
        let source_labels = source_store.read(cx).catalog.labels();

        match &contexts {
            Ok(contexts) => tracing::info!(
                count = contexts.entries().len(),
                current = contexts.current().map(|c| c.id.as_str()),
                "loaded kubeconfig"
            ),
            Err(err) => tracing::warn!(%err, "no usable kubeconfig"),
        }

        let palette = cx.new(|cx| Palette::new(window, cx));
        let palette_events = cx.subscribe_in(
            &palette,
            window,
            |view, _, event: &PaletteEvent, window, cx| match event {
                PaletteEvent::Chose(choice) => {
                    view.palette_open = false;
                    view.focus.focus(window, cx);
                    view.choose(choice.clone(), window, cx);
                }
                PaletteEvent::Dismissed => {
                    view.palette_open = false;
                    view.focus.focus(window, cx);
                    cx.notify();
                }
            },
        );

        let settings = crate::settings::store(cx);
        let preferences = settings.read(cx).preferences.clone();
        let preferences_events = cx.subscribe_in(
            &settings,
            window,
            move |view, state, event: &crate::settings::Changed, window, cx| {
                view.preferences = state.read(cx).preferences.clone();
                if main_window && let Some(cluster) = &event.0 {
                    view.reconnect(cluster.clone(), window, cx);
                }
                cx.notify();
            },
        );
        let connections = cx.global::<SharedConnections>().0.clone();
        let connection_events = cx.subscribe_in(
            &connections,
            window,
            |view, _, event: &crate::connections::Changed, window, cx| {
                view.sync_connection(&event.0, window, cx);
            },
        );
        let source_events = cx.subscribe_in(
            &source_store,
            window,
            |view, sources, _: &crate::sources::Changed, _, cx| {
                let mut entries = sources.read(cx).catalog.contexts.entries().to_vec();
                let mut labels = sources.read(cx).catalog.labels();
                // A source can disappear while its sessions remain connected.
                // Keep those connections reachable for an explicit disconnect.
                if let Ok(previous) = &view.contexts {
                    for entry in previous.entries() {
                        if !entries.iter().any(|current| current.id == entry.id)
                            && (view.connections.read(cx).sessions.contains_key(&entry.id)
                                || view.connections.read(cx).connecting(&entry.id))
                        {
                            entries.push(entry.clone());
                            if let Some(label) = view.source_labels.get(&entry.id) {
                                labels.insert(entry.id.clone(), label.clone());
                            }
                        }
                    }
                }
                view.contexts = Ok(Contexts::from_entries(entries));
                view.source_labels = labels;
                cx.notify();
            },
        );
        let id = cx.entity_id();
        let weak = cx.weak_entity();
        cx.global_mut::<WorkspaceWindows>().windows.insert(
            id,
            WorkspaceWindow {
                view: weak,
                handle: window.window_handle(),
                main: main_window,
                bounds: Cell::new(window.bounds()),
                panes: RefCell::new(HashMap::new()),
                tabs: RefCell::new(HashMap::new()),
            },
        );
        cx.on_release(move |_, cx| {
            cx.global_mut::<WorkspaceWindows>().windows.remove(&id);
        })
        .detach();
        let mut this = Self {
            focus: cx.focus_handle(),
            tab_scrolls: HashMap::from([(0, ScrollHandle::new())]),
            layout: Workspace::default(),
            pane_splits: HashMap::new(),
            main_window,
            sidebar_collapsed: false,
            sidebar_split: cx.new(|_| ResizableState::default()),
            contexts,
            source_labels,
            closed_sources: BTreeSet::new(),
            preferences,
            connections,
            cancel_confirmation: None,
            cluster_exports: BTreeSet::new(),
            tabs: Vec::new(),
            active: 0,
            palette,
            palette_open: false,
            activity_open: None,
            activity_refresh: None,
            quit_prompt_open: false,
            _subscriptions: vec![
                palette_events,
                preferences_events,
                connection_events,
                source_events,
            ],
        };

        if main_window {
            this._subscriptions
                .extend(crate::window_state::track(window, cx));
        }

        if let Some(updater) = crate::updates::maybe_store(cx) {
            let mut previous = updater.read(cx).status.has_update();
            this._subscriptions
                .push(cx.observe(&updater, move |_, updater, cx| {
                    let next = updater.read(cx).status.has_update();
                    // Download progress belongs to Settings. Resource tables only
                    // redraw when their update notification changes.
                    if next != previous {
                        previous = next;
                        cx.notify();
                    }
                }));
        }

        // Native window closing (including macOS's close-window shortcut)
        // does not pass through the resource-tab action handler.
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = view.update(cx, |view, cx| {
                view.request_close_window(window, cx);
            });
            false
        });

        // Something has to hold focus before any binding can resolve. The
        // root is the honest place for it: keys that mean the same thing
        // wherever you are should work wherever you are.
        this.focus.focus(window, cx);

        this
    }

    fn namespace_for(&self, id: &ClusterId) -> Option<String> {
        self.contexts
            .as_ref()
            .ok()
            .and_then(|contexts| contexts.get(id))
            .and_then(|entry| entry.namespace.clone())
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// The view in tab `index`, if it has connected.
    fn view(&self, index: usize) -> Option<Entity<ClusterView>> {
        match self.tabs.get(index).map(|tab| &tab.state) {
            Some(TabState::Connected(view)) => Some(view.clone()),
            _ => None,
        }
    }

    fn cluster(&self) -> Option<Entity<ClusterView>> {
        self.view(self.active)
    }

    /// Opens a new tab on `cluster` and makes it the one on screen.
    fn open(&mut self, cluster: ClusterId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_kind(cluster, None, None, window, cx);
    }

    /// Opens a separate tab for a resource selection.
    fn open_kind(
        &mut self,
        cluster: ClusterId,
        initial_kind: Option<Arc<Kind>>,
        initial_scope: Option<BTreeSet<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let namespace = self.namespace_for(&cluster);
        let id = cx.global::<WorkspaceWindows>().next_tab;
        cx.global_mut::<WorkspaceWindows>().next_tab += 1;

        self.tabs.push(Tab {
            id,
            cluster,
            namespace,
            initial_kind,
            initial_scope,
            initial_mode: Mode::Objects,
            state: TabState::Connecting,
            _navigation: None,
            _resource_requests: None,
            _files_requests: None,
            _overview_requests: None,
            files_object: None,
        });
        self.layout.insert(id, self.layout.focused, None);

        let index = self.tabs.len() - 1;
        self.activate(index, window, cx);
        self.connect(index, window, cx);
    }

    /// Goes to `cluster`: its tab if one is open, a new tab if not.
    ///
    /// The resource context menu and ⌘T open new tabs; selecting a cluster
    /// reuses one in the focused pane.
    fn go_to(&mut self, cluster: ClusterId, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_source(&cluster, cx);
        if self
            .tabs
            .get(self.active)
            .is_some_and(|tab| tab.cluster == cluster)
        {
            return;
        }
        match self.tabs.iter().position(|tab| {
            tab.cluster == cluster && self.layout.owner(tab.id) == Some(self.layout.focused)
        }) {
            Some(index) => self.activate(index, window, cx),
            None => self.open(cluster, window, cx),
        }
    }

    /// One ordinary tab per cluster and resource kind. Explicit context-menu
    /// opens may create duplicates; ordinary selection prefers the active one,
    /// then the most recently opened matching tab in the focused pane.
    fn go_to_kind(
        &mut self,
        cluster: ClusterId,
        kind: Arc<Kind>,
        scope: BTreeSet<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let matches = |tab: &Tab| {
            if tab.cluster != cluster || self.layout.owner(tab.id) != Some(self.layout.focused) {
                return false;
            }
            match &tab.state {
                TabState::Connected(view) => view.read(cx).shows_kind(&kind),
                TabState::Connecting | TabState::Disconnected => tab
                    .initial_kind
                    .as_ref()
                    .is_some_and(|initial| initial.gvk() == kind.gvk()),
                TabState::Failed(_) | TabState::Files(_) => false,
            }
        };
        let index = self
            .tabs
            .get(self.active)
            .filter(|tab| matches(tab))
            .map(|_| self.active)
            .or_else(|| self.tabs.iter().rposition(matches));

        match index {
            Some(index) => self.activate(index, window, cx),
            None => {
                // The connected cluster starts without a resource page. Its
                // first ordinary selection fills that blank tab.
                if self
                    .tabs
                    .get(self.active)
                    .is_some_and(|tab| tab.cluster == cluster)
                    && let Some(view) = self.cluster().filter(|view| view.read(cx).is_idle())
                {
                    view.update(cx, |view, cx| view.show(kind, window, cx));
                } else {
                    self.open_kind(cluster, Some(kind), Some(scope), window, cx);
                }
            }
        }
    }

    fn go_to_overview(
        &mut self,
        cluster: ClusterId,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !new_tab {
            let matches = |tab: &Tab| {
                tab.cluster == cluster
                    && self.layout.owner(tab.id) == Some(self.layout.focused)
                    && match &tab.state {
                        TabState::Connected(view) => view.read(cx).navigation().2 == Mode::Overview,
                        _ => tab.initial_mode == Mode::Overview,
                    }
            };
            if let Some(index) = self
                .tabs
                .get(self.active)
                .filter(|tab| matches(tab))
                .map(|_| self.active)
                .or_else(|| self.tabs.iter().rposition(matches))
            {
                self.activate(index, window, cx);
                return;
            }
            if self
                .tabs
                .get(self.active)
                .is_some_and(|tab| tab.cluster == cluster)
                && let Some(view) = self.cluster().filter(|view| view.read(cx).is_idle())
            {
                self.tabs[self.active].initial_mode = Mode::Overview;
                view.update(cx, |view, cx| view.show_mode(Mode::Overview, window, cx));
                return;
            }
        }
        self.open_kind(cluster, None, Some(BTreeSet::new()), window, cx);
        self.tabs[self.active].initial_mode = Mode::Overview;
        if let Some(view) = self.cluster() {
            view.update(cx, |view, cx| view.show_mode(Mode::Overview, window, cx));
        }
    }

    fn disconnect(&mut self, cluster: &ClusterId, window: &mut Window, cx: &mut Context<Self>) {
        self.connections
            .update(cx, |state, cx| state.disconnect(cluster, cx));
        self.sync_connection(cluster, window, cx);
    }

    fn resume_connection(&self, cluster: &ClusterId, cx: &mut Context<Self>) {
        let options = self.preferences.connection(cluster);
        self.connections.update(cx, |state, cx| {
            state.disconnected.remove(cluster);
            state.connect(cluster.clone(), options, cx);
        });
    }

    fn reconnect(&mut self, cluster: ClusterId, window: &mut Window, cx: &mut Context<Self>) {
        self.disconnect(&cluster, window, cx);
        self.resume_connection(&cluster, cx);
        if !self.tabs.iter().any(|tab| tab.cluster == cluster)
            && !cx
                .global::<WorkspaceWindows>()
                .windows
                .values()
                .any(|entry| {
                    entry.view.entity_id() != cx.entity_id()
                        && entry.view.upgrade().is_some_and(|app| {
                            app.read(cx).tabs.iter().any(|tab| tab.cluster == cluster)
                        })
                })
        {
            self.open(cluster.clone(), window, cx);
        }
        self.sync_connection(&cluster, window, cx);
    }

    fn connect(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cluster) = self.tabs.get(index).map(|tab| tab.cluster.clone()) else {
            return;
        };
        let options = self.preferences.connection(&cluster);
        self.connections
            .update(cx, |state, cx| state.connect(cluster.clone(), options, cx));
        self.sync_connection(&cluster, window, cx);
    }

    fn confirm_cancel_connection(
        &mut self,
        cluster: &ClusterId,
        attempt: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let connections = self.connections.clone();
        if connections.read(cx).pending_attempt(cluster) != Some(attempt)
            || window.has_active_dialog(cx)
        {
            return;
        }
        let name = self.cluster_display_name(cluster);
        let target = cluster.clone();
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let connections = connections.clone();
            let cluster = target.clone();
            let view = view.clone();
            dialog
                .title(crate::i18n::message(
                    "common.cancel_connection_prompt",
                    &[("cluster", name.clone())],
                ))
                .width(px(380.))
                .confirm()
                .cancel_text(crate::i18n::text("Keep connecting"))
                .ok_text(crate::i18n::text("Cancel connection"))
                .on_close(move |_, _, cx| {
                    let _ = view.update(cx, |view, _| view.cancel_confirmation = None);
                })
                .on_ok(move |_, _, cx| {
                    connections.update(cx, |state, cx| {
                        if state.pending_attempt(&cluster) == Some(attempt) {
                            state.disconnect(&cluster, cx);
                        }
                    });
                    true
                })
        });
        self.cancel_confirmation = window.focused(cx).map(|focus| CancelConfirmation {
            cluster: cluster.clone(),
            attempt,
            focus: focus.downgrade(),
        });
    }

    /// Broadcast connection changes across all windows; rebuild only after a
    /// session replacement. Moving a tab does not use this path.
    fn sync_connection(
        &mut self,
        cluster: &ClusterId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.connections.read(cx);
        let session = state.sessions.get(cluster).cloned();
        let disconnected = state.disconnected.contains(cluster);
        let error = state.errors.get(cluster).cloned();
        let connecting = state.connecting(cluster);
        if let Some(prompt) = &self.cancel_confirmation
            && &prompt.cluster == cluster
            && state.pending_attempt(cluster) != Some(prompt.attempt)
        {
            // Only dismiss our own dialog, even if another modal opened above it.
            if let Some(focus) = prompt.focus.upgrade()
                && (focus.is_focused(window) || focus.contains_focused(window, cx))
            {
                window.close_dialog(cx);
            }
            self.cancel_confirmation = None;
        }
        if session.is_none()
            && !connecting
            && !crate::sources::store(cx)
                .read(cx)
                .catalog
                .targets
                .contains_key(cluster)
        {
            if let Ok(contexts) = &self.contexts {
                self.contexts = Ok(Contexts::from_entries(
                    contexts
                        .entries()
                        .iter()
                        .filter(|entry| &entry.id != cluster)
                        .cloned()
                        .collect(),
                ));
            }
            self.source_labels.remove(cluster);
        }
        let indices: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| &tab.cluster == cluster)
            .map(|(ix, _)| ix)
            .collect();
        if session.is_none()
            && indices.iter().any(|index| {
                matches!(
                    self.tabs[*index].state,
                    TabState::Connected(_) | TabState::Files(_)
                )
            })
        {
            // Resource dialogs can own streams and terminals outside a tab.
            // Drop them when their workspace connection is removed.
            window.close_all_dialogs(cx);
            self.quit_prompt_open = false;
        }
        for index in indices {
            if let Some(session) = &session {
                if !matches!(
                    self.tabs[index].state,
                    TabState::Connected(_) | TabState::Files(_)
                ) {
                    let namespace = self.tabs[index].namespace.clone();
                    self.show(index, session.clone(), namespace, window, cx);
                }
                continue;
            }
            let tab = &mut self.tabs[index];
            if let TabState::Files(view) = &tab.state {
                view.update(cx, |view, cx| view.stop(cx));
            }
            if let TabState::Connected(view) = &tab.state {
                let (kind, scope, mode) = view.read(cx).navigation();
                tab.initial_kind = kind;
                tab.initial_scope = Some(scope);
                tab.initial_mode = mode;
            }
            tab._navigation = None;
            tab._resource_requests = None;
            tab._files_requests = None;
            tab._overview_requests = None;
            tab.state = if disconnected {
                TabState::Disconnected
            } else if let Some(error) = &error {
                TabState::Failed(error.clone())
            } else if connecting {
                TabState::Connecting
            } else {
                TabState::Disconnected
            };
        }
        if session.is_none()
            && self
                .tabs
                .get(self.active)
                .is_some_and(|tab| &tab.cluster == cluster)
        {
            self.activity_open = None;
            self.activity_refresh = None;
            self.palette_open = false;
            if self.cancel_confirmation.is_none() {
                self.focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    /// Puts a freshly built view into tab `index`.
    fn show(
        &mut self,
        index: usize,
        session: Arc<ClusterSession>,
        namespace: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(object) = self.tabs[index].files_object.clone() {
            self.tabs[index].state = TabState::Files(
                cx.new(|cx| crate::pod_files::FilesView::new(session, object, window, cx)),
            );
            cx.notify();
            return;
        }
        let initial_kind = self.tabs[index].initial_kind.take();
        let initial_scope = self.tabs[index].initial_scope.take();
        let initial_mode = self.tabs[index].initial_mode;
        let is_eks = self
            .context_entry(session.id())
            .is_some_and(|entry| entry.eks().is_some());
        let view = cx.new(|cx| {
            ClusterView::new(
                session,
                namespace,
                initial_kind,
                initial_scope,
                is_eks,
                window,
                cx,
            )
        });

        if initial_mode != Mode::Objects {
            view.update(cx, |view, cx| view.show_mode(initial_mode, window, cx));
        }

        // A tab that connected in the background must not start its timers: a
        // view is visible until told otherwise, and nothing else would tell it.
        if !self.layout.visible(self.tabs[index].id) {
            view.update(cx, |view, cx| view.set_visible(false, window, cx));
        }

        self.tabs[index].state = TabState::Connected(view);
        self.bind_tab(index, window, cx);
        cx.notify();
    }

    fn open_files(
        &mut self,
        session: Arc<ClusterSession>,
        object: Arc<beacon_kube::DynamicObject>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.tabs.iter().position(|tab| {
            tab.cluster == *session.id()
                && self.layout.owner(tab.id) == Some(self.layout.focused)
                && tab
                    .files_object
                    .as_ref()
                    .is_some_and(|p| p.metadata.uid == object.metadata.uid)
        });
        if let Some(index) = existing {
            self.tabs[index].files_object = Some(object.clone());
            if let TabState::Files(files) = &self.tabs[index].state {
                files.update(cx, |view, cx| view.reopen(object, window, cx));
            } else {
                let namespace = self.tabs[index].namespace.clone();
                self.show(index, session, namespace, window, cx);
            }
            self.activate(index, window, cx);
            return;
        }
        self.new_files_tab(session, object, window, cx);
    }

    fn new_files_tab(
        &mut self,
        session: Arc<ClusterSession>,
        object: Arc<beacon_kube::DynamicObject>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = cx.global::<WorkspaceWindows>().next_tab;
        cx.global_mut::<WorkspaceWindows>().next_tab += 1;
        let view = cx.new(|cx| {
            crate::pod_files::FilesView::new(session.clone(), object.clone(), window, cx)
        });
        self.tabs.push(Tab {
            id,
            cluster: session.id().clone(),
            namespace: object.metadata.namespace.clone(),
            initial_kind: None,
            initial_scope: None,
            initial_mode: Mode::Objects,
            state: TabState::Files(view),
            _navigation: None,
            _resource_requests: None,
            _files_requests: None,
            _overview_requests: None,
            files_object: Some(object),
        });
        self.layout.insert(id, self.layout.focused, None);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn bind_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let TabState::Files(files) = &self.tabs[index].state {
            files.update(cx, |view, cx| view.bind_window(window, cx));
            return;
        }
        let Some(view) = self.view(index) else {
            return;
        };

        let navigation = cx.subscribe(&view, |_, _, _: &NavigationChanged, cx| cx.notify());
        let cluster = self.tabs[index].cluster.clone();
        let id = self.tabs[index].id;
        let resource_requests = cx.subscribe_in(
            &view,
            window,
            move |app, source, event: &ResourceRequested, window, cx| {
                let from_overview = source.read(cx).navigation().2 == Mode::Overview;
                if let Some(index) = app.index_of(id) {
                    app.activate(index, window, cx);
                }
                if event.new_tab {
                    app.open_kind(
                        cluster.clone(),
                        Some(event.kind.clone()),
                        Some(event.scope.clone()),
                        window,
                        cx,
                    );
                } else {
                    app.go_to_kind(
                        cluster.clone(),
                        event.kind.clone(),
                        event.scope.clone(),
                        window,
                        cx,
                    );
                }
                if let Some(target) = &event.target
                    && let Some(view) = app.cluster()
                {
                    view.update(cx, |view, cx| view.reveal_owner(target.clone(), window, cx));
                } else if from_overview && let Some(view) = app.cluster() {
                    view.update(cx, |view, cx| view.set_namespace(None, window, cx));
                }
            },
        );
        let overview_cluster = self.tabs[index].cluster.clone();
        let overview_requests = cx.subscribe_in(
            &view,
            window,
            move |app, _, event: &OverviewRequested, window, cx| {
                if let Some(index) = app.index_of(id) {
                    app.activate(index, window, cx);
                }
                app.go_to_overview(overview_cluster.clone(), event.new_tab, window, cx);
            },
        );
        let files_requests = cx.subscribe_in(
            &view,
            window,
            |app, _, event: &crate::pod_files::FilesRequested, window, cx| {
                app.open_files(event.session.clone(), event.object.clone(), window, cx);
            },
        );
        self.tabs[index]._files_requests = Some(files_requests);
        self.tabs[index]._navigation = Some(navigation);
        self.tabs[index]._resource_requests = Some(resource_requests);
        self.tabs[index]._overview_requests = Some(overview_requests);
        cx.notify();
    }

    /// Focus a tab's pane while leaving the other panes visible.
    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.tabs.get(index).map(|tab| tab.id) else {
            return;
        };
        self.reveal_source(&self.tabs[index].cluster.clone(), cx);
        self.layout.select(id);
        self.sync_layout(window, cx);
    }

    fn sync_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut splits = Vec::new();
        self.layout.root.split_ids(&mut splits);
        self.pane_splits.retain(|id, _| splits.contains(id));
        self.active = self
            .layout
            .active()
            .and_then(|id| self.index_of(id))
            .unwrap_or(0);
        let panes = self.layout.panes();
        self.tab_scrolls
            .retain(|id, _| panes.iter().any(|pane| &pane.id == id));
        for pane in &panes {
            self.tab_scrolls.entry(pane.id).or_default();
        }
        for tab in &self.tabs {
            if let TabState::Connected(view) = &tab.state {
                view.update(cx, |view, cx| {
                    view.set_visible(self.layout.visible(tab.id), window, cx)
                });
            }
        }
        cx.notify();
    }

    fn focus_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.focused == pane {
            return;
        }
        self.layout.focus(pane);
        self.sync_layout(window, cx);
    }

    fn take_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> Option<Tab> {
        let index = self.index_of(id)?;
        let mut tab = self.tabs.remove(index);
        // Subscriptions belong to the containing workspace, not to the view.
        tab._navigation = None;
        tab._resource_requests = None;
        tab._files_requests = None;
        tab._overview_requests = None;
        self.layout.remove(id);
        self.focus.focus(window, cx);
        self.sync_layout(window, cx);
        Some(tab)
    }

    fn tab_close_warning(&self, tab: &Tab, cx: &App) -> Option<(&'static str, &'static str)> {
        match &tab.state {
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

    fn request_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        if has_connected_blockers || has_file_blockers {
            let detail = if has_connected_blockers {
                "Unsaved edits will be discarded and active shells or file operations will stop."
            } else {
                "Unsaved file edits will be discarded and active file operations will stop."
            };
            let answer = window.prompt(
                PromptLevel::Warning,
                crate::i18n::text("Close workspace?").as_ref(),
                Some(crate::i18n::text(detail).as_ref()),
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

    fn close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(index)
            && let Some((title, detail)) = self.tab_close_warning(tab, cx)
        {
            let id = tab.id;
            let answer = window.prompt(
                PromptLevel::Warning,
                crate::i18n::text(title).as_ref(),
                Some(crate::i18n::text(detail).as_ref()),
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

    fn close_empty_window(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.main_window && self.tabs.is_empty() {
            window.defer(cx, |window, _| window.remove_window());
        }
    }

    fn receive_tab(
        &mut self,
        tab: Tab,
        pane: PaneId,
        before: Option<u64>,
        split: Option<Direction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = if self.layout.pane(pane).is_some() {
            pane
        } else {
            self.layout.focused
        };
        let id = tab.id;
        let cluster = tab.cluster.clone();
        self.tabs.push(tab);
        let index = self.tabs.len() - 1;
        if let Some(direction) = split {
            self.layout.split(pane, id, direction);
        } else {
            self.layout.insert(id, pane, before);
        }
        self.bind_tab(index, window, cx);
        self.sync_layout(window, cx);
        if !matches!(
            self.tabs[index].state,
            TabState::Connected(_) | TabState::Files(_)
        ) {
            self.sync_connection(&cluster, window, cx);
        }
        self.focus.focus(window, cx);
        window.activate_window();
    }

    /// Build an independent view while keeping the source tab's navigation.
    /// Connections are shared; duplicating never starts or retries one.
    fn duplicate_tab(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let index = self.index_of(id)?;
        let pane = self.layout.owner(id)?;
        let tabs = &self.layout.pane(pane)?.tabs;
        let before = tabs
            .iter()
            .position(|tab| *tab == id)
            .and_then(|index| tabs.get(index + 1))
            .copied();
        let tab = &self.tabs[index];
        let cluster = tab.cluster.clone();
        let namespace = tab.namespace.clone();
        let files_object = tab.files_object.clone();
        let (kind, scope, mode, filters) = match &tab.state {
            TabState::Connected(view) => {
                let view = view.read(cx);
                let (kind, scope, mode) = view.navigation();
                (kind, Some(scope), mode, Some(view.view_filters(cx)))
            }
            _ => (
                tab.initial_kind.clone(),
                tab.initial_scope.clone(),
                tab.initial_mode,
                None,
            ),
        };
        let (session, file_navigation) = match &tab.state {
            TabState::Files(files) => {
                let files = files.read(cx);
                (Some(files.session.clone()), Some(files.navigation(cx)))
            }
            _ => (
                self.connections.read(cx).sessions.get(&cluster).cloned(),
                None,
            ),
        };
        let state = match &tab.state {
            TabState::Disconnected => TabState::Disconnected,
            TabState::Failed(error) => TabState::Failed(error.clone()),
            _ => TabState::Connecting,
        };
        let new_id = cx.global::<WorkspaceWindows>().next_tab;
        cx.global_mut::<WorkspaceWindows>().next_tab += 1;
        self.tabs.push(Tab {
            id: new_id,
            cluster,
            namespace: namespace.clone(),
            initial_kind: kind,
            initial_scope: scope,
            initial_mode: mode,
            state,
            _navigation: None,
            _resource_requests: None,
            _files_requests: None,
            _overview_requests: None,
            files_object,
        });
        let new_index = self.tabs.len() - 1;
        self.layout.insert(new_id, pane, before);
        if let Some(session) = session {
            self.show(new_index, session, namespace, window, cx);
        }
        if let Some(view) = self.view(new_index) {
            view.update(cx, |view, cx| {
                if let Some(filters) = filters {
                    view.restore_filters(filters, window, cx);
                }
            });
        }
        if let (TabState::Files(files), Some((container, directory, file))) =
            (&self.tabs[new_index].state, file_navigation)
        {
            files.update(cx, |view, cx| {
                view.restore_navigation(container, directory, file, window, cx)
            });
        }
        self.activate(new_index, window, cx);
        self.focus.focus(window, cx);
        Some(new_id)
    }

    fn split_tab(
        &mut self,
        id: u64,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.layout.owner(id) else {
            return;
        };
        let Some(new_id) = self.duplicate_tab(id, window, cx) else {
            return;
        };
        self.layout.move_tab(new_id, pane, None, Some(direction));
        self.sync_layout(window, cx);
    }

    fn detach_tab(
        &mut self,
        id: u64,
        position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.index_of(id).is_none() {
            return;
        }
        let source = cx.weak_entity();
        let source_handle = window.window_handle();
        let bounds = position
            .map(|point| {
                Bounds::new(
                    point - gpui_kit::point(px(40.), px(20.)),
                    size(px(1000.), px(700.)),
                )
            })
            .unwrap_or_else(|| {
                Bounds::centered(
                    window.display(cx).map(|display| display.id()),
                    size(px(1000.), px(700.)),
                    cx,
                )
            });
        let opened = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(560.), px(400.))),
                ..TitleBar::window_options()
            },
            cx,
            |window, cx| {
                crate::i18n::window_title("Beacon — Detached workspace", window, cx);
                cx.new(|cx| Self::new_workspace(false, window, cx))
            },
        );
        cx.spawn(async move |_, cx| match opened.await {
            Ok((handle, destination)) => cx.update(|cx| {
                let target = TabDropTarget {
                    window: destination.entity_id(),
                    pane: 0,
                    before: None,
                    split: None,
                };
                Self::transfer_tab(source, source_handle, id, target, cx);
                if destination.read(cx).tabs.is_empty() {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            }),
            Err(error) => tracing::error!(%error, "could not detach tab"),
        })
        .detach();
    }

    /// Two sequential window updates make the transfer atomic for tab ownership.
    /// If a destination closed while a deferred drop was queued, restore the tab.
    fn transfer_tab(
        source: WeakEntity<Self>,
        source_handle: AnyWindowHandle,
        id: u64,
        target: TabDropTarget,
        cx: &mut App,
    ) {
        let Some(entry) = cx.global::<WorkspaceWindows>().windows.get(&target.window) else {
            return;
        };
        let destination = entry.view.clone();
        let destination_handle = entry.handle;
        if destination.entity_id() == source.entity_id() {
            let _ = source_handle.update(cx, |_, window, cx| {
                let _ = source.update(cx, |app, cx| {
                    if app
                        .layout
                        .move_tab(id, target.pane, target.before, target.split)
                    {
                        app.sync_layout(window, cx);
                        app.focus.focus(window, cx);
                    }
                });
            });
            return;
        }
        if !destination
            .upgrade()
            .is_some_and(|app| app.read(cx).layout.pane(target.pane).is_some())
        {
            return;
        }
        let mut original_pane = 0;
        let taken = source_handle
            .update(cx, |_, window, cx| {
                source
                    .update(cx, |app, cx| {
                        original_pane = app.layout.owner(id).unwrap_or(app.layout.focused);
                        app.take_tab(id, window, cx)
                    })
                    .ok()
                    .flatten()
            })
            .ok()
            .flatten();
        let Some(tab) = taken else {
            return;
        };
        let mut payload = Some(tab);
        let _ = destination_handle.update(cx, |_, window, cx| {
            let _ = destination.update(cx, |app, cx| {
                app.receive_tab(
                    payload.take().unwrap(),
                    target.pane,
                    target.before,
                    target.split,
                    window,
                    cx,
                );
            });
            let source = source.clone();
            // Async callbacks resolve the last rendered window of the moved
            // subtree. Draw it in the destination before closing its source.
            window.on_next_frame(move |_, cx| {
                let _ = source_handle.update(cx, |_, window, cx| {
                    let _ = source.update(cx, |app, cx| app.close_empty_window(window, cx));
                });
            });
        });
        if let Some(tab) = payload {
            let _ = source_handle.update(cx, |_, window, cx| {
                let _ = source.update(cx, |app, cx| {
                    app.receive_tab(tab, original_pane, None, None, window, cx)
                });
            });
        }
    }

    fn merge_to_main(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.main_window {
            return;
        }
        let target = cx
            .global::<WorkspaceWindows>()
            .windows
            .iter()
            .find(|(_, entry)| entry.main)
            .and_then(|(id, entry)| {
                entry.view.upgrade().map(|app| TabDropTarget {
                    window: *id,
                    pane: app.read(cx).layout.focused,
                    before: None,
                    split: None,
                })
            });
        if let Some(target) = target {
            let source = cx.weak_entity();
            let handle = window.window_handle();
            cx.defer(move |cx| Self::transfer_tab(source, handle, id, target, cx));
        }
    }

    fn drag_target(
        position: Point<Pixels>,
        preferred: EntityId,
        cx: &App,
    ) -> Option<TabDropTarget> {
        let windows = &cx.global::<WorkspaceWindows>().windows;
        let (id, entry) = if let Some(stack) = cx.window_stack() {
            stack.iter().find_map(|handle| {
                windows.iter().find(|(_, entry)| {
                    entry.handle == *handle && entry.bounds.get().contains(&position)
                })
            })
        } else {
            // Platforms without native stacking information still route drags
            // outside the source window to another workspace.
            windows
                .get(&preferred)
                .filter(|entry| entry.bounds.get().contains(&position))
                .map(|entry| (&preferred, entry))
                .or_else(|| {
                    windows
                        .iter()
                        .find(|(_, entry)| entry.bounds.get().contains(&position))
                })
        }?;
        let panes = entry.panes.borrow();
        let (pane, bounds) = panes
            .iter()
            .find(|(_, bounds)| bounds.contains(&position))?;
        let local = position - bounds.origin;
        let tab_bar = local.y < px(30.);
        let before = if tab_bar {
            entry
                .tabs
                .borrow()
                .iter()
                .filter(|(_, tab)| {
                    tab.origin.y >= bounds.origin.y
                        && tab.origin.y < bounds.origin.y + px(30.)
                        && tab.origin.x >= bounds.origin.x
                        && tab.origin.x < bounds.right()
                        && tab.right() > position.x
                })
                .min_by(|(_, left), (_, right)| {
                    left.origin
                        .x
                        .partial_cmp(&right.origin.x)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(id, _)| *id)
        } else {
            None
        };
        let split = if tab_bar {
            None
        } else {
            let x = local.x / bounds.size.width;
            let y = local.y / bounds.size.height;
            crate::workspace::split_at(x, y)
        };
        Some(TabDropTarget {
            window: *id,
            pane: *pane,
            before,
            split,
        })
    }

    fn drag_move(
        &mut self,
        event: &DragMoveEvent<DraggedTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = window.bounds().origin + event.event.position;
        let target = Self::drag_target(position, cx.entity_id(), cx);
        if cx.global::<WorkspaceWindows>().drop_target != target {
            cx.global_mut::<WorkspaceWindows>().drop_target = target;
            cx.refresh_windows();
        }
    }

    fn finish_drag(
        event: &MouseUpEvent,
        phase: DispatchPhase,
        current: EntityId,
        window: &mut Window,
        cx: &mut App,
    ) {
        if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
            return;
        }
        let Some(drag) = cx.global_mut::<WorkspaceWindows>().drag.take() else {
            return;
        };
        let dragging = cx.has_active_drag();
        let position = window.bounds().origin + event.position;
        let target = Self::drag_target(position, current, cx);
        cx.global_mut::<WorkspaceWindows>().drop_target = None;
        cx.stop_active_drag(window);
        cx.refresh_windows();
        if !dragging {
            return;
        }
        let source_handle = cx
            .global::<WorkspaceWindows>()
            .windows
            .get(&drag.source.entity_id())
            .map(|entry| entry.handle);
        let Some(source_handle) = source_handle else {
            return;
        };
        if let Some(target) = target {
            cx.defer(move |cx| Self::transfer_tab(drag.source, source_handle, drag.id, target, cx));
        } else if !cx
            .global::<WorkspaceWindows>()
            .windows
            .values()
            .any(|entry| entry.bounds.get().contains(&position))
        {
            cx.defer(move |cx| {
                let _ = source_handle.update(cx, |_, window, cx| {
                    let _ = drag.source.update(cx, |app, cx| {
                        app.detach_tab(drag.id, Some(position), window, cx)
                    });
                });
            });
        }
    }

    fn close_tab_or_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                    cx.defer(|cx| cx.quit());
                    true
                })
                .on_close(move |_, _, cx| {
                    let _ = closed.update(cx, |view, cx| {
                        view.quit_prompt_open = false;
                        cx.notify();
                    });
                })
                .child(
                    div().id("quit-confirmation").test_support().text_sm().child(crate::i18n::text("All Beacon windows will close. Active cluster connections, shells and port forwards will stop. Unsaved edits will be discarded.")),
                )
        });
        cx.notify();
    }

    /// Another tab on the cluster in front, so it can be narrowed to something
    /// else.
    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cluster = self.tabs.get(self.active).map(|tab| tab.cluster.clone());

        match cluster {
            Some(cluster) => self.open(cluster, window, cx),
            // Nothing to open a tab on. Saying so is the palette's job, and it
            // is also where a cluster would be picked from.
            None => self.toggle_palette(window, cx),
        }
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.layout.pane(self.layout.focused) else {
            return;
        };
        if pane.tabs.len() < 2 {
            return;
        }
        let current = pane
            .active
            .and_then(|id| pane.tabs.iter().position(|tab| *tab == id))
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % pane.tabs.len()
        } else {
            (current + pane.tabs.len() - 1) % pane.tabs.len()
        };
        if let Some(index) = self.index_of(pane.tabs[next]) {
            self.activate(index, window, cx);
        }
    }

    fn open_global_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let origin = window.window_handle();
        let app = cx.entity().downgrade();
        let opened = crate::global_search::open(cx);
        cx.spawn(async move |_, cx| match opened.await {
            Ok((_, search)) => cx.update(|cx| {
                cx.subscribe(
                    &search,
                    move |_, event: &crate::global_search::OpenRequested, cx| {
                        let _ = origin.update(cx, |_, window, cx| {
                            let _ = app.update(cx, |app, cx| match event {
                                crate::global_search::OpenRequested::Cluster(cluster) => {
                                    app.go_to(cluster.clone(), window, cx)
                                }
                                crate::global_search::OpenRequested::Resource {
                                    cluster,
                                    kind,
                                    target,
                                } => {
                                    if !app.connections.read(cx).sessions.contains_key(cluster) {
                                        return;
                                    }
                                    app.go_to_kind(
                                        cluster.clone(),
                                        kind.clone(),
                                        target.namespace.iter().cloned().collect(),
                                        window,
                                        cx,
                                    );
                                    if let Some(view) = app.cluster() {
                                        view.update(cx, |view, cx| {
                                            view.reveal_owner(target.clone(), window, cx)
                                        });
                                    }
                                    window.activate_window();
                                }
                            });
                        });
                    },
                )
                .detach();
            }),
            Err(error) => tracing::error!(%error,"could not open global search"),
        })
        .detach();
    }

    /// Opens the palette, or closes it if it is already open.
    fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            self.palette_open = false;
            cx.notify();
            return;
        }

        let mut sources = self
            .cluster()
            .map(|cluster| cluster.read(cx).sources(cx))
            .unwrap_or_default();

        // Clusters come from the kubeconfig, not from the connected sessions --
        // going to one Beacon is not connected to is the point.
        sources.clusters = self
            .contexts
            .as_ref()
            .map(|contexts| contexts.entries().to_vec())
            .unwrap_or_default();

        sources.cluster_aliases = sources
            .clusters
            .iter()
            .filter_map(|entry| {
                self.preferences
                    .clusters
                    .get(entry.id.as_str())
                    .filter(|c| !c.alias.is_empty())
                    .map(|c| (entry.id.clone(), c.alias.clone()))
            })
            .collect();
        for entry in &sources.clusters {
            if self.source_labels.contains_key(&entry.id) {
                sources
                    .cluster_aliases
                    .insert(entry.id.clone(), self.cluster_display_name(&entry.id));
            }
        }
        self.palette.update(cx, |palette, cx| {
            palette.open(sources, window, cx);
        });
        self.palette_open = true;
        cx.notify();
    }

    /// Carries out what the palette was asked for.
    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        // The choices about tabs and about the app are the ones that do not
        // need a connected cluster, and the ones that can change which cluster
        // is in front.
        match choice {
            Choice::Action(
                action @ (palette::Action::SplitRight
                | palette::Action::SplitDown
                | palette::Action::DetachTab
                | palette::Action::MergeToMain),
            ) => {
                if let Some(id) = self.tabs.get(self.active).map(|tab| tab.id) {
                    match action {
                        palette::Action::SplitRight => {
                            self.split_tab(id, Direction::Right, window, cx)
                        }
                        palette::Action::SplitDown => {
                            self.split_tab(id, Direction::Down, window, cx)
                        }
                        palette::Action::DetachTab => self.detach_tab(id, None, window, cx),
                        palette::Action::MergeToMain => self.merge_to_main(id, window, cx),
                        _ => unreachable!(),
                    }
                }
                return;
            }
            Choice::Cluster(id) => {
                self.go_to(id, window, cx);
                return;
            }
            Choice::Action(palette::Action::NewTab) => {
                self.new_tab(window, cx);
                return;
            }
            Choice::Action(palette::Action::CloseTab) => {
                self.close_tab_or_quit(window, cx);
                return;
            }
            Choice::Action(palette::Action::OpenSettings) => {
                crate::preferences::application(cx);
                return;
            }
            Choice::Action(palette::Action::GlobalSearch) => {
                self.open_global_search(window, cx);
                return;
            }
            Choice::Action(palette::Action::OpenShortcuts) => {
                crate::shortcuts::open(cx);
                cx.notify();
                return;
            }
            Choice::Action(palette::Action::OpenAppLogs) => {
                app_logs::open(cx);
                cx.notify();
                return;
            }
            Choice::Action(palette::Action::ToggleTheme) => {
                toggle_mode(window, cx);
                cx.notify();
                return;
            }
            _ => {}
        }

        let Some(cluster) = self.cluster() else {
            cx.notify();
            return;
        };

        cluster.update(cx, |cluster, cx| match choice {
            Choice::Kind(kind) => cluster.select_resource(kind, cx),
            Choice::Namespace(namespace) => cluster.set_namespace(namespace, window, cx),
            Choice::Object(object) => cluster.reveal(&object, window, cx),
            Choice::Operation(operation) => cluster.start(operation, window, cx),
            Choice::Forward { remote_port } => cluster.start_forward(remote_port, window, cx),
            Choice::Action(palette::Action::ToggleDetails) => cluster.toggle_details(window, cx),
            Choice::Action(palette::Action::ClearFilter) => cluster.clear_filter(window, cx),
            Choice::Action(palette::Action::CopyName) => {
                if let Some(selected) = cluster.selected(cx) {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected.name.clone()));
                    tracing::info!(object = %selected, "copied name");
                }
            }
            // Handled above, before the cluster was required.
            Choice::Cluster(_)
            | Choice::Action(
                palette::Action::ToggleTheme
                | palette::Action::OpenSettings
                | palette::Action::GlobalSearch
                | palette::Action::OpenAppLogs
                | palette::Action::OpenShortcuts
                | palette::Action::NewTab
                | palette::Action::SplitRight
                | palette::Action::SplitDown
                | palette::Action::DetachTab
                | palette::Action::MergeToMain
                | palette::Action::CloseTab,
            ) => {}
        });

        cx.notify();
    }

    /// The palette, over a scrim that dismisses it.
    fn render_palette(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .absolute()
            .inset_0()
            .bg(gpui_kit::black().opacity(0.35))
            .flex()
            .flex_col()
            .items_center()
            .pt(px(120.))
            .id("palette-scrim")
            .on_click(cx.listener(|view, _, _, cx| {
                view.palette_open = false;
                cx.notify();
            }))
            .child(
                // The palette itself must not take the scrim's dismiss click.
                div().id("palette").occlude().child(self.palette.clone()),
            )
    }

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // TitleBar marks its content as a native window drag area. Each
        // control must occlude that hitbox so Windows delivers client clicks
        // to the button instead of treating them as caption interactions.
        let title_bar = TitleBar::new().on_close_window(cx.listener(|view, _, window, cx| {
            view.request_close_window(window, cx);
        }));

        title_bar.child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .px_2()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .child(
                            Button::new("toggle-sidebar")
                                .occlude()
                                .ghost()
                                .small()
                                .icon(if self.sidebar_collapsed {
                                    IconName::PanelLeftOpen
                                } else {
                                    IconName::PanelLeftClose
                                })
                                .tooltip(crate::i18n::text(if self.sidebar_collapsed {
                                    "Expand sidebar"
                                } else {
                                    "Collapse sidebar"
                                }))
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.sidebar_collapsed = !app.sidebar_collapsed;
                                    cx.notify();
                                })),
                        )
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Beacon"))
                        .when(!cfg!(target_os = "macos"), |bar| {
                            bar.child(application_menu())
                        }),
                ),
        )
    }

    fn context_entry(&self, id: &ClusterId) -> Option<&ContextEntry> {
        self.contexts.as_ref().ok()?.get(id)
    }

    fn base_cluster_name<'a>(&'a self, id: &'a ClusterId) -> &'a str {
        if let Some(settings) = self.preferences.clusters.get(id.as_str())
            && !settings.alias.is_empty()
        {
            return &settings.alias;
        }
        self.context_entry(id)
            .map_or_else(|| id.display_name(), ContextEntry::display_name)
    }
    fn cluster_display_name(&self, id: &ClusterId) -> String {
        let name = self.base_cluster_name(id);
        self.source_labels
            .get(id)
            .map_or_else(|| name.to_string(), |source| format!("{name} · {source}"))
    }

    fn cluster_description(&self, id: &ClusterId) -> String {
        match self.context_entry(id) {
            Some(entry) => format!(
                "{}\nContext: {}\nCluster: {}",
                entry.label(),
                id.context_name(),
                entry.cluster
            ),
            None => crate::i18n::message(
                "messages.context",
                &[("value0", (id.context_name()).to_string())],
            )
            .to_string(),
        }
    }

    /// Stable cluster colours tie each tab to its row in the sidebar.
    fn cluster_color(&self, id: &ClusterId, cx: &App) -> Hsla {
        let index = self
            .contexts
            .as_ref()
            .ok()
            .and_then(|contexts| contexts.entries().iter().position(|entry| &entry.id == id))
            .unwrap_or(0);
        crate::theme::cluster_color(index, cx.theme().is_dark())
    }

    fn reveal_source(&mut self, id: &ClusterId, cx: &mut Context<Self>) {
        let source = crate::sources::store(cx)
            .read(cx)
            .catalog
            .source_for(id)
            .map_or_else(|| "unavailable".to_string(), |source| source.id.clone());
        if self.closed_sources.remove(&source) {
            cx.notify();
        }
    }

    fn toggle_source(&mut self, source: String, cx: &mut Context<Self>) {
        if !self.closed_sources.remove(&source) {
            self.closed_sources.insert(source);
        }
        cx.notify();
    }

    /// The cluster tree belongs to the window, not to a tab. The expanded
    /// cluster borrows only its resource navigation from the active view.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.tabs.get(self.active).map(|tab| tab.cluster.clone());
        let (search, mut resources, searching) = self
            .cluster()
            .map(|cluster| {
                cluster.update(cx, |view, cx| {
                    (
                        Some(view.sidebar_search()),
                        view.sidebar_items(cx),
                        view.sidebar_search_active(),
                    )
                })
            })
            .unwrap_or((None, Vec::new(), false));
        let ids: Vec<ClusterId> = self
            .contexts
            .as_ref()
            .map(|contexts| {
                contexts
                    .entries()
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let catalog = crate::sources::store(cx).read(cx).catalog.clone();
        let multiple_sources = ids
            .iter()
            .map(|id| {
                catalog
                    .source_for(id)
                    .map_or("unavailable", |source| source.id.as_str())
            })
            .collect::<BTreeSet<_>>()
            .len()
            > 1;
        let source_labels = multiple_sources
            && self.preferences.context_display == crate::settings::ContextDisplay::SourceLabels;
        let mut rows = ids
            .into_iter()
            .map(|id| {
                let source_group = catalog
                    .source_for(&id)
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| "unavailable".into());
                let selected = active.as_ref() == Some(&id);
                let color = self.cluster_color(&id, cx);
                let connected = self.connections.read(cx).sessions.contains_key(&id);
                let can_export =
                    catalog.targets.contains_key(&id) && !self.cluster_exports.contains(&id);
                let target = id.clone();
                let menu_target = id.clone();
                let menu_view = cx.entity().downgrade();
                let can_disconnect = connected
                    || self
                        .tabs
                        .iter()
                        .any(|tab| tab.cluster == id && matches!(tab.state, TabState::Connecting));
                let is_eks = self
                    .context_entry(&id)
                    .is_some_and(|entry| entry.eks().is_some());
                let icon = self
                    .preferences
                    .clusters
                    .get(id.as_str())
                    .map(|c| c.icon.clone())
                    .unwrap_or_default();
                let favorite_cluster = self.preferences.favorites.clusters.contains(id.as_str());
                let mut description = self.cluster_description(&id);
                if let Some(source) = catalog.source_for(&id) {
                    description.push_str(&format!("\nSource: {}", source.name));
                    if let Some(context) = source
                        .contexts
                        .iter()
                        .find(|context| context.entry.id == id)
                    {
                        description.push_str(&format!(
                            "\nFile: {}\nAPI Server: {}",
                            context.file.display(),
                            context.server
                        ));
                    }
                } else if let Some(source) = self.source_labels.get(&id) {
                    description.push_str(&format!("\nSource: {source} (unavailable)"));
                }
                let source_name = source_labels.then(|| {
                    catalog
                        .source_for(&id)
                        .map(|source| {
                            if source.id == "system" {
                                "System".into()
                            } else {
                                source.name.clone()
                            }
                        })
                        .or_else(|| self.source_labels.get(&id).cloned())
                        .unwrap_or_else(|| "Unavailable".into())
                });
                let tooltip_id = SharedString::from(format!("cluster-info-{id}"));
                let file_label = catalog.source_for(&id).and_then(|source| {
                    source
                        .contexts
                        .iter()
                        .find(|context| context.entry.id == id)
                        .and_then(|context| {
                            context
                                .file
                                .strip_prefix(std::path::Path::new(&source.location))
                                .ok()
                        })
                        .filter(|file| !file.as_os_str().is_empty())
                        .map(|file| file.display().to_string())
                });
                let row = SidebarMenuItem::new(self.base_cluster_name(&id).to_string())
                    .accessibility_label(self.cluster_display_name(&id))
                    .label_style(div().truncate().style().clone())
                    .when(source_labels && file_label.is_some(), |row| {
                        row.min_h(px(44.))
                    })
                    .icon(crate::settings::icon(&icon).text_color(color))
                    .active(selected)
                    .click_to_open(true)
                    .default_open(selected)
                    .children(if selected {
                        std::mem::take(&mut resources)
                    } else {
                        Vec::new()
                    })
                    .suffix(move |_, cx| {
                        let description = description.clone();
                        h_flex()
                            .id(tooltip_id.clone())
                            .gap_2()
                            .text_color(cx.theme().muted_foreground)
                            .when_some(source_name.clone(), |row, source| {
                                row.child(
                                    v_flex()
                                        .id(format!("context-source-label-{id}"))
                                        .test_support()
                                        .max_w(px(80.))
                                        .min_w_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(cx.theme().muted)
                                        .text_xs()
                                        .child(div().truncate().child(source))
                                        .when_some(file_label.clone(), |label, file| {
                                            label.child(div().truncate().child(file))
                                        }),
                                )
                            })
                            .when(!source_labels, |row| {
                                row.when_some(file_label.clone(), |row, file| {
                                    row.child(div().text_xs().max_w(px(90.)).truncate().child(file))
                                })
                            })
                            .when(is_eks && !source_labels, |row| {
                                row.child(div().text_xs().child("EKS"))
                            })
                            .child(if connected {
                                div()
                                    .size(px(7.))
                                    .rounded_full()
                                    .bg(cx.theme().tone(Tone::Healthy))
                                    .into_any_element()
                            } else {
                                div().child("›").into_any_element()
                            })
                            .tooltip(move |window, cx| {
                                Tooltip::new(description.clone()).build(window, cx)
                            })
                    })
                    .context_menu(move |menu, _, _| {
                        let favorite_id = menu_target.clone();
                        let target = menu_target.clone();
                        let view = menu_view.clone();
                        let reconnect_target = menu_target.clone();
                        let reconnect_view = menu_view.clone();
                        let settings_target = menu_target.clone();
                        let export_target = menu_target.clone();
                        let export_view = menu_view.clone();
                        let permissions_target = menu_target.clone();
                        let permissions_connections = menu_view.clone();
                        menu.item(
                            PopupMenuItem::new(crate::i18n::text(if favorite_cluster {
                                "Remove favorite"
                            } else {
                                "Add to favorites"
                            }))
                            .on_click(move |_, _, cx| {
                                if let Err(error) =
                                    crate::global_search::toggle_cluster(&favorite_id, cx)
                                {
                                    tracing::error!(%error,"could not save cluster favorite");
                                }
                            }),
                        )
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Cluster settings…")).on_click(
                                move |_, _, cx| {
                                    crate::preferences::cluster(settings_target.clone(), cx)
                                },
                            ),
                        )
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Export cluster…"))
                                .icon(gpui_kit::assets::IconName::Download)
                                .disabled(!can_export)
                                .on_click(move |_, window, cx| {
                                    let _ = export_view.update(cx, |app, cx| {
                                        app.export_cluster(export_target.clone(), window, cx)
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Permissions…"))
                                .disabled(!connected)
                                .on_click(move |_, _, cx| {
                                    let _ = permissions_connections.update(cx, |app, cx| {
                                        let session = app
                                            .connections
                                            .read(cx)
                                            .sessions
                                            .get(&permissions_target)
                                            .cloned();
                                        if let Some(session) = session {
                                            crate::permissions::open(
                                                session,
                                                beacon_kube::rbac::Subject::Current,
                                                beacon_kube::rbac::Query {
                                                    verb: "list".into(),
                                                    resource: "pods".into(),
                                                    ..Default::default()
                                                },
                                                cx,
                                            );
                                        }
                                    });
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Disconnect"))
                                .disabled(!can_disconnect)
                                .on_click(move |_, window, cx| {
                                    let _ = view
                                        .update(cx, |app, cx| app.disconnect(&target, window, cx));
                                }),
                        )
                        .item(
                            PopupMenuItem::new(crate::i18n::text("Reconnect")).on_click(
                                move |_, window, cx| {
                                    let _ = reconnect_view.update(cx, |app, cx| {
                                        app.reconnect(reconnect_target.clone(), window, cx)
                                    });
                                },
                            ),
                        )
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.go_to(target.clone(), window, cx);
                    }));
                (source_group, row)
            })
            .collect::<Vec<_>>();
        let grouped = multiple_sources
            && self.preferences.context_display == crate::settings::ContextDisplay::SourceGroups;
        let sidebar_id = if searching {
            "cluster-tree-search"
        } else {
            "cluster-tree"
        };
        if !grouped {
            return Sidebar::new(sidebar_id)
                .collapsible(false)
                .w_full()
                .when_some(search, |sidebar, search| {
                    sidebar.header(Input::new(&search).small())
                })
                .child(SidebarMenu::new().children(rows.into_iter().map(|(_, row)| row)))
                .into_any_element();
        }
        let mut groups = Vec::new();
        for source in &catalog.statuses {
            let mut group_rows = Vec::new();
            let mut index = 0;
            while index < rows.len() {
                if rows[index].0 == source.id {
                    group_rows.push(rows.remove(index).1);
                } else {
                    index += 1;
                }
            }
            if !group_rows.is_empty() {
                groups.push(crate::context_sidebar::SourceGroup::new(
                    source.id.clone(),
                    source.name.clone(),
                    if matches!(
                        self.preferences
                            .kubeconfigs
                            .sources
                            .iter()
                            .find(|entry| entry.id == source.id)
                            .map(|entry| &entry.kind),
                        Some(beacon_kube::sources::SourceKind::Directory { .. })
                    ) {
                        gpui_kit::assets::IconName::Folder
                    } else {
                        gpui_kit::assets::IconName::FileKey
                    },
                    self.closed_sources.contains(&source.id),
                    group_rows,
                    cx.listener({
                        let id = source.id.clone();
                        move |view, _, _, cx| {
                            view.toggle_source(id.clone(), cx);
                        }
                    }),
                ));
            }
        }
        if !rows.is_empty() {
            groups.push(crate::context_sidebar::SourceGroup::new(
                "unavailable".into(),
                "Source unavailable".into(),
                gpui_kit::assets::IconName::Unlink,
                self.closed_sources.contains("unavailable"),
                rows.into_iter().map(|(_, row)| row).collect(),
                cx.listener(|view, _, _, cx| view.toggle_source("unavailable".into(), cx)),
            ));
        }

        // Search replaces the section list. Give it separate keyed expansion
        // state, or its "Matches" row could inherit a different category's
        // open state and pass that state back when the query is cleared.
        Sidebar::new(sidebar_id)
            .collapsible(false)
            .w_full()
            .when_some(search, |sidebar, search| {
                sidebar.header(Input::new(&search).small())
            })
            .children(groups)
            .into_any_element()
    }

    fn render_workspace(&mut self, cx: &mut Context<Self>) -> AnyElement {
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

    fn tab_title(&self, tab: &Tab, cx: &App) -> SharedString {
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

    fn set_activity_open(
        &mut self,
        menu: ActivityMenu,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !open && self.activity_open != Some(menu) {
            return;
        }
        self.activity_open = open.then_some(menu);
        self.activity_refresh = None;
        if open {
            // Only refresh the inspector while it is visible. This reads the
            // existing registry; it never lists resources or adds watches.
            self.activity_refresh = Some(cx.spawn_in(window, async |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    fn render_activity_menu(
        &self,
        menu: ActivityMenu,
        count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let opening = cx.entity().downgrade();
        let view = opening.clone();
        let (id, label, tooltip) = match menu {
            ActivityMenu::Watches => (
                "status-watches",
                "watches",
                "View watches in the current cluster",
            ),
            ActivityMenu::Clusters => ("status-clusters", "clusters", "View connected clusters"),
        };
        Popover::new(id)
            .anchor(Anchor::BottomRight)
            .open(self.activity_open == Some(menu))
            .on_open_change(move |open, window, cx| {
                let _ = opening.update(cx, |view, cx| {
                    view.set_activity_open(menu, *open, window, cx)
                });
            })
            .trigger(
                Button::new((id, 0usize))
                    .ghost()
                    .xsmall()
                    .h(px(20.))
                    .label(crate::i18n::message(
                        if label == "watches" {
                            "status.watches_count"
                        } else {
                            "status.clusters_count"
                        },
                        &[("count", count.to_string())],
                    ))
                    .tooltip(crate::i18n::text(tooltip)),
            )
            .content(move |_, _, cx| {
                let Some(app) = view.upgrade() else {
                    return div().into_any_element();
                };
                let app = app.read(cx);
                match menu {
                    ActivityMenu::Watches => match app.cluster() {
                        Some(cluster) => crate::activity::watches(cluster.read(cx).session(), cx),
                        None => crate::activity::panel(
                            "Watches (0)".into(),
                            "No connected cluster in the active tab.",
                            cx,
                        )
                        .into_any_element(),
                    },
                    ActivityMenu::Clusters => app.render_clusters(view.clone(), cx),
                }
            })
    }

    fn render_clusters(&self, view: WeakEntity<Self>, cx: &App) -> AnyElement {
        let mut sessions: Vec<_> = self.connections.read(cx).sessions.values().collect();
        sessions.sort_by_key(|session| session.id());
        let active = self.tabs.get(self.active).map(|tab| &tab.cluster);
        let rows = sessions.iter().map(|session| {
            let id = session.id().clone();
            let current = active == Some(&id);
            let tabs = self.tabs.iter().filter(|tab| tab.cluster == id).count();
            let health = session.health().borrow().clone();
            let target = id.clone();
            let view = view.clone();
            v_flex()
                .id(SharedString::from(format!("activity-cluster-{id}")))
                .gap_1()
                .p_2()
                .rounded_md()
                .cursor_pointer()
                .hover(|row| row.bg(cx.theme().muted))
                .when(current, |row| row.bg(cx.theme().muted))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(7.))
                                .rounded_full()
                                .bg(cx.theme().tone(crate::activity::health_tone(&health))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::MEDIUM)
                                .child(self.cluster_display_name(&id).to_string()),
                        )
                        .when(current, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(cx.theme().primary)
                                    .child(crate::i18n::text("Current")),
                            )
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "Kubernetes {} · {}",
                            session.version(),
                            session.server()
                        )),
                )
                .when_some(
                    self.context_entry(&id).and_then(ContextEntry::eks),
                    |row, eks| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("EKS · {} · {}", eks.region, eks.account_id)),
                        )
                    },
                )
                .child(div().text_xs().child(format!(
                    "{} · {tabs} tabs · {} watches · {} forwarding",
                    crate::i18n::text(health.label()),
                    session.active_watches(),
                    session.forwards().len(),
                )))
                .when_some(health.reason(), |row, reason| {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().tone(Tone::Warning))
                            .child(copyable_text("connection-reason", reason.to_string())),
                    )
                })
                .on_click(move |_, window, cx| {
                    let _ = view.update(cx, |app, cx| {
                        app.activity_open = None;
                        app.activity_refresh = None;
                        app.go_to(target.clone(), window, cx);
                    });
                })
        });
        crate::activity::panel(
            crate::i18n::message(
                "messages.clusters",
                &[("value0", (sessions.len()).to_string())],
            )
            .to_string(),
            "Connected sessions · click a cluster to open its tab",
            cx,
        )
        .child(
            div()
                .id("cluster-activity-list")
                .min_h_0()
                .overflow_y_scrollbar()
                .child(v_flex().gap_1().children(rows))
                .when(sessions.is_empty(), |list| {
                    list.child(crate::i18n::text("No connected clusters yet."))
                }),
        )
        .into_any_element()
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.tabs.get(self.active);
        let name = active.map(|tab| {
            if let Some(settings) = self.preferences.clusters.get(tab.cluster.as_str())
                && !settings.alias.is_empty()
            {
                return settings.alias.as_str();
            }
            self.context_entry(&tab.cluster)
                .map_or_else(|| tab.cluster.display_name(), ContextEntry::cluster_name)
        });
        let mut description = active
            .map(|tab| self.cluster_description(&tab.cluster))
            .unwrap_or_default();
        let (tone, status, watches) = match active.map(|tab| &tab.state) {
            None => (
                Tone::Unknown,
                if self.connections.read(cx).sessions.is_empty() {
                    "no cluster selected"
                } else {
                    "no tab open"
                }
                .to_string(),
                0,
            ),
            Some(TabState::Disconnected) => (
                Tone::Unknown,
                format!("{} · disconnected", name.unwrap_or_default()),
                0,
            ),
            Some(TabState::Connecting) => (
                Tone::Progressing,
                format!("{} · connecting", name.unwrap_or_default()),
                0,
            ),
            Some(TabState::Failed(reason)) => {
                description.push_str(&format!("\n{reason}"));
                (
                    Tone::Critical,
                    format!("{} · disconnected", name.unwrap_or_default()),
                    0,
                )
            }
            Some(TabState::Files(files)) => {
                let files = files.read(cx);
                let session = &files.session;
                description.push_str(&format!("\nAPI server: {}", session.server()));
                (
                    Tone::Healthy,
                    crate::i18n::message(
                        "messages.kubernetes_files",
                        &[
                            ("value0", (name.unwrap_or_default()).to_string()),
                            ("value1", (session.version()).to_string()),
                        ],
                    )
                    .to_string(),
                    session.active_watches(),
                )
            }
            Some(TabState::Connected(cluster)) => {
                let cluster = cluster.read(cx);
                let session = cluster.session();
                let health = cluster.health();
                description.push_str(&format!("\nAPI server: {}", session.server()));
                if let Some(reason) = health.reason() {
                    description.push_str(&format!("\n{reason}"));
                }
                let mut status = format!(
                    "{} · Kubernetes {} · {}",
                    name.unwrap_or_default(),
                    session.version(),
                    crate::i18n::text(health.label())
                );
                if self.tabs.len() > 1 {
                    status.push_str(&format!(" · {} tabs", self.tabs.len()));
                }
                let forwards = session.forwards().len();
                if forwards > 0 {
                    status.push_str(&format!(" · {forwards} forwarding"));
                }
                (
                    crate::activity::health_tone(health),
                    status,
                    session.active_watches(),
                )
            }
        };

        let has_update =
            crate::updates::maybe_store(cx).is_some_and(|store| store.read(cx).status.has_update());
        let update_color = cx.theme().resource_link();
        let copy_description = description.clone();
        h_flex()
            .w_full()
            .h(px(24.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().table_header())
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .id("app-version")
                            .test_support()
                            .child(format!("Beacon {}", env!("CARGO_PKG_VERSION"))),
                    )
                    .when(has_update, |version| {
                        version.child(
                            StatusButton::new("open-updates")
                                .h(px(18.))
                                .px_1p5()
                                .gap_1()
                                .rounded_full()
                                .bg(update_color.opacity(0.12))
                                .text_color(update_color)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .hover(move |button| button.bg(update_color.opacity(0.2)))
                                .accessibility_label(crate::i18n::text(
                                    "Update available — open Updates settings",
                                ))
                                .tooltip(|window, cx| {
                                    Tooltip::new(
                                        "A new version is available. Open Updates settings.",
                                    )
                                    .build(window, cx)
                                })
                                .child(
                                    Icon::new(gpui_kit::assets::IconName::Download).size(px(11.)),
                                )
                                .child(crate::i18n::text("Update"))
                                .on_click(|_, _, cx| crate::preferences::updates(cx)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(7.))
                            .rounded_full()
                            .bg(cx.theme().tone(tone)),
                    )
                    .child(
                        div()
                            .id("cluster-status")
                            .min_w_0()
                            .truncate()
                            .child(status)
                            .tooltip(move |window, cx| {
                                Tooltip::new(description.clone()).build(window, cx)
                            })
                            .context_menu(move |menu, _, _| {
                                menu.item(copy_item(
                                    "Copy connection details",
                                    copy_description.clone(),
                                ))
                            }),
                    )
                    .child(div().flex_shrink_0().child(self.render_activity_menu(
                        ActivityMenu::Watches,
                        watches,
                        cx,
                    )))
                    .child(div().flex_shrink_0().child(self.render_activity_menu(
                        ActivityMenu::Clusters,
                        self.connections.read(cx).sessions.len(),
                        cx,
                    ))),
            )
    }
}

impl Render for BeaconApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = cx.entity_id();
        if let Some(entry) = cx.global::<WorkspaceWindows>().windows.get(&id) {
            entry.bounds.set(window.bounds());
            entry.panes.borrow_mut().clear();
            entry.tabs.borrow_mut().clear();
        }
        div()
            .id("beacon-workspace")
            .key_context("BeaconWorkspace")
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _cx| {
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            Self::finish_drag(event, phase, id, window, cx)
                        });
                        window.on_key_event(|event: &KeyDownEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture
                                && event.keystroke.key == "escape"
                                && cx.global::<WorkspaceWindows>().drag.is_some()
                            {
                                cx.global_mut::<WorkspaceWindows>().drag = None;
                                cx.global_mut::<WorkspaceWindows>().drop_target = None;
                                cx.stop_active_drag(window);
                                cx.refresh_windows();
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .on_drag_move(cx.listener(Self::drag_move))
            .on_action(
                cx.listener(|view, _: &TogglePalette, window, cx| view.toggle_palette(window, cx)),
            )
            .on_action(
                cx.listener(|view, _: &GlobalSearch, window, cx| {
                    view.open_global_search(window, cx)
                }),
            )
            .on_action(cx.listener(|view, _: &NewTab, window, cx| view.new_tab(window, cx)))
            .on_action(
                cx.listener(|view, _: &CloseTab, window, cx| view.close_tab_or_quit(window, cx)),
            )
            .on_action(cx.listener(|view, _: &NextTab, window, cx| view.step(true, window, cx)))
            .on_action(
                cx.listener(|view, _: &PreviousTab, window, cx| view.step(false, window, cx)),
            )
            .on_action(cx.listener(|app, _: &SplitRight, window, cx| {
                if let Some(id) = app.tabs.get(app.active).map(|tab| tab.id) {
                    app.split_tab(id, Direction::Right, window, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &SplitDown, window, cx| {
                if let Some(id) = app.tabs.get(app.active).map(|tab| tab.id) {
                    app.split_tab(id, Direction::Down, window, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &DetachTab, window, cx| {
                if let Some(id) = app.tabs.get(app.active).map(|tab| tab.id) {
                    app.detach_tab(id, None, window, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &MergeToMain, window, cx| {
                if let Some(id) = app.tabs.get(app.active).map(|tab| tab.id) {
                    app.merge_to_main(id, window, cx);
                }
            }))
            // Handled here rather than in ClusterView, which is where it
            // belongs and where it does not work: an action travels from the
            // focused node *upwards*, and ClusterView is a child of the node
            // that holds focus, not an ancestor of it.
            .on_action(cx.listener(|view, _: &CloseDetail, window, cx| {
                if window.has_active_sheet(cx) {
                    window.close_sheet(cx);
                    return;
                }
                if let Some(cluster) = view.cluster() {
                    cluster.update(cx, |cluster, cx| cluster.close_detail(window, cx));
                }
            }))
            .child(
                v_flex()
                    .size_full()
                    .child(self.render_title_bar(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.render_workspace(cx)),
                    )
                    .child(self.render_status_bar(cx)),
            )
            .when(self.palette_open, |this| {
                // Deferred so it paints over the table rather than under it.
                this.child(deferred(self.render_palette(cx)))
            })
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tab_duplication_tests;

#[cfg(all(test, feature = "ui-tests"))]
mod tab_title_tests;

#[cfg(all(test, feature = "ui-tests"))]
#[path = "app/window_state_tests.rs"]
mod window_state_tests;

#[cfg(all(test, feature = "ui-tests"))]
mod rendering_tests {
    use super::*;
    use crate::feature_test_support as support;
    use crate::feature_test_support::OpenTestWindow as _;
    use gpui_kit::test::TestWindowExt as _;

    #[::core::prelude::v1::test]
    fn version_update_badge_stays_adjacent_and_opens_the_updates_section() {
        use crate::updates::Status;
        use beacon_updater::{Asset, Format, Release};

        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        cx.update(|cx| {
            crate::settings::store(cx).update(cx, |settings, _| {
                settings.preferences.updates.auto_check = false;
                settings.preferences.proxy =
                    beacon_kube::connection::Proxy::Custom("://invalid".into());
            });
            crate::updates::init(cx);
        });
        let window = cx
            .open_test_window(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    window.set_view_retention(false);
                    cx.new(|cx| BeaconApp::new(window, cx))
                })
            })
            .0;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("open-updates").is_none());
        })
        .unwrap();
        let release = Release {
            version: "9.9.9".parse().unwrap(),
            notes: "A newer version".into(),
            page: "https://example.invalid/release".parse().unwrap(),
            asset: Asset {
                url: "https://example.invalid/package".parse().unwrap(),
                signature: String::new(),
                size: 1024,
                format: Format::App,
            },
        };
        cx.update(|cx| {
            crate::updates::store(cx).update(cx, |updater, cx| {
                updater.installation = beacon_updater::Installation::Managed;
                updater.status = Status::Available(release.clone());
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let version = window.find("app-version").bounds();
            let badge = window.find("open-updates");
            assert!(badge.visible());
            assert_eq!(badge.role(), Some(Role::Button));
            assert!(badge.bounds().left() >= version.right());
            assert!(badge.bounds().left() - version.right() <= px(12.));
            assert!(badge.bounds().size.height <= px(24.));
            window.click("open-updates", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let settings = cx
            .windows()
            .into_iter()
            .find(|other| other != &window)
            .expect("Update should open application settings");
        cx.update_window(settings, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("check-updates").visible());
            assert!(window.try_find("get-update-package").is_none());
            window.click("settings-appearance", cx);
            window.render_frame(cx);
            assert!(window.try_find("get-update-package").is_none());
        })
        .unwrap();
        cx.update(|cx| {
            crate::updates::store(cx).update(cx, |updater, cx| {
                updater.cancel(cx);
                updater.status = Status::Available(release.clone());
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.click("open-updates", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 2, "reuse the open settings window");
        cx.update_window(settings, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("check-updates").visible());
            assert!(window.try_find("get-update-package").is_none());
        })
        .unwrap();
        for (status, visible) in [
            (
                Status::Downloading {
                    release: release.clone(),
                    received: 512,
                    total: 1024,
                },
                true,
            ),
            (
                Status::Failed {
                    message: "Download interrupted".into(),
                    release: Some(release),
                },
                true,
            ),
            (Status::Current, false),
            (
                Status::Failed {
                    message: "Check interrupted".into(),
                    release: None,
                },
                false,
            ),
        ] {
            cx.update(|cx| {
                crate::updates::store(cx).update(cx, |updater, cx| {
                    updater.cancel(cx);
                    updater.status = status;
                    cx.notify();
                });
            });
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(window.try_find("open-updates").is_some(), visible);
            })
            .unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn overview_is_explicit_reuses_its_tab_and_resource_navigation_preserves_it() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        let (fixture, session) = support::fixture(cx, "overview-navigation", vec![]);
        let (window, app) = cx.open_test_window(|cx| {
            let session = session.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                window.set_view_retention(false);
                cx.new(|cx| {
                    let mut app = BeaconApp::new(window, cx);
                    app.connections.update(cx, |state, _| {
                        state.sessions.insert(session.id().clone(), session.clone());
                    });
                    app.open(session.id().clone(), window, cx);
                    assert!(app.cluster().unwrap().read(cx).is_idle());
                    assert_eq!(app.tabs.len(), 1);
                    app.go_to_overview(session.id().clone(), false, window, cx);
                    app
                })
            })
        });
        support::render_until(cx, window, |window| {
            window.find("overview-stat-Nodes").visible()
        });
        cx.update_window(window, |_, window, cx| {
            window.click("overview-stat-Nodes", cx);
        })
        .unwrap();
        support::settle(cx, |cx| app.read_with(cx, |app, _| app.tabs.len() == 2));
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |app, cx| {
                assert_eq!(app.tabs.len(), 2);
                assert_eq!(
                    app.cluster()
                        .unwrap()
                        .read(cx)
                        .kind()
                        .unwrap()
                        .resource
                        .kind,
                    "Node"
                );
                app.go_to_overview(session.id().clone(), false, window, cx);
                assert_eq!(app.tabs.len(), 2);
                let overview = app.cluster().unwrap();
                assert_eq!(overview.read(cx).navigation().2, Mode::Overview);
                app.go_to_overview(session.id().clone(), true, window, cx);
                assert_eq!(app.tabs.len(), 3);
                let id = app.tabs[app.active].id;
                let tab = app.take_tab(id, window, cx).unwrap();
                app.receive_tab(tab, app.layout.focused, None, None, window, cx);
                assert_eq!(app.tabs.len(), 3);
                assert_eq!(
                    app.cluster().unwrap().read(cx).navigation().2,
                    Mode::Overview
                );
                app.disconnect(session.id(), window, cx);
            });
        })
        .unwrap();
        support::settle(cx, |cx| {
            app.read_with(cx, |app, _| {
                app.tabs
                    .iter()
                    .all(|tab| matches!(tab.state, TabState::Disconnected))
            })
        });
        app.read_with(cx, |app, _| {
            assert_eq!(
                app.tabs
                    .iter()
                    .filter(|tab| tab.initial_mode == Mode::Overview)
                    .count(),
                2
            )
        });
        assert!(
            !fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|(line, _)| line.starts_with("PATCH") || line.starts_with("DELETE"))
        );
    }

    #[::core::prelude::v1::test]
    fn context_sources_layouts_update_all_windows_and_groups_collapse_without_connecting() {
        use beacon_kube::sources::{self, Source, SourceKind};
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        let mut sources_preferences = sources::Preferences {
            system_enabled: false,
            ..Default::default()
        };
        for (id, name) in [("local", "Local"), ("team", "Platform")] {
            let path = directory.path().join(format!("{id}.yaml"));
            std::fs::write(&path,"apiVersion: v1\nkind: Config\nclusters:\n- name: fixture\n  cluster:\n    server: https://example.invalid\ncontexts:\n- name: shared\n  context:\n    cluster: fixture\n").unwrap();
            sources_preferences.sources.push(Source {
                id: id.into(),
                name: name.into(),
                kind: SourceKind::File { path },
                enabled: true,
                excluded: Default::default(),
            });
        }
        let folder = directory.path().join("environments");
        std::fs::create_dir(&folder).unwrap();
        std::fs::copy(directory.path().join("local.yaml"), folder.join("dev.yaml")).unwrap();
        sources_preferences.sources.push(Source {
            id: "environments".into(),
            name: "Environments".into(),
            kind: SourceKind::Directory {
                path: folder,
                recursive: false,
                patterns: "*.yaml".into(),
            },
            enabled: true,
            excluded: Default::default(),
        });
        let catalog = sources::load(&sources_preferences, directory.path(), &[]);
        let ids: Vec<_> = catalog
            .contexts
            .entries()
            .iter()
            .map(|entry| entry.id.clone())
            .collect();
        cx.update(|cx| {
            crate::settings::store(cx).update(cx, |settings, _| {
                settings.preferences.kubeconfigs = sources_preferences.clone()
            });
            crate::sources::store(cx).update(cx, |state, _| {
                state.labels = catalog.labels();
                state.catalog = Arc::new(catalog);
            });
        });
        let windows: Vec<_> = (0..2)
            .map(|_| {
                cx.open_test_window(|cx| {
                    gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                        window.set_view_retention(false);
                        cx.new(|cx| BeaconApp::new(window, cx))
                    })
                })
                .0
            })
            .collect();
        for window in &windows {
            support::render_until(cx, *window, |window| {
                window
                    .try_find("toggle-source-team")
                    .is_some_and(|item| item.visible())
            });
        }
        cx.update_window(windows[0], |_, window, cx| {
            let header = window.find("toggle-source-local").bounds();
            let cluster = window.find("source-rows-local-0").bounds();
            let next_header = window.find("toggle-source-team").bounds();
            assert!(
                cluster.left() >= header.left() + px(20.),
                "clusters must be nested below their source: {header:?}, {cluster:?}"
            );
            assert!(cluster.right() <= header.right() + px(1.));
            assert_eq!(next_header.left(), header.left());
            window.click("toggle-source-team", cx);
            assert!(window.find("source-rows-local-0").visible());
            assert!(window.try_find("source-rows-team-0").is_none());
            assert!(
                cx.global::<SharedConnections>()
                    .0
                    .read(cx)
                    .sessions
                    .is_empty()
            );
            let mut preferences = crate::settings::store(cx).read(cx).preferences.clone();
            preferences.context_display = crate::settings::ContextDisplay::SourceLabels;
            crate::settings::save(preferences, window, cx).unwrap();
        })
        .unwrap();
        for window in &windows {
            support::render_until(cx, *window, |window| {
                window
                    .try_find(format!("context-source-label-{}", ids[0]))
                    .is_some_and(|item| item.visible())
            });
            cx.update_window(*window, |_, window, _| {
                assert!(window.try_find("toggle-source-team").is_none());
                for id in &ids {
                    assert!(window.find(format!("context-source-label-{id}")).visible());
                }
                let label = window
                    .find(format!("context-source-label-{}", ids[2]))
                    .bounds();
                let row = window.find("0-2").bounds();
                assert!(
                    label.top() >= row.top() && label.bottom() <= row.bottom(),
                    "folder source label must stay in its row"
                );
            })
            .unwrap();
        }
        cx.update_window(windows[0], |_, window, cx| {
            let mut preferences = crate::settings::store(cx).read(cx).preferences.clone();
            preferences.kubeconfigs.sources.truncate(1);
            crate::settings::save(preferences, window, cx).unwrap();
        })
        .unwrap();
        for window in &windows {
            support::render_until(cx, *window, |window| {
                window
                    .try_find(format!("context-source-label-{}", ids[0]))
                    .is_none()
            });
            cx.update_window(*window, |_, window, cx| {
                window.render_frame(cx);
                assert!(
                    window
                        .try_find(format!("context-source-label-{}", ids[0]))
                        .is_none()
                );
                window.remove_window();
            })
            .unwrap();
        }
    }

    struct MenuProbe;
    impl Render for MenuProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .size_full()
                .child(TitleBar::new().child(application_menu()))
        }
    }
    #[::core::prelude::v1::test]
    fn caption_menu_opens_and_dispatches_sources_without_losing_its_mouse_down() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        let window = cx
            .open_test_window(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    window.set_view_retention(false);
                    cx.new(|_| MenuProbe)
                })
            })
            .0;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("view-menu", cx);
            window.render_frame(cx);
            assert!(window.find("popup-menu").visible());
            let item = gpui_kit::base::test_support::snapshots(window)
                .into_iter()
                .find(|item| {
                    item.role() == Some(Role::MenuItem)
                        && item.label() == Some("Kubeconfig sources…")
                })
                .unwrap();
            assert_ne!(item.disabled(), Some(true));
            window.click(item.path().last().unwrap().clone(), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let sources = cx
            .windows()
            .into_iter()
            .find(|other| other != &window)
            .expect("the menu action must open Settings");
        support::render_until(cx, sources, |window| {
            window
                .try_find("kubeconfig-sources")
                .is_some_and(|view| view.visible())
        });
        cx.update_window(sources, |_, window, _| window.remove_window())
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn closing_the_empty_main_window_requires_confirmation_and_cancel_preserves_it() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        let (window, app) = cx.open_test_window(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                window.set_view_retention(false);
                cx.new(|cx| {
                    let mut app = BeaconApp::new(window, cx);
                    app.contexts = Ok(Contexts::default());
                    app
                })
            })
        });
        let shortcut = platform_key("cmd-w", "ctrl-w");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.press(shortcut, cx);
            window.render_frame(cx);
            assert!(window.has_active_dialog(cx));
            assert!(window.find("quit-confirmation").visible());
        })
        .unwrap();
        assert!(app.read_with(cx, |app, _| app.quit_prompt_open));
        let mut native = VisualTestContext::from_window(window, cx);
        assert!(!native.simulate_close());
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let id: ElementId = "quit-confirmation".into();
            assert_eq!(
                gpui_kit::base::test_support::snapshots(window)
                    .iter()
                    .filter(|snapshot| snapshot.path().last() == Some(&id))
                    .count(),
                1
            );
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(!window.has_active_dialog(cx));
        })
        .unwrap();
        assert!(!app.read_with(cx, |app, _| app.quit_prompt_open));
        assert!(!native.simulate_close());
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.has_active_dialog(cx));
            window.click("cancel", cx);
            window.render_frame(cx);
            assert!(!window.has_active_dialog(cx));
        })
        .unwrap();
        assert!(!app.read_with(cx, |app, _| app.quit_prompt_open));
        assert!(cx.windows().contains(&window));
    }

    #[::core::prelude::v1::test]
    fn global_quit_from_another_window_keeps_tabs_and_sessions_until_confirmed() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        let (_fixture, session) = support::fixture(cx, "quit-fixture", vec![]);
        let (window, app) = cx.open_test_window(|cx| {
            let session = session.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                window.set_view_retention(false);
                cx.new(|cx| {
                    let mut app = BeaconApp::new(window, cx);
                    app.contexts = Ok(Contexts::default());
                    app.connections.update(cx, |state, _| {
                        state.sessions.insert(session.id().clone(), session.clone());
                    });
                    app.go_to_kind(
                        session.id().clone(),
                        Arc::new(support::kind("", "Pod", "pods")),
                        BTreeSet::from(["default".to_owned()]),
                        window,
                        cx,
                    );
                    app
                })
            })
        });
        let original = app.read_with(cx, |app, _| app.view(0).unwrap().entity_id());
        let auxiliary = support::window(cx);
        cx.update_window(auxiliary, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.dispatch_action(auxiliary, Quit);
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.has_active_dialog(cx));
            assert!(window.find("quit-confirmation").visible());
            window.click("cancel", cx);
            window.render_frame(cx);
        })
        .unwrap();
        app.read_with(cx, |app, cx| {
            assert_eq!(app.tabs.len(), 1);
            assert_eq!(app.view(0).unwrap().entity_id(), original);
            assert!(app.connections.read(cx).sessions.contains_key(session.id()));
            assert!(!app.quit_prompt_open);
        });
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |app, cx| app.focus.focus(window, cx));
            window.render_frame(cx);
            window.press(platform_key("cmd-w", "ctrl-w"), cx);
        })
        .unwrap();
        assert!(app.read_with(cx, |app, _| app.tabs.is_empty() && !app.quit_prompt_open));
        assert!(cx.windows().contains(&window));
    }

    #[::core::prelude::v1::test]
    fn trailing_tab_buttons_are_equal_squares_on_the_same_baseline() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        let (window, _) = cx.open_test_window(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                window.set_view_retention(false);
                cx.new(|cx| {
                    let mut app = BeaconApp::new(window, cx);
                    app.contexts = Ok(Contexts::default());
                    app
                })
            })
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let plus = window.find(("new-tab", 0usize));
            let list = window.find(("tab-list", 0usize));
            assert!(plus.visible() && list.visible());
            assert_eq!(plus.bounds().size, size(px(28.), px(28.)));
            assert_eq!(list.bounds().size, plus.bounds().size);
            assert_eq!(list.bounds().origin.y, plus.bounds().origin.y);
            assert_eq!(list.bounds().origin.x, plus.bounds().right());
        })
        .unwrap();
    }
}

#[cfg(all(test, feature = "ui-tests", unix))]
mod file_workspace_tests {
    use super::*;
    use crate::bridge::Bridge;
    use crate::feature_test_support as support;
    use crate::feature_test_support::OpenTestWindow as _;
    use beacon_kube::test_support::{FileFixture, Fixture};

    #[::core::prelude::v1::test]
    fn files_split_detach_and_merge_keep_the_same_view_and_bound_session() {
        let cx = &mut support::context();
        let directory = tempfile::tempdir().unwrap();
        support::workspace(cx, directory.path());
        let files = FileFixture::new();
        std::fs::write(files.root.join("fixture.txt"), "hello").unwrap();
        let pod = files.pod();
        let (_fixture, session) = cx.read(|cx| Bridge::global(cx).handle()).block_on(async {
            let fixture = Fixture::start(vec![pod.clone()]).await;
            fixture.refuse_exec();
            let session = Arc::new(
                ClusterSession::for_testing(
                    ClusterId::new("workspace-file-fixture"),
                    fixture.url.clone(),
                    vec![],
                )
                .with_file_test_program(files.program.clone()),
            );
            (fixture, session)
        });
        let object: Arc<beacon_kube::DynamicObject> =
            Arc::new(serde_json::from_value(pod).unwrap());
        let (window, app) = cx.open_test_window(|cx| {
            let session = session.clone();
            let object = object.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                window.set_view_retention(false);
                cx.new(|cx| {
                    let mut app = BeaconApp::new(window, cx);
                    app.contexts = Ok(Contexts::default());
                    app.connections.update(cx, |state, _| {
                        state.sessions.insert(session.id().clone(), session.clone());
                    });
                    app.open_files(session.clone(), object.clone(), window, cx);
                    if let TabState::Files(view) = &app.tabs[0].state {
                        view.update(cx, |view, cx| {
                            view.restore_navigation(
                                Some("sidecar".into()),
                                "/".into(),
                                Some("/fixture.txt".into()),
                                window,
                                cx,
                            );
                        });
                    }
                    app
                })
            })
        });
        let first_id = app.read_with(cx, |a, _| a.tabs[0].id);
        support::settle(cx, |cx| {
            app.read_with(cx, |a, cx| {
            matches!(&a.tabs[0].state, TabState::Files(view) if view.read(cx).navigation(cx).2.is_some())
        })
        });
        let navigation = app.read_with(cx, |a, cx| {
            let TabState::Files(view) = &a.tabs[0].state else {
                unreachable!()
            };
            view.read(cx).navigation(cx)
        });
        let duplicate = cx
            .update_window(window, |_, window, cx| {
                app.update(cx, |a, cx| {
                    let id = a.duplicate_tab(first_id, window, cx).unwrap();
                    let (TabState::Files(source), TabState::Files(copy)) =
                        (&a.tabs[0].state, &a.tabs[1].state)
                    else {
                        panic!("duplicate lost Files")
                    };
                    assert_ne!(source.entity_id(), copy.entity_id());
                    assert_eq!(a.layout.panes().len(), 1);
                    assert_eq!(
                        a.layout.pane(a.layout.focused).unwrap().tabs,
                        vec![first_id, id]
                    );
                    id
                })
            })
            .unwrap();
        support::settle(cx, |cx| {
            app.read_with(cx, |a, cx| {
            matches!(&a.tabs[a.index_of(duplicate).unwrap()].state, TabState::Files(view) if view.read(cx).navigation(cx) == navigation)
        })
        });
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |a, cx| {
                a.close(a.index_of(duplicate).unwrap(), window, cx)
            })
        })
        .unwrap();
        cx.update_window(window, |_, w, cx| {
            app.update(cx, |a, cx| {
                a.open_files(session.clone(), object.clone(), w, cx);
                assert_eq!(a.tabs.len(), 1);
                a.split_tab(first_id, Direction::Right, w, cx);
                assert_eq!(a.tabs.len(), 2);
                assert_eq!(a.layout.panes().len(), 2);
            })
        })
        .unwrap();
        let (second_id, view_id) = app.read_with(cx, |a, _| {
            let tab = &a.tabs[1];
            let TabState::Files(view) = &tab.state else {
                panic!("File split opened a resource page");
            };
            (tab.id, view.entity_id())
        });
        cx.update_window(window, |_, w, cx| {
            app.update(cx, |a, cx| a.detach_tab(second_id, None, w, cx))
        })
        .unwrap();
        cx.run_until_parked();
        let (detached, handle) = cx.read(|cx| {
            cx.global::<WorkspaceWindows>()
                .windows
                .values()
                .find(|entry| !entry.main)
                .map(|entry| (entry.view.upgrade().unwrap(), entry.handle))
                .unwrap()
        });
        detached.read_with(cx, |a, cx| {
            assert_eq!(a.tabs.len(), 1);
            let TabState::Files(view) = &a.tabs[0].state else {
                panic!("lost Files on detach");
            };
            assert_eq!(view.entity_id(), view_id);
            assert!(Arc::ptr_eq(&view.read(cx).session, &session));
        });
        cx.update_window(handle, |_, w, cx| {
            detached.update(cx, |a, cx| a.merge_to_main(second_id, w, cx))
        })
        .unwrap();
        cx.run_until_parked();
        app.read_with(cx, |a, _| {
            assert_eq!(a.tabs.len(), 2);
            let TabState::Files(view) = &a.tabs[a.index_of(second_id).unwrap()].state else {
                panic!("lost Files on merge");
            };
            assert_eq!(view.entity_id(), view_id);
        });
        cx.update_window(window, |_, w, cx| {
            app.update(cx, |a, cx| a.disconnect(session.id(), w, cx))
        })
        .unwrap();
        app.read_with(cx, |a, _| {
            assert!(
                a.tabs
                    .iter()
                    .all(|tab| matches!(tab.state, TabState::Disconnected))
            )
        });
    }
}
