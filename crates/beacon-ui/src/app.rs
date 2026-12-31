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

mod close_guard;
mod cluster_export;
mod local_terminal;
mod sidebar;
mod status_bar;
mod workspace_tabs;

use close_guard::request_app_quit;
pub(crate) use close_guard::{return_to_editors, update_blockers};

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
            .icon(gpui_kit::assets::IconName::Menu)
            .accessibility_label(crate::i18n::text("Menu"))
            .tooltip(crate::i18n::text("Menu"))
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
    if crate::terminal::LOCAL_ENABLED && !cfg!(test) {
        let root = crate::settings::store(cx)
            .read(cx)
            .directory
            .join("local-terminals");
        cx.background_executor()
            .spawn(async move { beacon_kube::local_terminal::cleanup(&root) })
            .detach();
        cx.on_app_quit(|_| beacon_kube::local_terminal::wait_for_cleanup())
            .detach();
    }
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
            Some("BeaconWorkspace && !BeaconTerminal && !Sheet && !PopupMenu"),
        ),
    ]);
    // Contextual terminal bindings must follow globals: GPUI resolves the
    // newest matching binding first (notably F1 and Ctrl+Shift+F).
    crate::terminal::init(cx);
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
    _navigation: Option<(Subscription, Subscription)>,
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
    Local(Entity<crate::terminal::TerminalView>),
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
    tab_bars: RefCell<HashMap<PaneId, Bounds<Pixels>>>,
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
    /// Each pane keeps its scroll position when the workspace is split or merged.
    tab_scrolls: HashMap<PaneId, ScrollHandle>,
    layout: Workspace,
    pane_splits: HashMap<u64, Entity<ResizableState>>,
    terminal_panes: HashMap<PaneId, (PaneId, Pixels)>,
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
                tab_bars: RefCell::new(HashMap::new()),
                tabs: RefCell::new(HashMap::new()),
            },
        );
        cx.on_release(move |_, cx| {
            cx.global_mut::<WorkspaceWindows>().windows.remove(&id);
        })
        .detach();
        let sidebar_split = cx.new(|_| ResizableState::default());
        let sidebar_resized = cx.observe(&sidebar_split, |_, _, cx| cx.notify());
        let mut this = Self {
            focus: cx.focus_handle(),
            tab_scrolls: HashMap::from([(0, ScrollHandle::new())]),
            layout: Workspace::default(),
            pane_splits: HashMap::new(),
            terminal_panes: HashMap::new(),
            main_window,
            sidebar_collapsed: false,
            sidebar_split,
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
                sidebar_resized,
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
        let matches_cluster =
            |tab: &Tab| tab.cluster == cluster && !matches!(tab.state, TabState::Local(_));
        if self.tabs.get(self.active).is_some_and(matches_cluster) {
            return;
        }
        match self.tabs.iter().position(|tab| {
            matches_cluster(tab) && self.layout.owner(tab.id) == Some(self.layout.focused)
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
                TabState::Failed(_) | TabState::Files(_) | TabState::Local(_) => false,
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
        self.request_connection_change(cluster.clone(), false, window, cx);
    }

    fn resume_connection(&self, cluster: &ClusterId, cx: &mut Context<Self>) {
        let options = self.preferences.connection(cluster);
        self.connections.update(cx, |state, cx| {
            state.disconnected.remove(cluster);
            state.connect(cluster.clone(), options, cx);
        });
    }

    fn reconnect(&mut self, cluster: ClusterId, window: &mut Window, cx: &mut Context<Self>) {
        self.request_connection_change(cluster, true, window, cx);
    }

    fn change_connection(
        &mut self,
        cluster: ClusterId,
        reconnect: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connections
            .update(cx, |state, cx| state.disconnect(&cluster, cx));
        self.sync_connection(&cluster, window, cx);
        if !reconnect {
            return;
        }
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
            if let TabState::Local(terminal) = &self.tabs[index].state {
                if session.is_none() {
                    terminal.update(cx, |view, cx| view.stop_local(cx));
                }
                // Reconnection never relaunches a local command.
                continue;
            }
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
        if let TabState::Local(view) = &self.tabs[index].state {
            view.update(cx, |v, cx| v.bind_window(window, cx));
            return;
        }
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
                    let tab = event.tab.unwrap_or(crate::detail::DetailTab::Overview);
                    view.update(cx, |view, cx| {
                        view.reveal_target(target.clone(), tab, window, cx)
                    });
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
        let terminals = cx.subscribe_in(
            &view,
            window,
            move |app, _, _: &crate::cluster::LocalTerminalRequested, window, cx| {
                if let Some(index) = app.index_of(id) {
                    app.activate(index, window, cx);
                    app.terminal_from_active(window, cx);
                }
            },
        );
        self.tabs[index]._navigation = Some((navigation, terminals));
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
        if matches!(self.tabs[index].state, TabState::Local(_)) {
            self.focus_tab(window, cx);
        }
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
        self.terminal_panes
            .retain(|pane, _| self.layout.pane(*pane).is_some());
        self.tab_scrolls
            .retain(|id, _| panes.iter().any(|pane| &pane.id == id));
        for pane in &panes {
            let scroll = self.tab_scrolls.entry(pane.id).or_default();
            if let Some(index) = pane.tabs.iter().position(|id| Some(*id) == pane.active) {
                scroll.scroll_to_item(index);
            }
        }
        for tab in &self.tabs {
            if let TabState::Local(view) = &tab.state {
                // A terminal remains visible in another pane. Don't keep
                // sending keystrokes to it after workspace focus moves.
                if self.layout.active() != Some(tab.id) && view.focus_handle(cx).is_focused(window)
                {
                    self.focus.focus(window, cx);
                }
                view.update(cx, |v, cx| v.set_visible(self.layout.visible(tab.id), cx));
            }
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
        self.sync_layout(window, cx);
        self.focus_tab(window, cx);
        Some(tab)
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
        self.focus_tab(window, cx);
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
        if let TabState::Local(terminal) = &tab.state {
            return self.open_terminal(
                cluster,
                Some(terminal.read(cx).namespace().to_owned()),
                pane,
                false,
                window,
                cx,
            );
        }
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
                ..crate::window_state::workspace_window_options()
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
                        app.focus_tab(window, cx);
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
        // A unified strip is above the pane, while a split pane owns its
        // strip. Hit-test the actual viewport in either layout.
        if let Some((&pane, bar)) = entry
            .tab_bars
            .borrow()
            .iter()
            .find(|(_, bounds)| bounds.contains(&position))
        {
            let before = entry
                .tabs
                .borrow()
                .iter()
                .filter(|(_, tab)| bar.intersects(tab) && tab.right() > position.x)
                .min_by(|(_, left), (_, right)| {
                    left.origin
                        .x
                        .partial_cmp(&right.origin.x)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(id, _)| *id);
            return Some(TabDropTarget {
                window: *id,
                pane,
                before,
                split: None,
            });
        }
        let panes = entry.panes.borrow();
        let (pane, bounds) = panes
            .iter()
            .find(|(_, bounds)| bounds.contains(&position))?;
        let local = position - bounds.origin;
        Some(TabDropTarget {
            window: *id,
            pane: *pane,
            before: None,
            split: crate::workspace::split_at(
                local.x / bounds.size.width,
                local.y / bounds.size.height,
            ),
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
            Choice::Action(palette::Action::LocalTerminal) => {
                self.terminal_from_active(window, cx);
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
                | palette::Action::LocalTerminal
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
}

impl Render for BeaconApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = cx.entity_id();
        if let Some(entry) = cx.global::<WorkspaceWindows>().windows.get(&id) {
            entry.bounds.set(window.bounds());
            entry.panes.borrow_mut().clear();
            entry.tab_bars.borrow_mut().clear();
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
                    .child(self.render_title_bar(window, cx))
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
                    crate::feature_test_support::set_view_retention(window, false);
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
                crate::feature_test_support::set_view_retention(window, false);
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
                        crate::feature_test_support::set_view_retention(window, false);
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
                    crate::feature_test_support::set_view_retention(window, false);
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
                crate::feature_test_support::set_view_retention(window, false);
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
                crate::feature_test_support::set_view_retention(window, false);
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
                crate::feature_test_support::set_view_retention(window, false);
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
            assert_eq!(plus.bounds().size, size(px(32.), px(32.)));
            let center = window.find("workspace-title").bounds().center().y;
            assert!((plus.bounds().center().y - center).abs() <= px(0.5));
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
                crate::feature_test_support::set_view_retention(window, false);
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
