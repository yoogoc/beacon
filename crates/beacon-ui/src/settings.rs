//! Local preferences. Context keys remain the original kubeconfig identities.
use beacon_kube::{
    ClusterId,
    connection::{ConnectionOptions, MetricsSource, Proxy},
};
use gpui_kit::{
    component::{Theme, ThemeConfig, ThemeConfigColors, ThemeMode},
    *,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, LazyLock},
};

pub(crate) fn color_roles() -> &'static [String] {
    static ROLES: LazyLock<Vec<String>> = LazyLock::new(|| {
        let colors = serde_json::to_value(ThemeConfigColors::default())
            .expect("theme color schema is serializable");
        let mut roles: Vec<_> = colors
            .as_object()
            .expect("theme colors form an object")
            .keys()
            .cloned()
            .collect();
        roles.sort_unstable();
        roles
    });
    &ROLES
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "name", rename_all = "snake_case")]
pub(crate) enum Appearance {
    #[default]
    Light,
    Dark,
    Custom(String),
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ContextDisplay {
    #[default]
    SourceGroups,
    SourceLabels,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ContainerLayout {
    #[default]
    Workbench,
    Grouped,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CustomTheme {
    pub name: String,
    pub dark: bool,
    pub font_family: String,
    pub font_size: f32,
    pub mono_font_family: String,
    pub mono_font_size: f32,
    pub colors: BTreeMap<String, String>,
}
impl Default for CustomTheme {
    fn default() -> Self {
        Self {
            name: "My theme".into(),
            dark: false,
            font_family: ".SystemUIFont".into(),
            font_size: 16.,
            mono_font_family: if cfg!(target_os = "macos") {
                "Menlo"
            } else if cfg!(target_os = "windows") {
                "Consolas"
            } else {
                "DejaVu Sans Mono"
            }
            .into(),
            mono_font_size: 13.,
            colors: BTreeMap::new(),
        }
    }
}
impl CustomTheme {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.name.len() > 80 {
            return Err("Theme name must contain 1–80 characters.".into());
        }
        if self.font_family.trim().is_empty() || self.mono_font_family.trim().is_empty() {
            return Err("Choose an installed font family.".into());
        }
        if !self.font_size.is_finite()
            || !(10. ..=30.).contains(&self.font_size)
            || !self.mono_font_size.is_finite()
            || !(10. ..=30.).contains(&self.mono_font_size)
        {
            return Err("Font sizes must be between 10 and 30 px.".into());
        }
        for (role, color) in &self.colors {
            if color_roles().binary_search(role).is_err() {
                return Err(crate::i18n::message(
                    "messages.unknown_theme_color_role",
                    &[("role", (role).to_string())],
                )
                .to_string());
            }
            if !color.starts_with('#')
                || !matches!(color.len(), 4 | 7 | 9)
                || !color[1..].bytes().all(|c| c.is_ascii_hexdigit())
            {
                return Err(crate::i18n::message(
                    "messages.role_use_a_hex_color_such_as_3b82f6",
                    &[("role", (role).to_string())],
                )
                .to_string());
            }
        }
        Ok(())
    }
    fn config(&self, base: &Theme) -> ThemeConfig {
        let mut config = if self.dark {
            base.dark_theme.as_ref().clone()
        } else {
            base.light_theme.as_ref().clone()
        };
        config.name = self.name.clone().into();
        config.mode = if self.dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        config.font_family = Some(self.font_family.clone().into());
        config.font_size = Some(self.font_size);
        config.mono_font_family = Some(self.mono_font_family.clone().into());
        config.mono_font_size = Some(self.mono_font_size);
        let mut colors = serde_json::to_value(&config.colors).unwrap_or_default();
        for (role, value) in &self.colors {
            colors[role] = serde_json::Value::String(value.clone());
        }
        if let Ok(colors) = serde_json::from_value(colors) {
            config.colors = colors;
        }
        config
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(crate) enum ClusterIcon {
    #[default]
    Kubernetes,
    Server,
    Cloud,
    Workloads,
    Storage,
    Shield,
    Custom(PathBuf),
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ClusterSettings {
    pub alias: String,
    pub icon: ClusterIcon,
    /// None inherits the global proxy. Direct explicitly overrides it.
    pub proxy: Option<Proxy>,
    pub metrics: MetricsSource,
    pub yaml_folding: crate::yaml_folding::YamlFolding,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LocalTerminal {
    pub command: String,
    pub inherit_namespace: bool,
}

impl Default for LocalTerminal {
    fn default() -> Self {
        Self {
            command: String::new(),
            inherit_namespace: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Preferences {
    pub language: crate::i18n::Language,
    pub appearance: Appearance,
    pub app_icon: crate::app_icon::Settings,
    pub context_display: ContextDisplay,
    pub local_terminal: LocalTerminal,
    pub container_layout: ContainerLayout,
    pub themes: BTreeMap<String, CustomTheme>,
    pub proxy: Proxy,
    pub clusters: BTreeMap<String, ClusterSettings>,
    pub updates: beacon_updater::Preferences,
    pub resources: BTreeMap<String, crate::table_preferences::ResourcePreferences>,
    pub kubeconfigs: beacon_kube::sources::Preferences,
    pub favorites: crate::global_search::Favorites,
    pub forwards: Vec<crate::forward_dialog::Preset>,
}
impl Preferences {
    pub fn yaml_folding(&self, id: &ClusterId) -> crate::yaml_folding::YamlFolding {
        self.clusters
            .get(id.as_str())
            .map(|cluster| cluster.yaml_folding.clone())
            .unwrap_or_default()
    }
    pub fn connection(&self, id: &ClusterId) -> ConnectionOptions {
        let cluster = self.clusters.get(id.as_str());
        ConnectionOptions {
            proxy: cluster
                .and_then(|c| c.proxy.clone())
                .unwrap_or_else(|| self.proxy.clone()),
            metrics: cluster.map(|c| c.metrics.clone()).unwrap_or_default(),
        }
    }
    fn validate(&self) -> Result<(), String> {
        self.kubeconfigs.validate()?;
        self.proxy.validate()?;
        for resource in self.resources.values() {
            resource.validate()?;
        }
        for theme in self.themes.values() {
            theme.validate()?;
        }
        if let Appearance::Custom(name) = &self.appearance
            && !self.themes.contains_key(name)
        {
            return Err("Selected custom theme is missing.".into());
        }
        for c in self.clusters.values() {
            c.yaml_folding.validate()?;
            ConnectionOptions {
                proxy: c.proxy.clone().unwrap_or_default(),
                metrics: c.metrics.clone(),
            }
            .validate()?;
        }
        Ok(())
    }
}

pub(crate) struct Changed(pub Option<ClusterId>);
pub(crate) struct State {
    pub preferences: Preferences,
    pub directory: PathBuf,
    pub load_error: Option<String>,
    base: Theme,
    _debounced_save: Option<Task<()>>,
}
impl EventEmitter<Changed> for State {}
struct Store(Entity<State>);
impl Global for Store {}
pub(crate) fn store(cx: &App) -> Entity<State> {
    cx.global::<Store>().0.clone()
}
pub(crate) fn try_store(cx: &App) -> Option<Entity<State>> {
    cx.try_global::<Store>().map(|store| store.0.clone())
}
pub(crate) fn init(cx: &mut App) {
    let directory = std::env::var_os("BEACON_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| beacon_updater::paths::config_dir().expect("config directory"));
    let result = read(&directory);
    let (preferences, load_error) = match result {
        Ok(p) => (p, None),
        Err(e) => (Preferences::default(), Some(e)),
    };
    let base = Theme::global(cx).clone();
    let state = cx.new(|_| State {
        preferences,
        directory,
        load_error,
        base,
        _debounced_save: None,
    });
    cx.set_global(Store(state));
    crate::i18n::init(store(cx).read(cx).preferences.language, cx);
    crate::app_icon::init(cx);
    apply(None, cx);
}
fn read(directory: &Path) -> Result<Preferences, String> {
    let path = directory.join("settings.json");
    if !path.exists() {
        return Ok(Preferences::default());
    }
    let data = std::fs::read(path).map_err(|_| "Could not read saved preferences.".to_string())?;
    let mut preferences: Preferences = serde_json::from_slice(&data).map_err(|_| {
        "Saved preferences are invalid. The original file has been preserved.".to_string()
    })?;
    preferences.validate()?;
    preferences.app_icon.restore(directory);
    Ok(preferences)
}
pub(crate) fn save(
    preferences: Preferences,
    window: &mut Window,
    cx: &mut App,
) -> Result<(), String> {
    preferences.validate()?;
    let state = store(cx);
    let directory = state.read(cx).directory.clone();
    let previous = state.read(cx).preferences.app_icon.clone();
    let icon_changed = previous != preferences.app_icon;
    // Persist before updating the live settings, so failed writes never look saved.
    if icon_changed {
        preferences.app_icon.persist(&directory, &previous)?;
    }
    write(&directory, &preferences)?;
    preferences
        .app_icon
        .remove_superseded_copy(&directory, &previous);
    state.update(cx, |state, cx| {
        state._debounced_save = None;
        state.preferences = preferences;
        state.load_error = None;
        cx.emit(Changed(None));
        cx.notify();
    });
    if icon_changed {
        crate::app_icon::apply(cx);
    }
    apply(Some(window), cx);
    crate::i18n::apply(store(cx).read(cx).preferences.language, cx);
    cx.refresh_windows();
    Ok(())
}

/// Language saves independently of any open settings draft. The notification
/// refreshes cached preferences without reconnecting clusters or reapplying themes.
pub(crate) fn save_language(language: crate::i18n::Language, cx: &mut App) -> Result<(), String> {
    let state = store(cx);
    let mut preferences = state.read(cx).preferences.clone();
    preferences.language = language;
    write(&state.read(cx).directory, &preferences)?;
    state.update(cx, |state, cx| {
        state.preferences = preferences;
        cx.emit(Changed(None));
        cx.notify();
    });
    crate::i18n::apply(language, cx);
    cx.refresh_windows();
    Ok(())
}

/// Save this display preference independently of drafts in the settings window.
pub(crate) fn save_container_layout(layout: ContainerLayout, cx: &mut App) -> Result<(), String> {
    let state = store(cx);
    let mut preferences = state.read(cx).preferences.clone();
    preferences.container_layout = layout;
    write(&state.read(cx).directory, &preferences)?;
    state.update(cx, |state, cx| {
        state.preferences = preferences;
        cx.emit(Changed(None));
        cx.notify();
    });
    cx.refresh_windows();
    Ok(())
}
fn write(directory: &Path, preferences: &Preferences) -> Result<(), String> {
    std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let data = serde_json::to_vec_pretty(preferences).map_err(|e| e.to_string())?;
    let themes = directory.join("themes");
    std::fs::create_dir_all(&themes).map_err(|e| e.to_string())?;
    for (name, theme) in &preferences.themes {
        use sha2::{Digest, Sha256};
        let filename = format!("{:x}.json", Sha256::digest(name.as_bytes()));
        atomic_write(
            &themes.join(filename),
            &serde_json::to_vec_pretty(theme).map_err(|e| e.to_string())?,
        )?;
    }
    atomic_write(&directory.join("settings.json"), &data)?;
    Ok(())
}
pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("No settings directory.")?)
        .map_err(|e| e.to_string())?;
    temp.write_all(data)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    temp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

/// List customizations save independently, without reapplying the theme or
/// reconnecting clusters on every column resize or preset edit.
pub(crate) fn save_resource(
    key: String,
    resource: crate::table_preferences::ResourcePreferences,
    cx: &mut App,
) -> Result<(), String> {
    resource.validate()?;
    let store = store(cx);
    let mut preferences = store.read(cx).preferences.clone();
    preferences.resources.insert(key, resource);
    let directory = store.read(cx).directory.clone();
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    atomic_write(
        &directory.join("settings.json"),
        &serde_json::to_vec_pretty(&preferences).map_err(|error| error.to_string())?,
    )?;
    store.update(cx, |state, cx| {
        state._debounced_save = None;
        state.preferences = preferences;
        cx.notify();
    });
    Ok(())
}

/// Debounced background write for high-frequency layout updates (such as
/// column-width dragging) so `fsync` never stalls the GPUI foreground thread.
pub(crate) fn save_resource_debounced(
    key: String,
    resource: crate::table_preferences::ResourcePreferences,
    cx: &mut App,
) -> Result<(), String> {
    resource.validate()?;
    let store = store(cx);
    store.update(cx, |state, cx| {
        state.preferences.resources.insert(key, resource);
        let directory = state.directory.clone();
        let preferences = state.preferences.clone();
        state._debounced_save = Some(cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = std::fs::create_dir_all(&directory)
                        .map_err(|error| error.to_string())
                        .and_then(|()| {
                            let data = serde_json::to_vec_pretty(&preferences)
                                .map_err(|error| error.to_string())?;
                            atomic_write(&directory.join("settings.json"), &data)
                        })
                    {
                        tracing::warn!(%error, "could not persist debounced column layout");
                    }
                })
                .await;
        }));
        cx.notify();
    });
    Ok(())
}

/// Favorites are navigation preferences; saving them does not reconnect clusters or reapply themes.
pub(crate) fn save_favorites(
    favorites: crate::global_search::Favorites,
    cx: &mut App,
) -> Result<(), String> {
    let store = store(cx);
    let mut preferences = store.read(cx).preferences.clone();
    preferences.favorites = favorites;
    let directory = store.read(cx).directory.clone();
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    atomic_write(
        &directory.join("settings.json"),
        &serde_json::to_vec_pretty(&preferences).map_err(|error| error.to_string())?,
    )?;
    store.update(cx, |state, cx| {
        state.preferences = preferences;
        cx.emit(Changed(None));
        cx.notify();
    });
    Ok(())
}

/// Persist bookmarks only. Restoring a forward always requires an explicit user action.
pub(crate) fn save_forwards(
    forwards: Vec<crate::forward_dialog::Preset>,
    cx: &mut App,
) -> Result<(), String> {
    let store = store(cx);
    let mut preferences = store.read(cx).preferences.clone();
    preferences.forwards = forwards;
    let directory = store.read(cx).directory.clone();
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    atomic_write(
        &directory.join("settings.json"),
        &serde_json::to_vec_pretty(&preferences).map_err(|error| error.to_string())?,
    )?;
    store.update(cx, |state, cx| {
        state.preferences = preferences;
        cx.emit(Changed(None));
        cx.notify();
    });
    Ok(())
}
pub(crate) fn apply(window: Option<&mut Window>, cx: &mut App) {
    let state = store(cx);
    let state = state.read(cx);
    let base = state.base.clone();
    let appearance = state.preferences.appearance.clone();
    let custom = if let Appearance::Custom(name) = &appearance {
        state.preferences.themes.get(name).cloned()
    } else {
        None
    };
    let custom_link = custom
        .as_ref()
        .is_some_and(|theme| theme.colors.contains_key("link"));
    cx.set_global(base.clone());
    let mode = if let Some(custom) = custom {
        let config = Rc::new(custom.config(&base));
        let mode = config.mode;
        Theme::global_mut(cx).apply_config(&config);
        mode
    } else if appearance == Appearance::Dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, window, cx);
    if !custom_link {
        // The neutral palette otherwise gives links the same colour as text.
        // Keep references visible while respecting every explicit theme override.
        let theme = Theme::global_mut(cx);
        theme.link = theme.info;
    }
    if crate::scroll::DESKTOP_SCROLLBARS {
        Theme::global_mut(cx).scrollbar_mode = gpui_kit::component::scroll::ScrollbarMode::Always;
    }
    Theme::sync_base(cx);
}
/// Build a local preview without changing the application theme or persisted settings.
pub(crate) fn preview_theme(appearance: &Appearance, custom: &CustomTheme, cx: &App) -> Theme {
    let mut theme = store(cx).read(cx).base.clone();
    let config = match appearance {
        Appearance::Custom(_) => Rc::new(custom.config(&theme)),
        Appearance::Dark => theme.dark_theme.clone(),
        Appearance::Light => theme.light_theme.clone(),
    };
    theme.apply_config(&config);
    if !matches!(appearance, Appearance::Custom(_)) || !custom.colors.contains_key("link") {
        theme.link = theme.info;
    }
    theme
}
pub(crate) fn toggle(window: &mut Window, cx: &mut App) {
    let mut p = store(cx).read(cx).preferences.clone();
    p.appearance = if Theme::global(cx).is_dark() {
        Appearance::Light
    } else {
        Appearance::Dark
    };
    if let Err(error) = save(p, window, cx) {
        tracing::warn!(%error,"could not save theme");
    }
}
pub(crate) fn icon(icon: &ClusterIcon) -> gpui_kit::component::Icon {
    use gpui_kit::component::Icon;
    match icon {
        ClusterIcon::Kubernetes => crate::icons::kubernetes(),
        ClusterIcon::Server => crate::icons::section(&crate::catalog::Section::Builtin(
            crate::catalog::Category::Cluster,
        )),
        ClusterIcon::Cloud => Icon::default().data(include_bytes!("../assets/cloud.svg")),
        ClusterIcon::Workloads => crate::icons::section(&crate::catalog::Section::Builtin(
            crate::catalog::Category::Workloads,
        )),
        ClusterIcon::Storage => crate::icons::section(&crate::catalog::Section::Builtin(
            crate::catalog::Category::Storage,
        )),
        ClusterIcon::Shield => crate::icons::section(&crate::catalog::Section::Builtin(
            crate::catalog::Category::AccessControl,
        )),
        ClusterIcon::Custom(path) => custom_icon_data(path)
            .map_or_else(crate::icons::kubernetes, |data| Icon::default().data(&data)),
    }
}

thread_local! {
    // Imported filenames are content hashes, so the bytes cannot change in place.
    static ICON_DATA: RefCell<BTreeMap<PathBuf, Arc<[u8]>>> = RefCell::default();
}
fn custom_icon_data(path: &Path) -> Option<Arc<[u8]>> {
    ICON_DATA.with(|cache| {
        if let Some(data) = cache.borrow().get(path) {
            return Some(data.clone());
        }
        if std::fs::metadata(path).ok()?.len() > 512 * 1024 {
            return None;
        }
        let data: Arc<[u8]> = std::fs::read(path).ok()?.into();
        if !std::str::from_utf8(&data).ok()?.contains("<svg") {
            return None;
        }
        cache.borrow_mut().insert(path.to_path_buf(), data.clone());
        Some(data)
    })
}

#[cfg(test)]
mod tests {
    use super::{
        Appearance, ClusterSettings, ContainerLayout, ContextDisplay, CustomTheme, Preferences,
        custom_icon_data, read, write,
    };
    use beacon_kube::{ClusterId, connection::Proxy};
    use gpui_kit::{component::Theme, px, rgb};
    use std::rc::Rc;
    #[test]
    fn cluster_proxy_overrides_global_and_alias_does_not_change_identity() {
        let id = ClusterId::new("original");
        let mut p = Preferences {
            proxy: Proxy::Custom("http://global:8080".into()),
            ..Default::default()
        };
        p.clusters.insert(
            id.to_string(),
            ClusterSettings {
                alias: "Production".into(),
                proxy: Some(Proxy::Direct),
                ..Default::default()
            },
        );
        assert_eq!(p.connection(&id).proxy, Proxy::Direct);
        p.clusters.get_mut(id.as_str()).unwrap().proxy = None;
        assert_eq!(p.connection(&id).proxy, p.proxy);
        assert_eq!(id.as_str(), "original");
    }
    #[test]
    fn round_trip_persists_themes_and_cluster_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Preferences::default();
        let mut t = CustomTheme::default();
        t.colors
            .insert("button.primary.foreground".into(), "#00FF00".into());
        p.themes.insert(t.name.clone(), t.clone());
        p.appearance = Appearance::Custom(t.name.clone());
        p.context_display = ContextDisplay::SourceLabels;
        p.container_layout = ContainerLayout::Grouped;
        write(dir.path(), &p).unwrap();
        let read = read(dir.path()).unwrap();
        assert_eq!(read.appearance, p.appearance);
        assert_eq!(read.context_display, ContextDisplay::SourceLabels);
        assert_eq!(read.container_layout, ContainerLayout::Grouped);
        assert_eq!(read.themes[&t.name].colors, t.colors);
        assert_eq!(
            std::fs::read_dir(dir.path().join("themes"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn resource_layouts_and_named_filters_round_trip_without_changing_old_settings() {
        use crate::table_preferences::{
            ColumnLayout, ColumnSort, FilterPreset, ResourcePreferences,
        };
        let old: Preferences = serde_json::from_str(
            r#"{"appearance":{"mode":"dark"},"clusters":{"production":{"alias":"Prod"}}}"#,
        )
        .unwrap();
        assert!(old.resources.is_empty());
        assert_eq!(old.context_display, ContextDisplay::SourceGroups);
        assert_eq!(old.container_layout, ContainerLayout::Workbench);
        let mut preferences = old;
        let saved = ResourcePreferences {
            columns: ColumnLayout {
                order: vec!["name".into(), "status".into()],
                pins: Default::default(),
                hidden: ["age".into()].into_iter().collect(),
                widths: [("name".into(), 300.)].into_iter().collect(),
                sort: Some(ColumnSort {
                    column: "status".into(),
                    descending: true,
                }),
            },
            filters: [(
                "Production".into(),
                FilterPreset {
                    namespaces: ["production".into()].into_iter().collect(),
                    labels: "app=web".into(),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        };
        preferences
            .resources
            .insert("production/pods".into(), saved.clone());
        let directory = tempfile::tempdir().unwrap();
        write(directory.path(), &preferences).unwrap();
        let restored = read(directory.path()).unwrap();
        assert_eq!(restored.resources["production/pods"], saved);
        assert_eq!(restored.appearance, Appearance::Dark);
        assert_eq!(restored.clusters["production"].alias, "Prod");
    }

    #[test]
    fn old_cluster_preferences_keep_default_yaml_folding() {
        let p: Preferences =
            serde_json::from_str(r#"{"clusters":{"old":{"alias":"Legacy"}}}"#).unwrap();
        for id in ["old", "unconfigured"] {
            let folding = p.yaml_folding(&ClusterId::new(id));
            let collapsed: Vec<_> = folding
                .fields
                .iter()
                .filter(|field| field.collapsed)
                .map(|field| field.path.as_str())
                .collect();
            assert_eq!(collapsed, ["metadata.managedFields", "status"]);
        }
    }

    #[test]
    fn yaml_folding_persists_independently_per_cluster() {
        let directory = tempfile::tempdir().unwrap();
        let mut preferences = Preferences::default();
        let mut first = ClusterSettings::default();
        first.yaml_folding.fields.clear();
        first
            .yaml_folding
            .add("spec.template.spec.containers")
            .unwrap();
        preferences.clusters.insert("first".into(), first);
        let mut second = ClusterSettings::default();
        second.yaml_folding.fields.clear();
        preferences.clusters.insert("second".into(), second);
        write(directory.path(), &preferences).unwrap();
        let loaded = read(directory.path()).unwrap();
        assert_eq!(
            loaded.yaml_folding(&ClusterId::new("first")),
            preferences.yaml_folding(&ClusterId::new("first"))
        );
        assert!(
            loaded
                .yaml_folding(&ClusterId::new("second"))
                .fields
                .is_empty()
        );
        assert_eq!(
            loaded.yaml_folding(&ClusterId::new("unknown")),
            Default::default()
        );
    }
    #[test]
    fn invalid_colors_fonts_and_missing_themes_are_rejected() {
        let mut t = CustomTheme::default();
        t.colors.insert("not_a_token".into(), "#00FF00".into());
        assert!(t.validate().is_err());
        t.colors.clear();
        t.font_size = 0.;
        assert!(t.validate().is_err());
        let p = Preferences {
            appearance: Appearance::Custom("missing".into()),
            ..Default::default()
        };
        assert!(p.validate().is_err());
    }

    #[test]
    fn custom_theme_applies_button_colors_and_fonts() {
        let base = Theme::default();
        let mut custom = CustomTheme {
            font_family: "Example font".into(),
            font_size: 18.,
            mono_font_size: 14.,
            ..Default::default()
        };
        custom
            .colors
            .insert("button.primary.foreground".into(), "#00FF00".into());
        custom.validate().unwrap();
        let mut theme = base.clone();
        theme.apply_config(&Rc::new(custom.config(&base)));
        assert_eq!(theme.button_primary_foreground, rgb(0x00ff00).into());
        assert_eq!(theme.font_family.as_ref(), "Example font");
        assert_eq!(theme.font_size, px(18.));
        assert_eq!(theme.mono_font_size, px(14.));
        assert_eq!(base.font_size, Theme::default().font_size);
    }

    #[test]
    fn invalid_preferences_are_not_modified_on_read() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let original = b"{invalid json";
        std::fs::write(&path, original).unwrap();
        assert!(read(directory.path()).is_err());
        assert_eq!(std::fs::read(path).unwrap(), original);
    }

    #[test]
    fn imported_svg_uses_cached_bytes_and_missing_files_fall_back() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("icon.svg");
        assert!(custom_icon_data(&path).is_none());
        let svg = include_bytes!("../assets/cloud.svg");
        std::fs::write(&path, svg).unwrap();
        let data = custom_icon_data(&path).unwrap();
        assert_eq!(data.as_ref(), svg);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(custom_icon_data(&path).unwrap().as_ref(), svg);
    }
}
