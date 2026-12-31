//! Application and cluster settings, presented in independent native windows.
mod icon_picker;
#[cfg(all(test, feature = "ui-tests"))]
mod language_tests;
mod theme_page;
mod update_page;
mod workspace_page;

use crate::scroll::OverflowScrollbars as _;
use crate::selection::radio;
use crate::settings::{
    self, Appearance, ClusterIcon, ClusterSettings, ContainerLayout, ContextDisplay, CustomTheme,
};
use beacon_kube::{
    ClusterId,
    connection::{MetricsSource, Prometheus, Proxy},
};
use gpui_kit::assets::IconName;
use gpui_kit::base::Button as NavigationButton;
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::component::{
    Icon,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    component::{ActiveTheme as _, Root, TitleBar, h_flex, v_flex},
    *,
};
use std::{collections::BTreeMap, path::PathBuf, rc::Rc};

#[derive(Default)]
struct Windows {
    application: Option<WindowHandle<Root>>,
    clusters: BTreeMap<String, WindowHandle<Root>>,
    fonts: Option<Entity<FontFamilies>>,
    opening: BTreeMap<Option<ClusterId>, Option<Section>>,
}
impl Global for Windows {}

struct FontFamilies {
    names: Option<Rc<[String]>>,
    _load: Option<Task<()>>,
}
fn font_families(cx: &mut App) -> Entity<FontFamilies> {
    if let Some(fonts) = &cx.global::<Windows>().fonts {
        return fonts.clone();
    }
    let fonts = cx.new(|_| FontFamilies {
        names: None,
        _load: None,
    });
    cx.global_mut::<Windows>().fonts = Some(fonts.clone());
    fonts.update(cx, |fonts, cx| {
        // Enumerating system fonts can take hundreds of milliseconds. Never do
        // this on the foreground thread or repeat it during a scrolling frame.
        let text_system = cx.text_system().clone();
        let loading = cx.background_executor().spawn(async move {
            let started = std::time::Instant::now();
            let names = text_system.all_font_names();
            tracing::debug!(target: "beacon_ui::settings_perf", elapsed_us = started.elapsed().as_micros() as u64, families = names.len(), "settings font cache loaded");
            names
        });
        fonts._load = Some(cx.spawn(async move |this, cx| {
            let names = loading.await;
            let _ = this.update(cx, |fonts, cx| {
                fonts.names = Some(names.into());
                cx.notify();
            });
        }));
    });
    fonts
}
pub(crate) fn init(cx: &mut App) {
    cx.set_global(Windows::default());
}
pub(crate) fn application(cx: &mut App) {
    open(None, cx);
}
pub(crate) fn workspace(cx: &mut App) {
    open_section(None, Some(Section::Workspace), cx);
}
pub(crate) fn sources(cx: &mut App) {
    open_section(None, Some(Section::Sources), cx);
}
pub(crate) fn updates(cx: &mut App) {
    open_section(None, Some(Section::Updates), cx);
}
pub(crate) fn cluster(id: ClusterId, cx: &mut App) {
    open(Some(id), cx);
}
fn open(id: Option<ClusterId>, cx: &mut App) {
    open_section(id, None, cx);
}
fn open_section(id: Option<ClusterId>, section: Option<Section>, cx: &mut App) {
    cx.defer(move |cx| {
        let handle = match &id {
            Some(id) => cx.global::<Windows>().clusters.get(id.as_str()).copied(),
            None => cx.global::<Windows>().application,
        };
        if let Some(handle) = handle
            && handle
                .update(cx, |root, window, cx| {
                    if let Ok(view) = root.view().clone().downcast::<PreferencesView>() {
                        view.update(cx, |view, cx| {
                            view.select_section(section.unwrap_or(view.section), window, cx)
                        });
                    }
                    window.activate_window();
                })
                .is_ok()
        {
            return;
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(880.), px(760.)),
                cx,
            ))),
            window_min_size: Some(size(px(650.), px(460.))),
            ..TitleBar::window_options()
        };
        let target = id.clone();
        let opening = &mut cx.global_mut::<Windows>().opening;
        if let Some(pending) = opening.get_mut(&id) {
            if section.is_some() {
                *pending = section;
            }
            return;
        }
        opening.insert(id.clone(), section);
        let opened = cx.open_window(options, move |window, cx| {
            let windows = cx.global_mut::<Windows>();
            let section = windows.opening.remove(&target).flatten();
            let handle = window
                .window_handle()
                .downcast::<Root>()
                .expect("preferences root");
            match &target {
                Some(id) => {
                    windows.clusters.insert(id.to_string(), handle);
                }
                None => windows.application = Some(handle),
            }
            let view = cx.new(|cx| {
                let mut view = PreferencesView::new(target, window, cx);
                if let Some(section) = section {
                    view.select_section(section, window, cx);
                }
                view
            });
            crate::i18n::window_title(view.read(cx).title(), window, cx);
            window.activate_window();
            cx.new(|cx| Root::new(view, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(error) = opened.await {
                cx.update(|cx| {
                    cx.global_mut::<Windows>().opening.remove(&id);
                });
                tracing::error!(%error, "could not open preferences");
            }
        })
        .detach();
    });
}
fn input(
    label: &str,
    value: impl Into<SharedString>,
    masked: bool,
    window: &mut Window,
    cx: &mut Context<PreferencesView>,
) -> Entity<InputState> {
    cx.new(|cx| {
        crate::i18n::input(label.to_owned(), window, cx)
            .default_value(value)
            .masked(masked)
    })
}
fn value(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().to_string()
}
fn field(label: &str, input: &Entity<InputState>) -> AnyElement {
    v_flex()
        .gap_2()
        .flex_1()
        .min_w_0()
        .w_full()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(crate::i18n::text(label)),
        )
        .child(Input::new(input))
        .into_any_element()
}
fn heading(text: &str) -> AnyElement {
    div()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .child(crate::i18n::text(text))
        .into_any_element()
}
fn setting_row(label: &str, description: &str, control: impl IntoElement, cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_4()
        .py_4()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(crate::i18n::text(label)),
                )
                .child(hint(description, cx)),
        )
        .child(div().flex_shrink_0().child(control))
        .into_any_element()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Appearance,
    Workspace,
    Themes,
    Network,
    Updates,
    Sources,
    Identity,
    Connection,
    Metrics,
    Yaml,
}
impl Section {
    const APPLICATION: [Self; 6] = [
        Self::Appearance,
        Self::Workspace,
        Self::Themes,
        Self::Network,
        Self::Sources,
        Self::Updates,
    ];
    const CLUSTER: [Self; 4] = [Self::Identity, Self::Connection, Self::Metrics, Self::Yaml];

    fn id(self) -> &'static str {
        match self {
            Self::Appearance => "settings-appearance",
            Self::Workspace => "settings-workspace",
            Self::Themes => "settings-themes",
            Self::Network => "settings-network",
            Self::Updates => "settings-updates",
            Self::Sources => "settings-sources",
            Self::Identity => "settings-identity",
            Self::Connection => "settings-connection",
            Self::Metrics => "settings-metrics",
            Self::Yaml => "settings-yaml",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Workspace => "Workspace",
            Self::Themes => "Custom themes",
            Self::Network => "Network",
            Self::Updates => "Updates",
            Self::Sources => "Kubeconfigs",
            Self::Identity => "Identity",
            Self::Connection => "Connection",
            Self::Metrics => "Metrics",
            Self::Yaml => "YAML editor",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::Identity => "Cluster identity",
            Self::Network => "Global proxy",
            Self::Metrics => "Metrics source",
            Self::Sources => "Kubeconfig sources",
            _ => self.label(),
        }
    }
    fn description(self) -> &'static str {
        match self {
            Self::Appearance => "Make Beacon feel at home.",
            Self::Workspace => "Customize context sources and resource details.",
            Self::Themes => "Choose a base, make it yours, then save and apply.",
            Self::Network => "Choose how Beacon connects to clusters and checks for updates.",
            Self::Updates => "Manage your version and update preferences.",
            Self::Sources => "Manage where your available clusters come from.",
            Self::Identity => "Give this cluster a familiar name and icon.",
            Self::Connection => "Configure the proxy used when connecting to this cluster.",
            Self::Metrics => "Choose where pod and node usage metrics come from.",
            Self::Yaml => "Choose which fields start collapsed when opening a resource.",
        }
    }
    fn icon(self) -> IconName {
        match self {
            Self::Appearance => IconName::Palette,
            Self::Workspace => IconName::PanelLeft,
            Self::Themes => IconName::Paintbrush,
            Self::Network => IconName::Network,
            Self::Updates => IconName::Download,
            Self::Sources => IconName::Files,
            Self::Identity => IconName::ShipWheel,
            Self::Connection => IconName::Unplug,
            Self::Metrics => IconName::ChartNoAxesCombined,
            Self::Yaml => IconName::FileText,
        }
    }
}
fn hint(text: &str, cx: &App) -> AnyElement {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(crate::i18n::text(text))
        .into_any_element()
}
fn inline_action(button: impl IntoElement) -> AnyElement {
    h_flex().child(button).into_any_element()
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProxyChoice {
    Inherit,
    System,
    Direct,
    Custom,
}
struct ProxyEditor {
    choice: ProxyChoice,
    url: Entity<InputState>,
}
impl ProxyEditor {
    fn new(proxy: Option<Proxy>, window: &mut Window, cx: &mut Context<PreferencesView>) -> Self {
        let (choice, url) = match proxy {
            None => (ProxyChoice::Inherit, String::new()),
            Some(Proxy::System) => (ProxyChoice::System, String::new()),
            Some(Proxy::Direct) => (ProxyChoice::Direct, String::new()),
            Some(Proxy::Custom(url)) => (ProxyChoice::Custom, url),
        };
        Self {
            choice,
            url: input("Proxy URL", url, false, window, cx),
        }
    }
    fn read(&self, cx: &App) -> Result<Option<Proxy>, String> {
        let proxy = match self.choice {
            ProxyChoice::Inherit => None,
            ProxyChoice::System => Some(Proxy::System),
            ProxyChoice::Direct => Some(Proxy::Direct),
            ProxyChoice::Custom => Some(Proxy::Custom(value(&self.url, cx).trim().into())),
        };
        if let Some(proxy) = &proxy {
            proxy.validate()?;
        }
        Ok(proxy)
    }
}
struct ThemeEditor {
    appearance: Appearance,
    app_icon: crate::app_icon::Settings,
    importing_icon: bool,
    custom: CustomTheme,
    name: Entity<InputState>,
    font: Entity<InputState>,
    size: Entity<InputState>,
    mono: Entity<InputState>,
    mono_size: Entity<InputState>,
    role: String,
    color: Entity<InputState>,
    light_preview: gpui_kit::component::Theme,
    dark_preview: gpui_kit::component::Theme,
    preview: gpui_kit::component::Theme,
    controls: theme_page::ThemeControls,
}
struct ClusterEditor {
    id: ClusterId,
    alias: Entity<InputState>,
    icon: ClusterIcon,
    yaml_folding: crate::yaml_folding::YamlFolding,
    yaml_field: Entity<InputState>,
    metrics: u8,
    url: Entity<InputState>,
    token: Entity<InputState>,
    pod_cpu: Entity<InputState>,
    pod_memory: Entity<InputState>,
    node_cpu: Entity<InputState>,
    node_memory: Entity<InputState>,
    container_cpu: Entity<InputState>,
    container_memory: Entity<InputState>,
}
enum Page {
    Application(Box<ThemeEditor>),
    Cluster(Box<ClusterEditor>),
}
struct PreferencesView {
    focus: FocusHandle,
    page: Page,
    proxy: ProxyEditor,
    message: Option<(bool, String)>,
    testing: bool,
    _test: Option<Task<()>>,
    fonts: Option<Entity<FontFamilies>>,
    _font_ready: Option<Subscription>,
    updates: beacon_updater::Preferences,
    context_display: ContextDisplay,
    terminal_command: Entity<InputState>,
    terminal_namespace: bool,
    updates_width: Rc<std::cell::Cell<Pixels>>,
    update_notes_expanded: bool,
    _updates: Option<Subscription>,
    section: Section,
    queries_expanded: bool,
    dirty: bool,
    _inputs: Vec<Subscription>,
    _connections: Subscription,
    sources: Option<Entity<crate::sources::SourcesView>>,
}
impl PreferencesView {
    fn new(id: Option<ClusterId>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::i18n::follow_system(window, cx);
        let store = settings::store(cx);
        let preferences = store.read(cx).preferences.clone();
        let message = store.read(cx).load_error.clone().map(|e| (true, e));
        let (page, proxy) = match id {
            None => {
                let custom = if let Appearance::Custom(name) = &preferences.appearance {
                    preferences.themes.get(name).cloned().unwrap_or_default()
                } else {
                    let mut name = "My theme".to_string();
                    let mut number = 2;
                    while preferences.themes.contains_key(&name) {
                        name = format!("My theme {number}");
                        number += 1;
                    }
                    CustomTheme {
                        name,
                        dark: preferences.appearance == Appearance::Dark,
                        ..Default::default()
                    }
                };
                let preview = settings::preview_theme(&preferences.appearance, &custom, cx);
                let controls = theme_page::ThemeControls::new(
                    &custom,
                    &preview,
                    if let Appearance::Custom(name) = &preferences.appearance {
                        Some(name.clone())
                    } else {
                        None
                    },
                    window,
                    cx,
                );
                let editor = ThemeEditor {
                    light_preview: settings::preview_theme(&Appearance::Light, &custom, cx),
                    dark_preview: settings::preview_theme(&Appearance::Dark, &custom, cx),
                    preview,
                    controls,
                    appearance: preferences.appearance.clone(),
                    app_icon: preferences.app_icon.clone(),
                    importing_icon: false,
                    name: input("Theme name", custom.name.clone(), false, window, cx),
                    font: input("Font family", custom.font_family.clone(), false, window, cx),
                    size: input("Font size", custom.font_size.to_string(), false, window, cx),
                    mono: input(
                        "Monospace font family",
                        custom.mono_font_family.clone(),
                        false,
                        window,
                        cx,
                    ),
                    mono_size: input(
                        "Monospace font size",
                        custom.mono_font_size.to_string(),
                        false,
                        window,
                        cx,
                    ),
                    role: "button.primary.foreground".into(),
                    color: input(
                        "Hex color",
                        custom
                            .colors
                            .get("button.primary.foreground")
                            .cloned()
                            .unwrap_or_default(),
                        false,
                        window,
                        cx,
                    ),
                    custom,
                };
                (
                    Page::Application(Box::new(editor)),
                    ProxyEditor::new(Some(preferences.proxy), window, cx),
                )
            }
            Some(id) => {
                let cluster = preferences
                    .clusters
                    .get(id.as_str())
                    .cloned()
                    .unwrap_or_default();
                let (metrics, prom) = match cluster.metrics {
                    MetricsSource::Kubernetes => (0, Prometheus::default()),
                    MetricsSource::Prometheus(p) => (1, p),
                    MetricsSource::Disabled => (2, Prometheus::default()),
                };
                let editor = ClusterEditor {
                    id,
                    alias: input("Cluster alias", cluster.alias, false, window, cx),
                    icon: cluster.icon,
                    yaml_folding: cluster.yaml_folding,
                    yaml_field: input("e.g. spec.template.spec.containers", "", false, window, cx),
                    metrics,
                    url: input("Prometheus URL", prom.url, false, window, cx),
                    token: input(
                        "Bearer token (optional)",
                        prom.bearer_token,
                        true,
                        window,
                        cx,
                    ),
                    pod_cpu: input("Pod CPU query", prom.pod_cpu, false, window, cx),
                    pod_memory: input("Pod memory query", prom.pod_memory, false, window, cx),
                    node_cpu: input("Node CPU query", prom.node_cpu, false, window, cx),
                    node_memory: input("Node memory query", prom.node_memory, false, window, cx),
                    container_cpu: input(
                        "Container CPU query",
                        prom.container_cpu,
                        false,
                        window,
                        cx,
                    ),
                    container_memory: input(
                        "Container memory query",
                        prom.container_memory,
                        false,
                        window,
                        cx,
                    ),
                };
                (
                    Page::Cluster(Box::new(editor)),
                    ProxyEditor::new(cluster.proxy, window, cx),
                )
            }
        };
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let fonts = matches!(&page, Page::Application(_)).then(|| font_families(cx));
        let font_ready = fonts.as_ref().map(|fonts| {
            cx.observe_in(fonts, window, |view, _, window, cx| {
                view.sync_font_choices(window, cx);
                cx.notify();
            })
        });
        let updates = settings::store(cx).read(cx).preferences.updates.clone();
        let update_subscription =
            crate::updates::maybe_store(cx).map(|store| cx.observe(&store, |_, _, cx| cx.notify()));
        let terminal_command = input(
            "System default",
            preferences.local_terminal.command,
            false,
            window,
            cx,
        );
        let inputs = match &page {
            Page::Application(t) => {
                vec![
                    &t.name,
                    &t.font,
                    &t.size,
                    &t.mono,
                    &t.mono_size,
                    &t.color,
                    &terminal_command,
                ]
            }
            Page::Cluster(c) => vec![
                &c.alias,
                &c.yaml_field,
                &c.url,
                &c.token,
                &c.pod_cpu,
                &c.pod_memory,
                &c.node_cpu,
                &c.node_memory,
                &c.container_cpu,
                &c.container_memory,
            ],
        };
        let mut input_subscriptions: Vec<_> = inputs
            .into_iter()
            .chain([&proxy.url])
            .map(|input| {
                cx.subscribe_in(
                    input,
                    window,
                    |view, changed, event: &InputEvent, window, cx| {
                        if matches!(event, InputEvent::Change) {
                            if changed.entity_id() != view.proxy.url.entity_id()
                                && changed.entity_id() != view.terminal_command.entity_id()
                                && let Page::Application(t) = &mut view.page
                            {
                                t.controls.dirty = true;
                                if view.section == Section::Themes {
                                    t.appearance = Appearance::Custom(t.custom.name.clone());
                                }
                            }
                            view.dirty = true;
                            view.message = None;
                            if matches!(&view.page, Page::Application(t) if changed.entity_id() == t.color.entity_id()) {
                                // Valid hex edits update the draft immediately; an incomplete
                                // value keeps the last valid preview until it can be saved.
                                let _ = view.sync_color(cx);
                            }
                            view.refresh_theme_preview(cx);
                            view.sync_theme_pickers(window, cx);
                            cx.notify();
                        }
                    },
                )
            })
            .collect();
        if let Page::Application(t) = &page {
            input_subscriptions.extend(t.controls.subscriptions(window, cx));
        }
        let section = if matches!(page, Page::Application(_)) {
            Section::Appearance
        } else {
            Section::Identity
        };
        let connections = cx
            .global::<crate::connections::SharedConnections>()
            .0
            .clone();
        let connection_subscription = cx.observe(&connections, |_, _, cx| cx.notify());
        Self {
            updates,
            context_display: preferences.context_display,
            terminal_command,
            terminal_namespace: preferences.local_terminal.inherit_namespace,
            updates_width: Rc::new(std::cell::Cell::new(window.bounds().size.width - px(228.))),
            update_notes_expanded: false,
            _updates: update_subscription,
            focus,
            page,
            proxy,
            message,
            testing: false,
            _test: None,
            fonts,
            _font_ready: font_ready,
            section,
            queries_expanded: false,
            dirty: false,
            _inputs: input_subscriptions,
            _connections: connection_subscription,
            sources: None,
        }
    }
    fn title(&self) -> String {
        match &self.page {
            Page::Application(_) => "Beacon — Settings".into(),
            Page::Cluster(c) => format!("Beacon — Cluster settings · {}", c.id.display_name()),
        }
    }
    fn refresh_theme_preview(&mut self, cx: &App) {
        let Page::Application(t) = &mut self.page else {
            return;
        };
        let mut custom = t.custom.clone();
        custom.font_family = value(&t.font, cx);
        custom.mono_font_family = value(&t.mono, cx);
        if let Ok(size) = value(&t.size, cx).parse::<f32>()
            && (10. ..=30.).contains(&size)
        {
            custom.font_size = size;
        }
        if let Ok(size) = value(&t.mono_size, cx).parse::<f32>()
            && (10. ..=30.).contains(&size)
        {
            custom.mono_font_size = size;
        }
        let color = value(&t.color, cx).trim().to_owned();
        if color.is_empty() {
            custom.colors.remove(&t.role);
        } else if gpui_kit::component::try_parse_color(&color).is_ok() {
            custom.colors.insert(t.role.clone(), color);
        }
        let appearance = if self.section == Section::Themes {
            Appearance::Custom(custom.name.clone())
        } else {
            t.appearance.clone()
        };
        if self.section != Section::Themes
            && let Appearance::Custom(name) = &appearance
            && *name != custom.name
            && let Some(saved) = settings::store(cx).read(cx).preferences.themes.get(name)
        {
            custom = saved.clone();
        }
        t.preview = settings::preview_theme(&appearance, &custom, cx);
    }
    fn select_section(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.section = section;
        if section == Section::Updates
            && let Some(updater) = crate::updates::maybe_store(cx)
        {
            updater.update(cx, |updater, cx| updater.check_on_open(cx));
        }
        if section == Section::Sources && self.sources.is_none() {
            self.sources = Some(cx.new(|cx| crate::sources::SourcesView::new(window, cx)));
        }
        self.refresh_theme_preview(cx);
        self.sync_theme_pickers(window, cx);
        if section == Section::Themes {
            self.sync_font_choices(window, cx);
        }
        cx.notify();
    }
    fn sync_color(&mut self, cx: &App) -> Result<(), String> {
        if let Page::Application(t) = &mut self.page {
            let color = value(&t.color, cx).trim().to_string();
            if color.is_empty() {
                t.custom.colors.remove(&t.role);
            } else {
                let mut candidate = t.custom.clone();
                candidate.colors.insert(t.role.clone(), color);
                candidate.validate()?;
                t.custom = candidate;
            }
        }
        Ok(())
    }
    fn read_theme(&mut self, cx: &App) -> Result<Option<CustomTheme>, String> {
        if let Page::Application(t) = &self.page
            && let Appearance::Custom(name) = &t.appearance
        {
            // A separately saved copy is an editor draft, not the selected
            // appearance. Saving Network must preserve the theme in use.
            if *name != t.custom.name {
                return Ok(settings::store(cx)
                    .read(cx)
                    .preferences
                    .themes
                    .get(name)
                    .cloned());
            }
            self.read_custom_theme(cx).map(Some)
        } else {
            Ok(None)
        }
    }
    fn read_custom_theme(&mut self, cx: &App) -> Result<CustomTheme, String> {
        self.sync_color(cx)?;
        let Page::Application(t) = &self.page else {
            return Err("Custom themes are available in application settings.".into());
        };
        let mut custom = t.custom.clone();
        custom.name = value(&t.name, cx).trim().into();
        custom.font_family = value(&t.font, cx).trim().into();
        custom.font_size = value(&t.size, cx)
            .parse()
            .map_err(|_| "Invalid font size.")?;
        custom.mono_font_family = value(&t.mono, cx).trim().into();
        custom.mono_font_size = value(&t.mono_size, cx)
            .parse()
            .map_err(|_| "Invalid monospace font size.")?;
        custom.validate()?;
        let installed = self
            .fonts
            .as_ref()
            .and_then(|fonts| fonts.read(cx).names.as_ref())
            .ok_or("Fonts are loading. Try saving again in a moment.")?;
        for font in [&custom.font_family, &custom.mono_font_family] {
            if font != ".SystemUIFont" && !installed.iter().any(|f| f == font) {
                return Err(format!(
                    "Font '{font}' is not installed. Choose a font from the menu."
                ));
            }
        }
        Ok(custom)
    }
    fn prometheus(c: &ClusterEditor, cx: &App) -> Prometheus {
        Prometheus {
            url: value(&c.url, cx).trim().into(),
            bearer_token: value(&c.token, cx).trim().into(),
            pod_cpu: value(&c.pod_cpu, cx),
            pod_memory: value(&c.pod_memory, cx),
            node_cpu: value(&c.node_cpu, cx),
            node_memory: value(&c.node_memory, cx),
            container_cpu: value(&c.container_cpu, cx),
            container_memory: value(&c.container_memory, cx),
        }
    }
    fn save(&mut self, reconnect: bool, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| {
            // Save also accepts the field currently being entered, so a draft
            // path is not silently discarded when the user clicks Save.
            if let Page::Cluster(c) = &self.page
                && !value(&c.yaml_field, cx).trim().is_empty()
            {
                self.add_yaml_field(window, cx)?;
            }
            let theme = self.read_theme(cx)?;
            let proxy = self.proxy.read(cx)?;
            let mut preferences = settings::store(cx).read(cx).preferences.clone();
            let mut target = None;
            match &self.page {
                Page::Application(t) => {
                    preferences.app_icon = t.app_icon.clone();
                    preferences.context_display = self.context_display;
                    if crate::terminal::LOCAL_ENABLED {
                        let command = value(&self.terminal_command, cx).trim().to_owned();
                        beacon_kube::local_terminal::parse_command(&command)
                            .map_err(str::to_owned)?;
                        preferences.local_terminal = settings::LocalTerminal {
                            command,
                            inherit_namespace: self.terminal_namespace,
                        };
                    }
                    preferences.updates = self.updates.clone();
                    preferences.proxy = proxy.unwrap_or_default();
                    preferences.appearance = if let Some(theme) = theme {
                        let name = theme.name.clone();
                        preferences.themes.insert(name.clone(), theme);
                        Appearance::Custom(name)
                    } else {
                        t.appearance.clone()
                    };
                }
                Page::Cluster(c) => {
                    let alias = value(&c.alias, cx).trim().to_string();
                    if alias.len() > 120 {
                        return Err("Cluster alias must be at most 120 characters.".into());
                    }
                    let metrics = match c.metrics {
                        1 => MetricsSource::Prometheus(Self::prometheus(c, cx)),
                        2 => MetricsSource::Disabled,
                        _ => MetricsSource::Kubernetes,
                    };
                    preferences.clusters.insert(
                        c.id.to_string(),
                        ClusterSettings {
                            alias,
                            icon: c.icon.clone(),
                            proxy,
                            metrics,
                            yaml_folding: c.yaml_folding.clone(),
                        },
                    );
                    target = Some(c.id.clone());
                }
            }
            settings::save(preferences, window, cx)?;
            self.dirty = false;
            if let Page::Application(t) = &mut self.page {
                t.controls.dirty = false;
                if matches!(t.appearance, Appearance::Custom(_)) {
                    t.controls.saved_name = Some(value(&t.name, cx).trim().into());
                }
            }
            if reconnect && let Some(target) = target {
                settings::store(cx).update(cx, |_, cx| cx.emit(settings::Changed(Some(target))));
            }
            Ok::<_, String>(())
        })();
        self.message = Some(match result {
            Ok(()) => (
                false,
                if reconnect {
                    "Saved. Reconnecting cluster…"
                } else if matches!(self.page, Page::Cluster(_)) {
                    "Saved. YAML folding applies the next time a resource opens. Reconnect to apply connection changes."
                } else {
                    "Saved. Connection changes apply when the cluster next connects."
                }
                .into(),
            ),
            Err(error) => (true, error),
        });
        cx.notify();
    }

    fn add_yaml_field(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Page::Cluster(c) = &mut self.page {
            c.yaml_folding.add(&value(&c.yaml_field, cx))?;
            c.yaml_field
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.dirty = true;
            self.message = None;
            cx.notify();
        }
        Ok(())
    }

    fn yaml_folding_form(&self, c: &ClusterEditor, cx: &mut Context<Self>) -> AnyElement {
        let rows = c
            .yaml_folding
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| {
                h_flex()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .py_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(cx.theme().mono_font_size)
                            .child(crate::copyable_text::copyable_text(
                                ("yaml-fold-path", index),
                                field.path.clone(),
                            )),
                    )
                    .child(
                        Switch::new(("yaml-fold-field", index))
                            .accessibility_label(
                                crate::i18n::message(
                                    "messages.collapse",
                                    &[("value0", (field.path).to_string())],
                                )
                                .to_string(),
                            )
                            .checked(field.collapsed)
                            .on_click(cx.listener(move |view, checked, _, cx| {
                                if let Page::Cluster(c) = &mut view.page
                                    && let Some(field) = c.yaml_folding.fields.get_mut(index)
                                {
                                    field.collapsed = *checked;
                                }
                                view.dirty = true;
                                view.message = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("remove-yaml-fold-field", index))
                            .ghost()
                            .icon(IconName::X)
                            .tooltip(
                                crate::i18n::message(
                                    "messages.remove",
                                    &[("value0", (field.path).to_string())],
                                )
                                .to_string(),
                            )
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Page::Cluster(c) = &mut view.page
                                    && index < c.yaml_folding.fields.len()
                                {
                                    c.yaml_folding.fields.remove(index);
                                }
                                view.dirty = true;
                                view.message = None;
                                cx.notify();
                            })),
                    )
            });
        v_flex().gap_3()
            .child(heading("Collapsed by default"))
            .child(h_flex().text_xs().text_color(cx.theme().muted_foreground).justify_between()
                .pb_2().border_b_1().border_color(cx.theme().border)
                .child(crate::i18n::text("Field path")).child(div().pr(px(46.)).child(crate::i18n::text("Collapse"))))
            .children(rows)
            .child(h_flex().gap_2().items_center()
                .child(div().flex_1().min_w_0().child(Input::new(&c.yaml_field)))
                .child(Button::new("add-yaml-fold-field").outline().label(crate::i18n::text("Add field"))
                    .on_click(cx.listener(|view, _, window, cx| {
                        if let Err(error) = view.add_yaml_field(window, cx) {
                            view.message = Some((true, error));
                            cx.notify();
                        }
                    }))))
            .child(hint("Use dot-separated paths, such as metadata.annotations or spec.template.spec.containers. Paths below a list apply to every item.", cx))
            .child(inline_action(Button::new("reset-yaml-folding").link().icon(IconName::RotateCcw).label(crate::i18n::text("Restore defaults"))
                .on_click(cx.listener(|view, _, window, cx| {
                    if let Page::Cluster(c) = &mut view.page {
                        c.yaml_folding = Default::default();
                        c.yaml_field.update(cx, |input, cx| input.replace_all("", window, cx));
                    }
                    view.dirty = true;
                    view.message = None;
                    cx.notify();
                }))))
            .into_any_element()
    }
    fn select_theme(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.request_theme(Some(name), window, cx);
    }
    fn choose_icon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choosing = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose an SVG cluster icon".into()),
        });
        let directory = settings::store(cx).read(cx).directory.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = choosing.await
                && let Some(path) = paths.first()
            {
                let path = path.clone();
                let imported = cx
                    .background_executor()
                    .spawn(async move { import_icon(path, directory) })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    match imported {
                        Ok(path) => {
                            if let Page::Cluster(c) = &mut view.page {
                                c.icon = ClusterIcon::Custom(path);
                            }
                            view.message = None;
                            view.dirty = true;
                        }
                        Err(error) => view.message = Some((true, error)),
                    };
                    cx.notify();
                });
            }
        })
        .detach();
    }
    fn test_metrics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Page::Cluster(c) = &self.page else {
            return;
        };
        let config = Self::prometheus(c, cx);
        let id = c.id.clone();
        let proxy = match self.proxy.read(cx) {
            Ok(proxy) => {
                proxy.unwrap_or_else(|| settings::store(cx).read(cx).preferences.proxy.clone())
            }
            Err(error) => {
                self.message = Some((true, error));
                cx.notify();
                return;
            }
        };
        if let Err(error) = config.validate() {
            self.message = Some((true, error));
            cx.notify();
            return;
        }
        self.testing = true;
        self.message = None;
        cx.notify();
        let reading = crate::bridge::Bridge::global(cx)
            .run(async move { beacon_kube::metrics::fetch_prometheus(&proxy, &config).await });
        self._test = Some(cx.spawn_in(window, async move |this, cx| {
            let result = reading.await;
            let _ = this.update(cx, |view, cx| {
                view.testing = false;
                view.message = Some(match result {
                    Ok(Ok(metrics)) => (
                        false,
                        crate::i18n::message(
                            "messages.prometheus_is_reachable_resource_samples_for",
                            &[
                                ("value0", (metrics.len()).to_string()),
                                ("value1", (id.display_name()).to_string()),
                            ],
                        )
                        .to_string(),
                    ),
                    Ok(Err(error)) => (true, error),
                    Err(_) => (true, "Metrics test was interrupted.".into()),
                });
                cx.notify();
            });
        }));
    }
    fn proxy_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let cluster = matches!(self.page, Page::Cluster(_));
        let choices = [
            (
                ProxyChoice::Inherit,
                "Use global proxy",
                "Follow the application network settings.",
            ),
            (
                ProxyChoice::System,
                if cluster {
                    "Kubeconfig / environment"
                } else {
                    "System proxy"
                },
                if cluster {
                    "Use your existing network configuration."
                } else {
                    "Use system proxy settings for updates, and kubeconfig / environment settings for clusters."
                },
            ),
            (
                ProxyChoice::Direct,
                "Direct connection",
                "Connect without a proxy.",
            ),
            (
                ProxyChoice::Custom,
                "Custom proxy",
                "Set an explicit HTTP, HTTPS or SOCKS5 proxy.",
            ),
        ];
        let buttons = choices
            .into_iter()
            .filter(|(choice, _, _)| cluster || *choice != ProxyChoice::Inherit)
            .enumerate()
            .map(|(index, (choice, label, description))| {
                radio(("proxy-choice", index))
                    .w_full()
                    .p_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .checked(self.proxy.choice == choice)
                    .label(crate::i18n::text(label))
                    .child(hint(description, cx))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.proxy.choice = choice;
                        view.dirty = true;
                        view.message = None;
                        cx.notify();
                    }))
            });
        v_flex().gap_4()
            .child(v_flex().w_full().border_1().border_color(cx.theme().border).rounded_lg().overflow_hidden().children(buttons))
            .when(self.proxy.choice == ProxyChoice::Inherit, |form| {
                let global = settings::store(cx).read(cx).preferences.proxy.clone();
                let label = match global {
                    Proxy::System => "System proxy / kubeconfig / environment".to_owned(),
                    Proxy::Direct => "Direct connection".to_owned(),
                    Proxy::Custom(url) => url,
                };
                form.child(v_flex().p_3().gap_1().rounded_lg().bg(cx.theme().muted)
                    .child(hint("Global proxy", cx))
                    .child(crate::copyable_text::copyable_text("inherited-proxy", label)))
            })
            .when(self.proxy.choice == ProxyChoice::Custom, |form| {
                form.child(field("Proxy URL (http / https / socks5)", &self.proxy.url))
                    .when(value(&self.proxy.url, cx).starts_with("socks5:"), |form| {
                        form.child(hint("SOCKS5 cannot carry kubectl's SPDY Shell/Exec fallback. Use HTTP or HTTPS when that compatibility path is needed.", cx))
                    })
            })
            .child(hint(if cluster { "An explicit proxy overrides NO_PROXY. Direct bypasses both kubeconfig and environment proxies." } else { "An explicit proxy overrides NO_PROXY. Direct bypasses system, kubeconfig and environment proxies." }, cx))
            .child(hint(if cluster { "Connection changes take effect after reconnecting." } else { "Clusters can override this setting in their connection preferences." }, cx))
            .into_any_element()
    }
    fn save_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut preferences = settings::store(cx).read(cx).preferences.clone();
        preferences.updates = self.updates.clone();
        if let Err(error) = settings::save(preferences, window, cx) {
            self.updates = settings::store(cx).read(cx).preferences.updates.clone();
            self.message = Some((true, error));
        } else {
            self.message = None;
        }
        cx.notify();
    }
    fn saved_theme_picker(&self, t: &ThemeEditor, cx: &Context<Self>) -> AnyElement {
        let names: Vec<_> = settings::store(cx)
            .read(cx)
            .preferences
            .themes
            .keys()
            .cloned()
            .collect();
        let empty = names.is_empty();
        let weak = cx.entity().downgrade();
        Button::new("saved-themes")
            .outline()
            .w(px(200.))
            .disabled(empty)
            .label(if empty {
                "No saved themes".to_owned()
            } else if self.section == Section::Themes {
                t.controls
                    .saved_name
                    .clone()
                    .unwrap_or_else(|| "Saved themes".into())
            } else if let Appearance::Custom(name) = &t.appearance {
                name.clone()
            } else {
                "Choose a theme".to_owned()
            })
            .dropdown_menu(move |mut menu, _, _| {
                for name in &names {
                    let target = name.clone();
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                        move |_, window, cx| {
                            let _ = weak.update(cx, |view, cx| {
                                view.select_theme(target.clone(), window, cx)
                            });
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    fn theme_thumbnail(theme: &gpui_kit::component::Theme) -> AnyElement {
        h_flex()
            .w_full()
            .h(px(78.))
            .rounded_md()
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                v_flex()
                    .w(relative(0.25))
                    .h_full()
                    .p_2()
                    .gap_2()
                    .bg(theme.tokens.sidebar)
                    .children((0..3).map(|_| {
                        div()
                            .w_full()
                            .h(px(3.))
                            .rounded_full()
                            .bg(theme.muted_foreground.opacity(0.45))
                    })),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_2()
                    .gap_2()
                    .child(
                        div()
                            .w(relative(0.6))
                            .h(px(4.))
                            .rounded_full()
                            .bg(theme.button_primary),
                    )
                    .children([1., 1., 0.7].into_iter().map(|width| {
                        div()
                            .w(relative(width))
                            .h(px(4.))
                            .rounded_full()
                            .bg(theme.muted_foreground.opacity(0.35))
                    })),
            )
            .into_any_element()
    }

    fn appearance_form(&self, t: &ThemeEditor, cx: &mut Context<Self>) -> AnyElement {
        let choices = [
            (Appearance::Light, "Light", &t.light_preview),
            (Appearance::Dark, "Dark", &t.dark_preview),
            (
                Appearance::Custom(t.custom.name.clone()),
                "Custom",
                &t.preview,
            ),
        ]
        .into_iter()
        .map(|(appearance, label, theme)| {
            let selected = match &appearance {
                Appearance::Custom(_) => matches!(t.appearance, Appearance::Custom(_)),
                _ => t.appearance == appearance,
            };
            Button::new(label)
                .outline()
                .selected(selected)
                .accessibility_label(
                    crate::i18n::message("messages.label_theme", &[("label", (label).to_string())])
                        .to_string(),
                )
                .flex_1()
                .min_w_0()
                .h_auto()
                .p_2()
                .rounded_lg()
                .bg(if selected {
                    cx.theme().muted
                } else {
                    cx.theme().background
                })
                .border_color(if selected {
                    cx.theme().primary
                } else {
                    cx.theme().border
                })
                .text_color(cx.theme().foreground)
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(Self::theme_thumbnail(theme))
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .text_sm()
                                .child(crate::i18n::text(label))
                                .child(Icon::new(IconName::CircleCheck).size_4().text_color(
                                    if selected {
                                        cx.theme().primary
                                    } else {
                                        cx.theme().transparent
                                    },
                                )),
                        ),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Page::Application(t) = &mut view.page {
                        t.appearance = appearance.clone();
                    }
                    view.dirty = true;
                    view.message = None;
                    view.refresh_theme_preview(cx);
                    cx.notify();
                }))
        });
        v_flex()
            .gap_3()
            .w_full()
            .child(self.language_picker(cx))
            .child(self.icon_picker(t, cx))
            .child(heading("Theme"))
            .child(h_flex().w_full().gap_3().items_stretch().children(choices))
            .child(setting_row(
                "Saved custom theme",
                "Stored locally on this device.",
                self.saved_theme_picker(t, cx),
                cx,
            ))
            .child(inline_action(
                Button::new("edit-custom-theme")
                    .link()
                    .icon(IconName::SlidersHorizontal)
                    .label(crate::i18n::text("Edit custom theme"))
                    .on_click(cx.listener(|view, _, window, cx| {
                        if let Page::Application(t) = &mut view.page {
                            t.appearance = Appearance::Custom(t.custom.name.clone());
                        }
                        view.dirty = true;
                        view.select_section(Section::Themes, window, cx);
                    })),
            ))
            .child(hint(
                "Theme changes apply across Beacon windows after saving.",
                cx,
            ))
            .child(heading("Preview"))
            .child(self.theme_preview(t))
            .into_any_element()
    }

    fn language_picker(&self, cx: &Context<Self>) -> AnyElement {
        let language = settings::store(cx).read(cx).preferences.language;
        let view = cx.entity().downgrade();
        setting_row(
            "Language",
            "Changes apply immediately to all windows and menus.",
            Button::new("settings-language")
                .small()
                .outline()
                .label(language.label())
                .accessibility_label(language.label())
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    for choice in crate::i18n::Language::ALL {
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(choice.label())
                                .checked(choice == language)
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |view, cx| {
                                        if let Err(error) = settings::save_language(choice, cx) {
                                            view.message = Some((true, error));
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    menu
                }),
            cx,
        )
    }

    fn theme_preview(&self, t: &ThemeEditor) -> AnyElement {
        let theme = &t.preview;
        v_flex()
            .id("theme-preview")
            .w_full()
            .rounded_lg()
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family.clone())
            .text_size(theme.font_size * 0.82)
            .child(
                h_flex()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_size(theme.font_size * 0.6875)
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::RadioTower).size_3())
                    .child(crate::i18n::text("Beacon · Theme preview")),
            )
            .child(
                h_flex()
                    .items_stretch()
                    .child(
                        v_flex()
                            .w(px(90.))
                            .flex_shrink_0()
                            .bg(theme.tokens.sidebar)
                            .p_3()
                            .gap_3()
                            .text_size(theme.font_size * 0.6875)
                            .child(
                                div()
                                    .text_color(theme.sidebar_accent_foreground)
                                    .child(crate::i18n::text("Workloads")),
                            )
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(crate::i18n::text("Network")),
                            )
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(crate::i18n::text("Config")),
                            )
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(crate::i18n::text("Storage")),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .p_3()
                            .gap_3()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(crate::i18n::text("Pods")),
                                            )
                                            .child(
                                                div()
                                                    .text_size(theme.font_size * 0.6875)
                                                    .text_color(theme.muted_foreground)
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_size(theme.mono_font_size * 0.85)
                                                    .child("default"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .rounded_md()
                                            .px_2()
                                            .py_1()
                                            .text_size(theme.font_size * 0.6875)
                                            .bg(theme.button_primary)
                                            .text_color(theme.button_primary_foreground)
                                            .child(crate::i18n::text("Create")),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .justify_between()
                                    .pb_2()
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .text_size(theme.font_size * 0.6875)
                                    .text_color(theme.muted_foreground)
                                    .child(crate::i18n::text("Name"))
                                    .child(crate::i18n::text("Status")),
                            )
                            .children(["api-server", "worker"].into_iter().map(|name| {
                                h_flex()
                                    .justify_between()
                                    .gap_2()
                                    .text_size(theme.font_size * 0.6875)
                                    .child(name)
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .text_color(theme.success)
                                            .child(
                                                div().size(px(5.)).rounded_full().bg(theme.success),
                                            )
                                            .child(crate::i18n::text("Running")),
                                    )
                            })),
                    ),
            )
            .into_any_element()
    }

    fn identity_form(
        &self,
        c: &ClusterEditor,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let alias = value(&c.alias, cx);
        let name = if alias.trim().is_empty() {
            c.id.display_name().to_owned()
        } else {
            alias.trim().to_owned()
        };
        let connections = cx
            .global::<crate::connections::SharedConnections>()
            .0
            .read(cx);
        let (status, color) = if connections.sessions.contains_key(&c.id) {
            ("Connected", cx.theme().success)
        } else if connections.connecting(&c.id) {
            ("Connecting", cx.theme().warning)
        } else {
            ("Not connected", cx.theme().muted_foreground)
        };
        let columns = if window.viewport_size().width < px(800.) {
            3
        } else {
            6
        };
        let icons = [
            (ClusterIcon::Kubernetes, "Kubernetes"),
            (ClusterIcon::Server, "Server"),
            (ClusterIcon::Cloud, "Cloud"),
            (ClusterIcon::Workloads, "Workloads"),
            (ClusterIcon::Storage, "Storage"),
            (ClusterIcon::Shield, "Shield"),
        ]
        .into_iter()
        .map(|(icon, label)| {
            let selected = c.icon == icon;
            Button::new(label)
                .outline()
                .selected(selected)
                .h_auto()
                .p_3()
                .w_full()
                .bg(if selected {
                    cx.theme().muted
                } else {
                    cx.theme().background
                })
                .border_color(if selected {
                    cx.theme().primary
                } else {
                    cx.theme().border
                })
                .text_color(cx.theme().foreground)
                .accessibility_label(
                    crate::i18n::message(
                        "messages.label_cluster_icon",
                        &[("label", (label).to_string())],
                    )
                    .to_string(),
                )
                .child(
                    v_flex()
                        .items_center()
                        .gap_2()
                        .child(settings::icon(&icon).size_5())
                        .child(div().text_xs().child(crate::i18n::text(label))),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Page::Cluster(c) = &mut view.page {
                        c.icon = icon.clone();
                    }
                    view.dirty = true;
                    view.message = None;
                    cx.notify();
                }))
        });
        v_flex().gap_5()
            .child(h_flex().gap_3().p_4().rounded_lg().bg(cx.theme().muted).items_center()
                .child(div().size(px(40.)).flex_shrink_0().rounded_lg().bg(cx.theme().muted).text_color(cx.theme().primary)
                    .flex().items_center().justify_center().child(settings::icon(&c.icon).size_6()))
                .child(v_flex().flex_1().min_w_0().gap_1().child(div().font_weight(FontWeight::MEDIUM)
                    .child(crate::copyable_text::copyable_text("cluster-display-name", name)))
                    .child(hint(c.id.display_name(), cx)))
                .child(h_flex().gap_1().items_center().text_xs().text_color(color)
                    .child(div().size(px(5.)).rounded_full().bg(color)).child(crate::i18n::text(status))))
            .child(v_flex().gap_2().child(field("Display name", &c.alias))
                .child(hint("Used in the sidebar, tabs and status bar. Leave empty to use the kubeconfig name.", cx)))
            .child(v_flex().gap_3().child(heading("Cluster icon"))
                .child(div().grid().grid_cols(columns).gap_2().children(icons))
                .child(inline_action(Button::new("custom-cluster-icon").link().icon(IconName::Upload).label(crate::i18n::text("Import SVG…"))
                    .on_click(cx.listener(|view, _, window, cx| view.choose_icon(window, cx)))))
                .when(matches!(c.icon, ClusterIcon::Custom(_)), |form| form.child(h_flex().gap_2()
                    .child(settings::icon(&c.icon)).child(hint("Custom SVG icon", cx)))))
            .child(v_flex().gap_1().p_3().rounded_lg().bg(cx.theme().muted)
                .child(hint("Kubeconfig context", cx))
                .child(div().font_family(cx.theme().mono_font_family.clone()).text_size(cx.theme().mono_font_size)
                    .child(crate::copyable_text::copyable_text("cluster-context", c.id.context_name().to_string()))))
            .into_any_element()
    }

    fn metrics_form(&self, c: &ClusterEditor, cx: &mut Context<Self>) -> AnyElement {
        let choices = [
            (
                0,
                "Kubernetes Metrics API",
                "Use metrics-server from this cluster.",
            ),
            (1, "Prometheus", "Query an external Prometheus endpoint."),
            (2, "Disabled", "Do not fetch usage metrics."),
        ]
        .into_iter()
        .map(|(source, label, description)| {
            radio(("metrics-source", source as usize))
                .w_full()
                .p_3()
                .border_b_1()
                .border_color(cx.theme().border)
                .checked(c.metrics == source)
                .label(crate::i18n::text(label))
                .child(hint(description, cx))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Page::Cluster(c) = &mut view.page {
                        c.metrics = source;
                    }
                    view.dirty = true;
                    view.message = None;
                    cx.notify();
                }))
        });
        v_flex().gap_4()
            .child(v_flex().border_1().border_color(cx.theme().border).rounded_lg().overflow_hidden().children(choices))
            .when(c.metrics == 1, |form| form
                .child(field("Prometheus URL", &c.url))
                .child(hint("A URL with a base path is supported.", cx))
                .child(field("Bearer token · optional", &c.token))
                .child(v_flex().gap_4().pt_3().border_t_1().border_color(cx.theme().border)
                    .child(inline_action(Button::new("metrics-query-disclosure").ghost().icon(if self.queries_expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                        .label(crate::i18n::text("Query configuration")).on_click(cx.listener(|view, _, _, cx| {
                            view.queries_expanded = !view.queries_expanded;
                            cx.notify();
                        }))))
                    .when(self.queries_expanded, |queries| queries
                        .child(field("Pod CPU query", &c.pod_cpu))
                        .child(field("Pod memory query", &c.pod_memory))
                        .child(field("Node CPU query", &c.node_cpu))
                        .child(field("Node memory query", &c.node_memory))
                        .child(field("Container CPU query", &c.container_cpu))
                        .child(field("Container memory query", &c.container_memory))
                        .child(hint("Queries return CPU in cores and memory in bytes. Pod results require namespace/pod labels; node results require a node label; container results require namespace/pod/container labels. Add cluster selectors when Prometheus contains multiple clusters.", cx))))
                .child(inline_action(Button::new("test-metrics").outline().icon(IconName::Activity).disabled(self.testing)
                    .label(crate::i18n::text(if self.testing { "Testing…" } else { "Test metrics source" }))
                    .on_click(cx.listener(|view, _, window, cx| view.test_metrics(window, cx))))))
            .when(c.metrics == 0, |form| form.child(hint("Uses metrics.k8s.io. Clusters without metrics-server show no CPU or memory samples.", cx)))
            .into_any_element()
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let cluster = matches!(self.page, Page::Cluster(_));
        let (icon, subtitle) = match &self.page {
            Page::Application(_) => (Icon::new(IconName::RadioTower), "Preferences".to_owned()),
            Page::Cluster(c) => (settings::icon(&c.icon), c.id.display_name().to_owned()),
        };
        let sections: &[Section] = if cluster {
            &Section::CLUSTER
        } else {
            &Section::APPLICATION
        };
        v_flex()
            .w(px(180.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .bg(cx.theme().tokens.sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .px_3()
            .py_5()
            .gap_5()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .px_1()
                    .child(
                        div()
                            .size(px(32.))
                            .flex_shrink_0()
                            .rounded_lg()
                            .bg(cx.theme().tokens.sidebar_accent)
                            .text_color(cx.theme().sidebar_accent_foreground)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon.size_5()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(crate::i18n::text(if cluster {
                                        "Cluster"
                                    } else {
                                        "Beacon"
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().sidebar_foreground.opacity(0.7))
                                    .truncate()
                                    .child(subtitle),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .text_xs()
                            .text_color(cx.theme().sidebar_foreground.opacity(0.7))
                            .child(if cluster {
                                "THIS CLUSTER"
                            } else {
                                "APPLICATION"
                            }),
                    )
                    .children(sections.iter().copied().map(|section| {
                        let selected = self.section == section;
                        NavigationButton::new(section.id())
                            .selected(selected)
                            .w_full()
                            .justify_start()
                            .h(px(38.))
                            .px_2()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().transparent)
                            .accessibility_label(crate::i18n::text(section.label()))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .items_center()
                                    .child(Icon::new(section.icon()).size_4())
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .child(crate::i18n::text(section.label())),
                                    ),
                            )
                            .text_sm()
                            .bg(if selected {
                                Background::from(cx.theme().tokens.sidebar_accent)
                            } else {
                                Background::from(cx.theme().transparent)
                            })
                            .text_color(if selected {
                                cx.theme().sidebar_accent_foreground
                            } else {
                                cx.theme().sidebar_foreground
                            })
                            .hover(|style| {
                                style
                                    .bg(cx.theme().tokens.sidebar_accent.opacity(0.8))
                                    .text_color(cx.theme().sidebar_accent_foreground)
                            })
                            .focus_visible(|style| style.border_color(cx.theme().ring))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.select_section(section, window, cx)
                            }))
                    })),
            )
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(cx.theme().sidebar_foreground.opacity(0.7))
                    .child(if cluster {
                        "Settings stored locally".to_owned()
                    } else {
                        crate::i18n::message(
                            "messages.version",
                            &[("value0", (env!("CARGO_PKG_VERSION")).to_string())],
                        )
                        .to_string()
                    }),
            )
            .into_any_element()
    }
}
impl Render for PreferencesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match (&self.page, self.section) {
            (Page::Application(t), Section::Appearance) => self.appearance_form(t, cx),
            (Page::Application(_), Section::Workspace) => self.context_display_form(window, cx),
            (Page::Application(t), Section::Themes) => self.theme_form(t, cx),
            (Page::Application(_), Section::Updates) => self.updates_form(cx),
            (Page::Application(_), Section::Sources) => {
                self.sources.as_ref().unwrap().clone().into_any_element()
            }
            (Page::Cluster(c), Section::Identity) => self.identity_form(c, window, cx),
            (Page::Cluster(c), Section::Metrics) => self.metrics_form(c, cx),
            (Page::Cluster(c), Section::Yaml) => self.yaml_folding_form(c, cx),
            _ => self.proxy_form(cx),
        };
        let directory = settings::store(cx).read(cx).directory.clone();
        let cluster = matches!(self.page, Page::Cluster(_));
        let status = if self.section == Section::Themes {
            "Preview only · Apply to use this theme across all windows"
        } else if self.dirty && matches!(self.section, Section::Updates | Section::Sources) {
            "Other settings have unsaved changes"
        } else if self.dirty {
            "Unsaved changes"
        } else {
            match self.section {
                Section::Yaml => "Folding applies the next time a resource opens",
                Section::Identity => "Changes apply across cluster views after saving",
                Section::Connection | Section::Metrics => "Connection changes require a reconnect",
                Section::Updates => "Update preferences save automatically",
                Section::Sources => "Source changes save automatically · Connections stay open",
                _ => "Changes apply across all windows after saving",
            }
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .font_family(cx.theme().font_family.clone())
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(|_: &crate::app::CloseTab, window, cx| {
                window.defer(cx, |window, _| window.remove_window())
            })
            .child(
                TitleBar::new().child(
                    div()
                        .id("settings-window-title")
                        .test_support()
                        .aria_label(crate::i18n::text(if cluster {
                            "Cluster settings"
                        } else {
                            "Application settings"
                        }))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child(crate::i18n::text(if cluster {
                            "Cluster settings"
                        } else {
                            "Application settings"
                        })),
                ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(self.sidebar(cx))
                    .child(
                        div()
                            .id(format!("preferences-scroll-{}", self.section.id()))
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .child(
                                v_flex()
                                    .w_full()
                                    .p_6()
                                    .gap_5()
                                    .child(
                                        v_flex()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_size(rems(1.35))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(crate::i18n::text(self.section.title())),
                                            )
                                            .child(hint(self.section.description(), cx)),
                                    )
                                    .child(body),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .when_some(self.message.clone(), |footer, (error, message)| {
                        footer.child(
                            div()
                                .px_4()
                                .pt_3()
                                .text_sm()
                                .text_color(if error {
                                    cx.theme().danger
                                } else {
                                    cx.theme().success
                                })
                                .child(crate::copyable_text::copyable_text(
                                    "preferences-message",
                                    message,
                                )),
                        )
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .px_4()
                            .py_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(crate::i18n::text(status)),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_2()
                                    .when(
                                        !cluster
                                            && !matches!(
                                                self.section,
                                                Section::Updates
                                                    | Section::Themes
                                                    | Section::Sources
                                            ),
                                        |bar| {
                                            bar.child(
                                                Button::new("open-settings-folder")
                                                    .ghost()
                                                    .icon(IconName::FolderOpen)
                                                    .label(crate::i18n::text("Config folder"))
                                                    .tooltip(directory.display().to_string())
                                                    .on_click(cx.listener(
                                                        move |view, _, _, cx| {
                                                            match std::fs::create_dir_all(
                                                                &directory,
                                                            ) {
                                                                Ok(()) => {
                                                                    cx.open_with_system(&directory)
                                                                }
                                                                Err(error) => {
                                                                    view.message = Some((
                                                                        true,
                                                                        error.to_string(),
                                                                    ));
                                                                    cx.notify();
                                                                }
                                                            }
                                                        },
                                                    )),
                                            )
                                        },
                                    )
                                    .when(cluster, |bar| {
                                        bar.child(
                                            Button::new("save-reconnect")
                                                .outline()
                                                .label(crate::i18n::text("Save & reconnect"))
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.save(true, window, cx)
                                                })),
                                        )
                                    })
                                    .when(self.section == Section::Themes, |bar| {
                                        bar.child(
                                            Button::new("save-theme")
                                                .outline()
                                                .label(self.theme_save_label(cx))
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.save_custom_theme(false, window, cx)
                                                })),
                                        )
                                        .child(
                                            Button::new("apply-theme")
                                                .primary()
                                                .label(self.theme_apply_label())
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.save_custom_theme(true, window, cx)
                                                })),
                                        )
                                    })
                                    .when(
                                        self.section != Section::Themes
                                            && (!matches!(
                                                self.section,
                                                Section::Updates | Section::Sources
                                            ) || self.dirty),
                                        |bar| {
                                            bar.child(
                                                Button::new("save-preferences")
                                                    .primary()
                                                    .label(crate::i18n::text(
                                                        if matches!(
                                                            self.section,
                                                            Section::Updates | Section::Sources
                                                        ) {
                                                            "Save other settings"
                                                        } else {
                                                            "Save changes"
                                                        },
                                                    ))
                                                    .on_click(cx.listener(
                                                        |view, _, window, cx| {
                                                            view.save(false, window, cx)
                                                        },
                                                    )),
                                            )
                                        },
                                    ),
                            ),
                    ),
            )
    }
}

fn import_icon(path: PathBuf, directory: PathBuf) -> Result<PathBuf, String> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
    {
        return Err("Choose an SVG image.".into());
    }
    let metadata = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    if metadata.len() > 512 * 1024 {
        return Err("SVG icons must be smaller than 512 KiB.".into());
    }
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let text = std::str::from_utf8(&data).map_err(|_| "SVG must contain UTF-8 text.")?;
    if !text.contains("<svg") {
        return Err("The file is not an SVG image.".into());
    }
    use sha2::{Digest, Sha256};
    let icons = directory.join("icons");
    std::fs::create_dir_all(&icons).map_err(|e| e.to_string())?;
    let path = icons.join(format!("{:x}.svg", Sha256::digest(&data)));
    std::fs::write(&path, data).map_err(|e| e.to_string())?;
    Ok(path)
}

#[cfg(all(test, feature = "ui-tests"))]
mod update_tests {
    use super::*;
    use crate::feature_test_support::OpenTestWindow as _;
    use crate::updates::Status;
    use beacon_updater::{Asset, Format, Release};
    use gpui_kit::test::TestWindowExt as _;

    #[::core::prelude::v1::test]
    fn update_notes_and_errors_scroll_without_moving_the_settings_page() {
        use crate::feature_test_support as support;
        let directory = tempfile::tempdir().unwrap();
        let cx = &mut support::context();
        support::workspace(cx, directory.path());
        cx.update(|cx| {
            settings::store(cx).update(cx, |state, _| state.preferences.updates.auto_check = false);
            crate::updates::init(cx);
            crate::updates::store(cx).update(cx, |updater, _| {
                updater.status = Status::Available(Release {
                    version: "9.0.0".parse().unwrap(), notes: "Release note\n".repeat(200),
                    page: "https://github.com/yoogoc/beacon/releases/tag/v9.0.0".parse().unwrap(),
                    asset: Asset {
                        url: "https://github.com/yoogoc/beacon/releases/download/v9.0.0/Beacon.app.tar.gz".parse().unwrap(),
                        signature: String::new(), size: 1024, format: Format::App,
                    },
                });
            });
        });
        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(900.), px(650.)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    crate::feature_test_support::set_view_retention(window, false);
                    cx.new(|cx| {
                        let mut view = PreferencesView::new(None, window, cx);
                        view.section = Section::Updates;
                        view.update_notes_expanded = true;
                        view
                    })
                },
            )
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            support::assert_scroll_contained(
                "update-notes-scroll",
                "update-notes-content",
                Axis::Vertical,
                window,
                cx,
            );
            support::assert_outer_scrolls(
                "preferences-scroll-settings-updates",
                "update-status-card",
                window,
                cx,
            );
            // Exercise the other independently scrolling region in a shorter window.
            view.update(cx, |view, cx| {
                view.update_notes_expanded = false;
                cx.notify();
            });
            crate::updates::store(cx).update(cx, |updater, cx| {
                updater.status = Status::Failed {
                    message: "Update failure\n".repeat(200),
                    release: None,
                };
                cx.notify();
            });
            window.resize(size(px(900.), px(500.)));
            window.render_frame(cx);
            support::assert_scroll_contained(
                "update-error-scroll",
                "update-error-content",
                Axis::Vertical,
                window,
                cx,
            );
            support::assert_outer_scrolls(
                "preferences-scroll-settings-updates",
                "update-status-card",
                window,
                cx,
            );
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn settings_render_update_states_without_retained_views() {
        let directory = tempfile::tempdir().unwrap();
        let cx = &mut TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::app::init(directory.path().join("logs"), cx);
            settings::store(cx).update(cx, |state, _| {
                state.preferences = settings::Preferences::default();
                state.preferences.updates.auto_check = false;
                state.directory = directory.path().to_owned();
                state.load_error = None;
            });
            crate::Bridge::init(cx).unwrap();
            crate::updates::init(cx);
        });
        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                crate::feature_test_support::set_view_retention(window, false);
                cx.new(|cx| PreferencesView::new(None, window, cx))
            })
        });
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
            })
            .unwrap();
        };
        draw(cx);
        cx.update_window(window, |_, window, cx| {
            window.click("settings-updates", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, _| {
            assert!(window.find("check-updates").visible());
            assert!(window.find("auto-check-updates").visible());
            assert!(window.try_find("save-preferences").is_none());
            assert!(window.try_find("open-settings-folder").is_none());
        })
        .unwrap();
        let release = Release {
            version: "0.2.8".parse().unwrap(),
            notes: "Release notes\n".repeat(200),
            page: "https://github.com/yoogoc/beacon/releases/tag/v0.2.8"
                .parse()
                .unwrap(),
            asset: Asset {
                url: "https://github.com/yoogoc/beacon/releases/download/v0.2.8/Beacon.app.tar.gz"
                    .parse()
                    .unwrap(),
                signature: String::new(),
                size: 1024,
                format: Format::App,
            },
        };
        cx.update(|cx| {
            crate::updates::store(cx).update(cx, |updater, cx| {
                updater.installation = beacon_updater::Installation::MacApp {
                    bundle: "/tmp/Beacon.app".into(),
                    executable: "/tmp/Beacon.app/Contents/MacOS/beacon".into(),
                };
                updater.status = Status::Available(release.clone());
                cx.notify();
            })
        });
        draw(cx);
        cx.update_window(window, |_, window, _| {
            assert!(window.find("download-update").visible());
            assert!(window.try_find("update-notes-scroll").is_none());
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.click("update-notes-disclosure", cx);
            let notes = window.find("update-notes-scroll");
            assert!(notes.visible());
            assert!(notes.bounds().size.height <= px(220.));
            window.click("update-notes-disclosure", cx);
            assert!(window.try_find("update-notes-scroll").is_none());
        })
        .unwrap();
        for appearance in [Appearance::Light, Appearance::Dark] {
            cx.update(|cx| {
                settings::store(cx).update(cx, |state, _| {
                    state.preferences.appearance = appearance;
                });
                settings::apply(None, cx);
            });
            for width in [650., 880., 1100.] {
                cx.update_window(window, |_, window, cx| {
                    window.resize(size(px(width), px(1000.)));
                    window.render_frame(cx);
                    window.render_frame(cx);
                    let card = window.find("update-status-card").bounds();
                    for id in [
                        "download-update",
                        "check-updates",
                        "update-notes-disclosure",
                        "update-release-page",
                    ] {
                        let button = window.find(id);
                        assert!(button.visible(), "{id} at {width}");
                        assert!(
                            card.contains(&button.bounds().center()),
                            "{id} is outside its card at {width}"
                        );
                        assert!(
                            button.bounds().right() <= card.right(),
                            "{id} overflows at {width}"
                        );
                    }
                })
                .unwrap();
            }
        }
        for received in [0, 512, 1024] {
            cx.update(|cx| {
                crate::updates::store(cx).update(cx, |updater, cx| {
                    updater.status = Status::Downloading {
                        release: release.clone(),
                        received,
                        total: 1024,
                    };
                    cx.notify();
                })
            });
            draw(cx);
            cx.update_window(window, |_, window, _| {
                assert!(window.find("cancel-update").visible());
                let progress = window.find("update-download-progress");
                assert_eq!(progress.role(), Some(Role::ProgressIndicator));
                assert!(progress.bounds().size.width > px(0.));
            })
            .unwrap();
        }
        let failure = "Signature verification failed\n".repeat(12);
        cx.update(|cx| {
            crate::updates::store(cx).update(cx, |updater, cx| {
                updater.status = Status::Failed {
                    message: failure.clone(),
                    release: Some(release.clone()),
                };
                cx.notify();
            })
        });
        draw(cx);
        cx.update_window(window, |_, window, cx| {
            assert!(window.find("download-update").visible());
            assert!(window.find("update-error-row").visible());
            assert!(window.find("update-error-scroll").bounds().size.height <= px(120.));
            window.right_click("update-error-scroll", cx);
        })
        .unwrap();
        cx.run_until_parked();
        draw(cx);
        cx.update_window(window, |_, window, cx| {
            let copy = gpui_kit::base::test_support::snapshots(window)
                .into_iter()
                .find(|item| {
                    item.role() == Some(Role::MenuItem)
                        && item.label() == Some(crate::i18n::text("Copy").as_ref())
                })
                .unwrap();
            window.click(copy.path().last().unwrap().clone(), cx);
            assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), failure);
        })
        .unwrap();
        cx.update(|cx| {
            crate::updates::store(cx).update(cx, |updater, cx| {
                updater.installation = beacon_updater::Installation::Managed;
                updater.status = Status::Available(release);
                cx.notify();
            })
        });
        draw(cx);
        cx.update_window(window, |_, window, cx| {
            assert!(window.find("get-update-package").visible());
            window.click("auto-download-updates", cx);
            assert!(!view.read(cx).updates.auto_download);
            assert!(
                !settings::store(cx)
                    .read(cx)
                    .preferences
                    .updates
                    .auto_download
            );
        })
        .unwrap();
        cx.update(|cx| {
            crate::updates::store(cx).update(cx, |updater, cx| {
                updater.status = Status::Installing;
                cx.notify();
            });
        });
        draw(cx);
        cx.update_window(window, |_, window, _| {
            assert!(window.find("install-update").visible());
            assert!(window.try_find("cancel-update").is_none());
        })
        .unwrap();
        cx.update(|cx| {
            crate::updates::store(cx).update(cx, |updater, cx| {
                updater.status = Status::Idle;
                cx.notify();
            });
        });
        draw(cx);
        cx.update_window(window, |_, window, cx| {
            window.click("Development", cx);
            assert_eq!(
                settings::store(cx).read(cx).preferences.updates.channel,
                beacon_updater::Channel::Development
            );
            assert!(!view.read(cx).dirty);
            assert!(directory.path().join("settings.json").exists());
            window.click("auto-check-updates", cx);
            assert!(view.read(cx).updates.auto_check);
            let saved: settings::Preferences = serde_json::from_slice(
                &std::fs::read(directory.path().join("settings.json")).unwrap(),
            )
            .unwrap();
            assert!(saved.updates.auto_check);
            window.click("auto-check-updates", cx);
            assert!(!view.read(cx).updates.auto_check);
            view.update(cx, |view, cx| {
                view.dirty = true;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("save-preferences").visible());
        })
        .unwrap();
    }

    fn setup(cx: &mut TestAppContext, directory: &std::path::Path) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::app::init(directory.join("logs"), cx);
            settings::store(cx).update(cx, |state, _| {
                state.preferences = settings::Preferences::default();
                state.directory = directory.to_owned();
                state.load_error = None;
            });
            settings::apply(None, cx);
        });
    }

    #[cfg(not(feature = "app-store"))]
    #[::core::prelude::v1::test]
    fn local_terminal_preferences_validate_and_persist_without_running_the_program() {
        let directory = tempfile::tempdir().unwrap();
        let cx = &mut TestAppContext::single();
        setup(cx, directory.path());
        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                crate::feature_test_support::set_view_retention(window, false);
                cx.new(|cx| PreferencesView::new(None, window, cx))
            })
        });
        cx.update_window(window, |_, window, cx| {
            window.resize(size(px(880.), px(850.)));
            window.render_frame(cx);
            window.click("settings-workspace", cx);
            window.render_frame(cx);
            let field = view.read(cx).terminal_command.clone();
            assert!(view.read(cx).terminal_namespace);
            field.update(cx, |input, cx| {
                input.replace_all("\"unfinished", window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        let command = r#"fixture-shell --option "two words""#;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(view.read(cx).dirty);
            window.click("save-preferences", cx);
            assert!(matches!(view.read(cx).message, Some((true, _))));
            assert!(
                settings::store(cx)
                    .read(cx)
                    .preferences
                    .local_terminal
                    .command
                    .is_empty()
            );
            let field = view.read(cx).terminal_command.clone();
            field.update(cx, |input, cx| input.replace_all(command, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("local-terminal-namespace", cx);
            window.click("save-preferences", cx);
            assert!(!view.read(cx).dirty);
            let saved: settings::Preferences = serde_json::from_slice(
                &std::fs::read(directory.path().join("settings.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(saved.local_terminal.command, command);
            assert!(!saved.local_terminal.inherit_namespace);
            window.remove_window();
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn context_sources_cards_keep_a_draft_and_save_the_selected_layout() {
        let directory = tempfile::tempdir().unwrap();
        let cx = &mut TestAppContext::single();
        setup(cx, directory.path());
        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                crate::feature_test_support::set_view_retention(window, false);
                cx.new(|cx| PreferencesView::new(None, window, cx))
            })
        });
        cx.update_window(window, |_, window, cx| {
            window.resize(size(px(880.), px(850.)));
            window.render_frame(cx);
            window.click("settings-workspace", cx);
            for width in [650., 880., 1100.] {
                window.resize(size(px(width), px(1000.)));
                window.render_frame(cx);
                window.render_frame(cx);
                for id in ["context-display-groups", "context-display-labels"] {
                    let card = window.find(id);
                    assert!(card.visible());
                    assert!(
                        card.bounds().right() <= window.bounds().size.width,
                        "{id} at width {width}: card={:?}, window={:?}",
                        card.bounds(),
                        window.bounds()
                    );
                }
            }
            window.click("context-display-labels", cx);
            assert!(view.read(cx).dirty);
            assert_eq!(
                settings::store(cx).read(cx).preferences.context_display,
                ContextDisplay::SourceGroups
            );
            window.click("settings-network", cx);
            window.click("save-preferences", cx);
            assert!(!view.read(cx).dirty);
            assert_eq!(
                settings::store(cx).read(cx).preferences.context_display,
                ContextDisplay::SourceLabels
            );
            let saved: settings::Preferences = serde_json::from_slice(
                &std::fs::read(directory.path().join("settings.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(saved.context_display, ContextDisplay::SourceLabels);
            window.remove_window();
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn cluster_settings_keep_drafts_across_sections_and_save_together() {
        let directory = tempfile::tempdir().unwrap();
        let cx = &mut TestAppContext::single();
        setup(cx, directory.path());
        let id = ClusterId::new("test-cluster");
        let (window, view) = cx.open_test_window(|cx| {
            let id = id.clone();
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(880.), px(760.)),
                    })),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    crate::feature_test_support::set_view_retention(window, false);
                    cx.new(|cx| PreferencesView::new(Some(id), window, cx))
                },
            )
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            view.update(cx, |view, cx| {
                let Page::Cluster(c) = &view.page else {
                    panic!()
                };
                c.alias
                    .update(cx, |input, cx| input.set_value("Development", window, cx));
                c.alias.read(cx).focus_handle(cx).focus(window, cx);
            });
            window.click("settings-connection", cx);
            assert!(view.read(cx).focus.is_focused(window));
            window.click(("proxy-choice", 3usize), cx);
            view.update(cx, |view, cx| {
                view.proxy.url.update(cx, |input, cx| {
                    input.set_value("http://localhost:7890", window, cx)
                })
            });
            window.click("settings-metrics", cx);
            window.click(("metrics-source", 1usize), cx);
            assert!(!view.read(cx).queries_expanded);
            window.click("metrics-query-disclosure", cx);
            assert!(view.read(cx).queries_expanded);
            view.update(cx, |view, cx| {
                let Page::Cluster(c) = &view.page else {
                    panic!()
                };
                c.url.update(cx, |input, cx| {
                    input.set_value("https://prometheus.example.com", window, cx)
                });
                c.pod_cpu.update(cx, |input, cx| {
                    input.set_value("custom_cpu_query", window, cx)
                });
                c.container_cpu.update(cx, |input, cx| {
                    input.set_value("custom_container_cpu", window, cx)
                });
                c.container_memory.update(cx, |input, cx| {
                    input.set_value("custom_container_memory", window, cx)
                });
            });
            window.click("settings-yaml", cx);
            window.click(("yaml-fold-field", 1usize), cx);
            view.update(cx, |view, cx| {
                let Page::Cluster(c) = &view.page else {
                    panic!()
                };
                c.yaml_field.update(cx, |input, cx| {
                    input.set_value("spec.template.metadata", window, cx)
                });
            });
            window.click("add-yaml-fold-field", cx);
            window.click("settings-identity", cx);
            let Page::Cluster(c) = &view.read(cx).page else {
                panic!()
            };
            assert_eq!(value(&c.alias, cx), "Development");
            assert_eq!(value(&c.pod_cpu, cx), "custom_cpu_query");
            assert_eq!(value(&c.container_cpu, cx), "custom_container_cpu");
            assert_eq!(c.yaml_folding.fields.len(), 6);
            window.click("save-preferences", cx);
        })
        .unwrap();
        cx.update(|cx| {
            let store = settings::store(cx);
            let saved = &store.read(cx).preferences.clusters[id.as_str()];
            assert_eq!(saved.alias, "Development");
            assert_eq!(
                saved.proxy,
                Some(Proxy::Custom("http://localhost:7890".into()))
            );
            let MetricsSource::Prometheus(metrics) = &saved.metrics else {
                panic!()
            };
            assert_eq!(metrics.pod_cpu, "custom_cpu_query");
            assert_eq!(metrics.container_cpu, "custom_container_cpu");
            assert_eq!(metrics.container_memory, "custom_container_memory");
            assert!(!saved.yaml_folding.fields[1].collapsed);
            assert_eq!(saved.yaml_folding.fields[5].path, "spec.template.metadata");
            assert!(!view.read(cx).dirty);
            assert!(directory.path().join("settings.json").exists());
            assert!(
                cx.global::<crate::connections::SharedConnections>()
                    .0
                    .read(cx)
                    .sessions
                    .is_empty()
            );
        });
    }

    #[::core::prelude::v1::test]
    fn custom_theme_preview_is_local_until_saved_from_another_section() {
        let directory = tempfile::tempdir().unwrap();
        let cx = &mut TestAppContext::single();
        setup(cx, directory.path());
        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(880.), px(760.)),
                    })),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    crate::feature_test_support::set_view_retention(window, false);
                    cx.new(|cx| PreferencesView::new(None, window, cx))
                },
            )
        });
        cx.update_window(window, |_, window, cx| {
            let fonts = view.read(cx).fonts.clone().unwrap();
            fonts.update(cx, |fonts, _| {
                fonts._load = None;
                fonts.names = Some(vec![CustomTheme::default().mono_font_family].into());
            });
            window.render_frame(cx);
            let original = cx.theme().button_primary_foreground;
            window.click("settings-themes", cx);
            view.update(cx, |view, cx| {
                let Page::Application(t) = &view.page else {
                    panic!()
                };
                t.name
                    .update(cx, |input, cx| input.set_value("Local preview", window, cx));
                t.size
                    .update(cx, |input, cx| input.set_value("18", window, cx));
                t.color.update(cx, |input, cx| {
                    input.set_value("#11AA77", window, cx);
                    cx.emit(InputEvent::Change);
                });
            });
            assert_eq!(cx.theme().button_primary_foreground, original);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let Page::Application(t) = &view.read(cx).page else {
                panic!()
            };
            assert_eq!(t.preview.button_primary_foreground, rgb(0x11aa77).into());
            assert_eq!(t.preview.font_size, px(18.));
            assert!(settings::store(cx).read(cx).preferences.themes.is_empty());
            window.click("settings-network", cx);
            window.click(("proxy-choice", 1usize), cx);
            window.click("save-preferences", cx);
        })
        .unwrap();
        cx.update(|cx| {
            let store = settings::store(cx);
            let saved = &store.read(cx).preferences;
            assert_eq!(saved.appearance, Appearance::Custom("Local preview".into()));
            assert_eq!(saved.themes["Local preview"].font_size, 18.);
            assert_eq!(
                saved.themes["Local preview"].colors["button.primary.foreground"],
                "#11AA77"
            );
            assert_eq!(saved.proxy, Proxy::Direct);
            assert!(!view.read(cx).dirty);
        });
    }
}
