//! The resource table.
//!
//! One table renders any kind: it holds a [`ColumnSet`] and a
//! [`ResourceStore`], and knows nothing about Pods. What a column contains is
//! the column's problem; what this does is keep an ordered index of the store
//! and paint the rows that are on screen.
//!
//! The index is the point. The store is a map, the table needs an order, and
//! rebuilding that order is the only work here that scales with cluster size.
//! It happens once per incoming batch -- which the watch already limits to one
//! per frame -- and never per row.

use crate::data_table::{Column, ColumnSort, DataTable, TableDelegate, TableState};
use crate::selection::checkbox;
use beacon_columns::{
    Cell, CellValue, ColumnDef, ColumnSet, ColumnSource, ColumnWidth, PathKind, Timestamp, Usage,
};
use beacon_kube::labels::LabelSelector;
use beacon_kube::{
    ClusterSession, DeleteTarget, Delta, DeltaBatch, DynamicObject, Metrics, ObjectRef,
    ResourceStore, data,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Link, TestSupportExt as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use nucleo_matcher::{
    Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Write as _,
    sync::Arc,
};

use crate::actions;
use crate::cluster::ClusterView;
use crate::detail::{DetailTab, OwnerRequested};
use crate::filters::Field;
use crate::pod_tools::PodToolTab;
use crate::status;
use crate::table_preferences::{ColumnLayout, ColumnPin, ColumnSort as SavedSort, FilterPreset};
use crate::theme::{BeaconTheme as _, Tone};

/// A `Flex` column's share, converted to the starting pixel width the table
/// component wants. Columns are resizable afterwards, so this only has to be a
/// reasonable first guess at a normal window width.
const FLEX_UNIT: f32 = 140.0;
const SELECTION_COLUMN_WIDTH: f32 = 44.0;

pub(crate) fn view(table: &Entity<TableState<ResourceTable>>, cx: &App) -> AnyElement {
    if cfg!(any(target_os = "windows", target_os = "linux")) {
        with_horizontal_scrollbar(table, cx)
    } else {
        table.clone().into_any_element()
    }
}

fn with_horizontal_scrollbar(table: &Entity<TableState<ResourceTable>>, cx: &App) -> AnyElement {
    let state = table.read(cx);
    let delegate = state.delegate();
    let mut left_width = px(0.);
    let mut right_width = px(0.);
    for (index, column) in delegate.display_columns.iter().enumerate() {
        let width = state.col_width(index).unwrap_or_default();
        match delegate.column_pin(column.id(&delegate.column_ids)) {
            ColumnPin::Left => left_width += width,
            ColumnPin::Right => right_width += width,
            ColumnPin::Unpinned => {}
        }
    }
    // Share the table's handle so dragging moves the header and virtual rows
    // together. A separate footer keeps the last row clear of the thumb.
    v_flex()
        .size_full()
        .min_size_0()
        .child(
            div().flex_1().min_size_0().overflow_hidden().child(
                DataTable::new(table)
                    .bordered(false)
                    .scrollbar_visible(true, false),
            ),
        )
        .child(
            div()
                .id("resource-table-horizontal-scrollbar")
                .test_support()
                .relative()
                .flex_shrink_0()
                .w_full()
                .h(Scrollbar::width())
                .bg(cx.theme().tokens.table)
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .left(left_width)
                        .right(right_width)
                        .child(
                            Scrollbar::horizontal(&state.horizontal_scroll_handle)
                                .mode(ScrollbarMode::Always)
                                .viewport_from_layout(),
                        ),
                ),
        )
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResourceColumn {
    Selection,
    Data(usize),
    Actions,
}

impl ResourceColumn {
    fn id(self, data_ids: &[String]) -> &str {
        match self {
            Self::Selection => "select",
            Self::Data(index) => &data_ids[index],
            Self::Actions => "actions",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ColumnChoice {
    pub id: String,
    pub name: String,
    pub visible: bool,
    pub required: bool,
    pub pin: ColumnPin,
}

struct RowCache {
    object: Arc<DynamicObject>,
    pod_snapshot: Option<beacon_columns::pod::PodSnapshot>,
    containers: Option<(Arc<[beacon_columns::containers::ContainerSummary]>, String)>,
}

fn with_cache_entry<R>(
    row_cache: &RefCell<HashMap<ObjectRef, RowCache>>,
    key: &ObjectRef,
    object: &Arc<DynamicObject>,
    read: impl FnOnce(&mut RowCache) -> R,
) -> R {
    let mut cache = row_cache.borrow_mut();
    let entry = match cache.get_mut(key) {
        Some(entry) if Arc::ptr_eq(&entry.object, object) => entry,
        _ => cache
            .entry(key.clone())
            .insert_entry(RowCache {
                object: Arc::clone(object),
                pod_snapshot: None,
                containers: None,
            })
            .into_mut(),
    };
    read(entry)
}

fn cached_pod_status(
    row_cache: &RefCell<HashMap<ObjectRef, RowCache>>,
    key: &ObjectRef,
    object: &Arc<DynamicObject>,
) -> String {
    with_cache_entry(row_cache, key, object, |entry| {
        entry
            .pod_snapshot
            .get_or_insert_with(|| beacon_columns::pod::snapshot(&object.metadata, &object.data))
            .status
            .clone()
    })
}

fn is_pod_column_set(columns: &ColumnSet) -> bool {
    columns
        .columns
        .iter()
        .any(|column| matches!(column.source, ColumnSource::Containers))
}

pub struct ResourceTable {
    context_view: Option<WeakEntity<ClusterView>>,
    selection_column: bool,
    columns: ColumnSet,
    is_pod_table: bool,
    column_ids: Vec<String>,
    display_columns: Vec<ResourceColumn>,
    layout: ColumnLayout,
    store: ResourceStore,
    row_cache: RefCell<HashMap<ObjectRef, RowCache>>,
    pod_owners: crate::owners::ResolvedOwners,
    owner_retry_after: HashMap<crate::owners::ReplicaSetOwner, std::time::Instant>,
    owner_session: Option<Arc<ClusterSession>>,
    owner_lookup: Option<Task<()>>,
    /// The store in display order. Rebuilt whenever the store or the sort
    /// changes; everything else reads it.
    rows: Vec<ObjectRef>,
    /// Checked rows and the exact UIDs they referred to when checked.
    checked: BTreeMap<ObjectRef, String>,
    sort: Sort,
    /// What the search box contains. Empty means everything.
    filter: String,
    /// Exact facets combine with each other and the fuzzy name search.
    field_filters: BTreeMap<Field, String>,
    label_filter: String,
    label_selector: LabelSelector,
    /// Reused across keystrokes: it owns scratch buffers, and allocating one
    /// per rebuild would be the expensive part of filtering.
    matcher: Matcher,
    /// What "now" means for the whole frame, so that every Age in a render
    /// agrees and so that tests can pin it.
    now: Timestamp,
    /// Whether any namespace scope is still listing. Rows received so far
    /// remain visible while the toolbar reports loading progress.
    ///
    /// An empty table and a table that has not been filled yet look identical,
    /// and the difference matters: one means "this kind has nothing in it" and
    /// the other means "wait".
    loading: bool,
    loading_scopes: BTreeSet<Option<String>>,
    /// CPU and memory, refreshed on its own timer. Empty on a cluster with no
    /// metrics-server, which the columns render as `<none>`.
    metrics: Metrics,
}

/// How the rows are ordered.
#[derive(Clone)]
enum Sort {
    /// Namespace, then name -- what `kubectl get -A` prints, and the order
    /// somebody scanning for a name expects.
    Natural,
    ByColumn {
        index: usize,
        descending: bool,
    },
}

#[derive(Clone)]
pub(crate) struct ViewFilters {
    sort: Sort,
    filter: String,
    fields: BTreeMap<Field, String>,
    labels: LabelSelector,
    layout: ColumnLayout,
}

pub(crate) struct TableLayoutChanged(pub ColumnLayout);
impl EventEmitter<TableLayoutChanged> for TableState<ResourceTable> {}
impl EventEmitter<OwnerRequested> for TableState<ResourceTable> {}

fn column_ids(columns: &ColumnSet) -> Vec<String> {
    let mut occurrences = BTreeMap::<String, usize>::new();
    columns
        .columns
        .iter()
        .map(|column| {
            let key = format!("{}:{:?}", column.header, column.source);
            let occurrence = occurrences.entry(key.clone()).or_default();
            let id = format!("{key}:{occurrence}");
            *occurrence += 1;
            id
        })
        .collect()
}

impl ResourceTable {
    pub(crate) fn view_filters(&self) -> ViewFilters {
        ViewFilters {
            sort: self.sort.clone(),
            filter: self.filter.clone(),
            fields: self.field_filters.clone(),
            labels: self.label_selector.clone(),
            layout: self.layout_snapshot(),
        }
    }

    pub(crate) fn restore_filters(&mut self, filters: ViewFilters) {
        self.sort = filters.sort;
        self.filter = filters.filter;
        self.field_filters = filters.fields;
        self.label_selector = filters.labels;
        self.label_filter = self.label_selector.to_string();
        self.apply_layout(filters.layout);
        self.reindex();
    }
    pub fn new(columns: ColumnSet) -> Self {
        let is_pod_table = is_pod_column_set(&columns);
        let column_ids = column_ids(&columns);
        let display_columns = std::iter::once(ResourceColumn::Selection)
            .chain((0..columns.len()).map(ResourceColumn::Data))
            .collect();
        Self {
            context_view: None,
            selection_column: true,
            columns,
            is_pod_table,
            column_ids,
            display_columns,
            layout: ColumnLayout::default(),
            store: ResourceStore::new(),
            row_cache: RefCell::new(HashMap::new()),
            pod_owners: Default::default(),
            owner_retry_after: HashMap::new(),
            owner_session: None,
            owner_lookup: None,
            rows: Vec::new(),
            checked: BTreeMap::new(),
            sort: Sort::Natural,
            filter: String::new(),
            field_filters: BTreeMap::new(),
            label_filter: String::new(),
            label_selector: LabelSelector::default(),
            matcher: crate::catalog::matcher(),
            now: Timestamp::now(),
            metrics: Metrics::default(),
            loading: false,
            loading_scopes: BTreeSet::new(),
        }
    }

    fn ordered_column_ids(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut order: Vec<_> = self
            .layout
            .order
            .iter()
            .filter(|id| seen.insert(id.as_str()))
            .cloned()
            .collect();
        for (index, id) in self.column_ids.iter().enumerate() {
            if order.contains(id) {
                continue;
            }
            // New columns follow their default predecessor while existing
            // custom order and IDs for temporarily absent columns survive.
            let position = self.column_ids[..index]
                .iter()
                .rev()
                .find_map(|previous| order.iter().position(|id| id == previous))
                .map_or(0, |position| position + 1);
            order.insert(position, id.clone());
        }
        if self.selection_column && !order.iter().any(|id| id == "select") {
            order.insert(0, "select".into());
        }
        if self.context_view.is_some() && !order.iter().any(|id| id == "actions") {
            order.push("actions".into());
        }
        order
    }

    fn column_for_id(&self, id: &str) -> Option<ResourceColumn> {
        match id {
            "select" if self.selection_column => Some(ResourceColumn::Selection),
            "actions" if self.context_view.is_some() => Some(ResourceColumn::Actions),
            _ => self
                .column_ids
                .iter()
                .position(|key| key == id)
                .map(ResourceColumn::Data),
        }
    }

    pub(crate) fn column_pin(&self, id: &str) -> ColumnPin {
        self.layout.pins.get(id).copied().unwrap_or(match id {
            "select" => ColumnPin::Left,
            "actions" => ColumnPin::Right,
            _ => ColumnPin::Unpinned,
        })
    }

    fn ordered_columns(&self) -> Vec<ResourceColumn> {
        let mut columns: Vec<_> = self
            .ordered_column_ids()
            .iter()
            .filter_map(|id| self.column_for_id(id))
            .collect();
        columns.sort_by_key(|col| self.column_pin(col.id(&self.column_ids)));
        columns
    }

    fn required_column(&self, column: ResourceColumn) -> bool {
        matches!(column, ResourceColumn::Data(i) if matches!(self.columns.columns[i].source, ColumnSource::Name))
    }

    fn rebuild_display_columns(&mut self) {
        self.display_columns = self
            .ordered_columns()
            .into_iter()
            .filter(|col| {
                self.required_column(*col) || !self.layout.hidden.contains(col.id(&self.column_ids))
            })
            .collect();
        self.sort = self
            .layout
            .sort
            .as_ref()
            .and_then(|sort| {
                self.column_ids
                    .iter()
                    .position(|id| id == &sort.column)
                    .map(|index| Sort::ByColumn {
                        index,
                        descending: sort.descending,
                    })
            })
            .unwrap_or(Sort::Natural);
    }

    pub(crate) fn apply_layout(&mut self, layout: ColumnLayout) {
        self.layout = layout;
        self.rebuild_display_columns();
        self.reindex();
    }

    pub(crate) fn layout_snapshot(&self) -> ColumnLayout {
        let mut layout = self.layout.clone();
        layout.order = self.ordered_column_ids();
        layout.sort = match self.sort {
            Sort::Natural => None,
            Sort::ByColumn { index, descending } => {
                self.column_ids.get(index).map(|column| SavedSort {
                    column: column.clone(),
                    descending,
                })
            }
        };
        layout
    }

    pub(crate) fn column_choices(&self) -> Vec<ColumnChoice> {
        self.ordered_columns()
            .into_iter()
            .map(|col| {
                let name = match col {
                    ResourceColumn::Selection => "Select rows",
                    ResourceColumn::Data(i) => &self.columns.columns[i].header,
                    ResourceColumn::Actions => "Actions",
                };
                let id = col.id(&self.column_ids);
                ColumnChoice {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    visible: self.display_columns.contains(&col),
                    required: self.required_column(col),
                    pin: self.column_pin(id),
                }
            })
            .collect()
    }

    pub(crate) fn set_column_pin(&mut self, id: &str, pin: ColumnPin) {
        if self.column_for_id(id).is_some() {
            self.layout = self.layout_snapshot();
            self.layout.pins.insert(id.to_owned(), pin);
            self.rebuild_display_columns();
        }
    }

    pub(crate) fn toggle_column(&mut self, id: &str) {
        let Some(column) = self.column_for_id(id) else {
            return;
        };
        if self.required_column(column) {
            return;
        }
        self.layout = self.layout_snapshot();
        if !self.layout.hidden.remove(id) {
            self.layout.hidden.insert(id.to_owned());
        }
        self.rebuild_display_columns();
    }

    pub(crate) fn update_widths(&mut self, widths: &[Pixels]) {
        for (col, width) in self.display_columns.iter().zip(widths) {
            if let ResourceColumn::Data(index) = col {
                self.layout.widths.insert(
                    self.column_ids[*index].clone(),
                    f32::from(*width).clamp(56., 4000.),
                );
            }
        }
    }

    pub(crate) fn filter_preset(&self, namespaces: BTreeSet<String>) -> FilterPreset {
        FilterPreset {
            namespaces,
            search: self.filter.clone(),
            labels: self.label_filter.clone(),
            fields: self.field_filters.clone(),
            sort: self.layout_snapshot().sort,
        }
    }

    pub(crate) fn apply_preset(&mut self, preset: &FilterPreset) -> Result<(), String> {
        let labels = LabelSelector::parse(&preset.labels).map_err(|error| error.to_string())?;
        self.filter = preset.search.clone();
        self.field_filters = preset.fields.clone();
        self.label_selector = labels;
        self.label_filter = preset.labels.clone();
        self.checked.clear();
        self.layout.sort = preset.sort.clone();
        self.rebuild_display_columns();
        self.reindex();
        Ok(())
    }

    fn is_action_column(&self, column: usize) -> bool {
        self.display_columns.get(column) == Some(&ResourceColumn::Actions)
    }

    fn is_selection_column(&self, column: usize) -> bool {
        self.display_columns.get(column) == Some(&ResourceColumn::Selection)
    }

    fn row_menu(&self, target: ObjectRef, menu: PopupMenu, cx: &App) -> PopupMenu {
        self.resource_menu(target, cx).popup(menu)
    }

    pub(crate) fn resource_menu(
        &self,
        target: ObjectRef,
        cx: &App,
    ) -> crate::resource_menu::ResourceMenu {
        let mut menu = crate::resource_menu::ResourceMenu::default();
        let Some(view) = self.context_view.clone() else {
            return menu;
        };
        let Some(cluster) = view.upgrade() else {
            return menu;
        };
        let Some((kind, rules)) = cluster.read(cx).menu_context() else {
            return menu;
        };
        let Some(object) = self.object(&target) else {
            return menu;
        };
        let replicas = object
            .data
            .get("spec")
            .and_then(|spec| spec.get("replicas"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(1) as i32;
        let group = kind.resource.group.as_str();
        let name = kind.resource.kind.as_str();
        let is_pod = group.is_empty() && name == "Pod";
        let favorite =
            crate::global_search::Favorite::new(cluster.read(cx).session().id(), &kind, &target);
        let saved = crate::settings::store(cx)
            .read(cx)
            .preferences
            .favorites
            .resources
            .contains(&favorite);
        let favorite_view = view.clone();
        let permission_view = view.clone();
        let permission_target = target.clone();

        menu = menu
            .label(format!("{name} · {}", target.name))
            .popup_only_item(detail_item(
                "Open details",
                &view,
                &target,
                DetailTab::Overview,
            ));
        menu = menu.item(
            PopupMenuItem::new(crate::i18n::text(if saved {
                "Remove favorite"
            } else {
                "Add to favorites"
            }))
            .icon(IconName::Bookmark)
            .on_click(move |_, _, cx| {
                let _ =
                    favorite_view.update(cx, |view, cx| view.toggle_favorite(favorite.clone(), cx));
            }),
        );
        menu = menu.item(
            PopupMenuItem::new(crate::i18n::text("Permissions…"))
                .icon(IconName::ShieldCheck)
                .on_click(move |_, _, cx| {
                    let _ = permission_view.update(cx, |view, cx| {
                        view.show_permissions(permission_target.clone(), None, cx)
                    });
                }),
        );

        if data::is_keyed(group, name) {
            menu = menu.item(detail_item(
                "View data",
                &view,
                &target,
                DetailTab::Overview,
            ));
            menu = menu.item(detail_item("View usage", &view, &target, DetailTab::UsedBy));
        }
        if beacon_kube::config_refs::supported(group, name) {
            menu = menu.popup_only_item(detail_item(
                "View configuration",
                &view,
                &target,
                DetailTab::Configuration,
            ));
        }
        if is_pod {
            let debug_view = view.clone();
            let debug_target = target.clone();
            let may_debug = rules
                .as_deref()
                .is_none_or(|rules| rules.allows("patch", "", "pods/ephemeralcontainers"))
                && actions::may_exec(rules.as_deref());
            menu = menu.item(
                PopupMenuItem::new(crate::i18n::text("Debug container…"))
                    .icon(IconName::Box)
                    .disabled(!may_debug)
                    .on_click(move |_, window, cx| {
                        let _ = debug_view
                            .update(cx, |view, cx| view.debug_for(&debug_target, window, cx));
                    }),
            );
            menu = menu.item(pod_tools_item(
                "View logs",
                &view,
                &target,
                PodToolTab::Logs,
            ));
            let may_exec = actions::may_exec(rules.as_deref());
            menu = menu
                .item(
                    pod_tools_item("Run command", &view, &target, PodToolTab::Exec)
                        .disabled(!may_exec),
                )
                .item(
                    pod_tools_item("Open shell", &view, &target, PodToolTab::Shell)
                        .disabled(!may_exec),
                );

            let files_view = view.clone();
            let files_target = target.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::i18n::text("Files…"))
                    .icon(IconName::FolderOpen)
                    .disabled(!may_exec)
                    .on_click(move |_, _, cx| {
                        let _ =
                            files_view.update(cx, |view, cx| view.open_files(&files_target, cx));
                    }),
            );
        }
        if beacon_kube::forward::TargetKind::from_resource(group, name).is_some()
            && target.namespace.is_some()
        {
            let ports = crate::forward_dialog::ports(name, &object.data);
            let mut choices: Vec<_> = ports
                .into_iter()
                .map(|port| {
                    (
                        crate::i18n::message(
                            "messages.forward_port_port_prompt",
                            &[("port", (port).to_string())],
                        )
                        .to_string(),
                        port,
                    )
                })
                .collect();
            choices.push(("Port forward…".into(), 0));
            for (label, port) in choices {
                let forward_view = view.clone();
                let forward_target = target.clone();
                menu = menu.grouped_item(
                    PopupMenuItem::new(crate::i18n::text(label))
                        .icon(IconName::RadioTower)
                        .on_click(move |_, window, cx| {
                            let _ = forward_view.update(cx, |cluster, cx| {
                                cluster.start_forward_for(forward_target.clone(), port, window, cx)
                            });
                        }),
                    crate::resource_menu::HeaderGroup::PortForward,
                );
            }
        }
        menu = menu.item(detail_item("View YAML", &view, &target, DetailTab::Yaml));
        if crate::network::supported(group, name) {
            menu = menu.item(detail_item(
                "Network paths",
                &view,
                &target,
                DetailTab::Network,
            ));
        }
        if group == "apps" && name == "Deployment" {
            menu = menu.item(detail_item(
                "Deployment history",
                &view,
                &target,
                DetailTab::History,
            ));
        }
        if (group == "apps"
            && matches!(
                name,
                "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet"
            ))
            || (group == "batch" && name == "Job")
        {
            let logs_view = view.clone();
            let logs_target = target.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::i18n::text("View aggregated logs"))
                    .icon(IconName::List)
                    .on_click(move |_, window, cx| {
                        let _ = logs_view
                            .update(cx, |view, cx| view.aggregate_for(&logs_target, window, cx));
                    }),
            );
        }

        let transfer_view = view.clone();
        let transfer_target = target.clone();
        menu = menu.item(
            PopupMenuItem::new(crate::i18n::text("Copy or move resource…"))
                .icon(IconName::ArrowRightLeft)
                .on_click(move |_, window, cx| {
                    let _ = transfer_view.update(cx, |view, cx| {
                        view.transfer_resources(Some(&transfer_target), window, cx)
                    });
                }),
        );
        let compare_view = view.clone();
        let compare_target = target.clone();
        menu = menu.item(
            PopupMenuItem::new(crate::i18n::text(
                if self.selected_count() == 2 && self.checked.contains_key(&target) {
                    "Compare selected resources"
                } else {
                    "Compare resource…"
                },
            ))
            .icon(IconName::GitCompareArrows)
            .on_click(move |_, window, cx| {
                let _ = compare_view
                    .update(cx, |view, cx| view.compare_for(&compare_target, window, cx));
            }),
        );
        let choices = actions::available_for_object(&kind, rules.as_deref(), replicas, object);
        if !choices.is_empty() {
            menu = menu.separator();
        }
        for choice in choices {
            let action_view = view.clone();
            let action_target = target.clone();
            let operation = choice.operation;
            let presentation = operation.clone();
            menu = menu.operation(
                PopupMenuItem::new(crate::i18n::text(choice.label))
                    .disabled(!choice.allowed)
                    .on_click(move |_, window, cx| {
                        let _ = action_view.update(cx, |cluster, cx| {
                            cluster.start_for(action_target.clone(), operation.clone(), window, cx);
                        });
                    }),
                &presentation,
            );
        }

        let copy_name = target.name.clone();
        menu = menu.separator().grouped_item(
            PopupMenuItem::new(crate::i18n::text("Copy name"))
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_name.clone()));
                }),
            crate::resource_menu::HeaderGroup::Copy,
        );
        if let Some(row) = self.rows.iter().position(|key| key == &target)
            && let Some(index) = self
                .columns
                .columns
                .iter()
                .position(|column| column.header == "Status")
            && let Some((_, value)) = self.cell(row, index)
            && !value.is_missing()
        {
            menu = menu.grouped_item(
                crate::copyable_text::copy_item("Copy status", value.display().to_string())
                    .icon(IconName::Copy),
                crate::resource_menu::HeaderGroup::Copy,
            );
        }
        if is_pod {
            menu = menu.grouped_item(
                crate::copyable_text::copy_item(
                    "Copy container states",
                    beacon_columns::containers::description(&object.data),
                )
                .icon(IconName::Copy),
                crate::resource_menu::HeaderGroup::Copy,
            );
        }
        menu
    }

    fn data_column(&self, index: usize) -> Option<usize> {
        match self.display_columns.get(index)? {
            ResourceColumn::Data(i) => Some(*i),
            _ => None,
        }
    }

    fn display_cell_text(&self, row: usize, column: usize) -> String {
        self.data_column(column)
            .and_then(|column| self.cell(row, column))
            .map(|(_, value)| value.display().to_string())
            .unwrap_or_default()
    }

    fn reorder_column(&mut self, from: usize, to: usize) {
        let (Some(from), Some(to)) = (self.display_columns.get(from), self.display_columns.get(to))
        else {
            return;
        };
        let id = from.id(&self.column_ids).to_owned();
        let destination = to.id(&self.column_ids).to_owned();
        self.reorder_column_by_id(&id, &destination);
    }

    /// Stable IDs let the column picker reorder hidden columns and search
    /// results using the same layout as header dragging.
    pub(crate) fn reorder_column_by_id(&mut self, id: &str, destination: &str) {
        if id == destination
            || self.column_for_id(id).is_none()
            || self.column_for_id(destination).is_none()
            || self.column_pin(id) != self.column_pin(destination)
        {
            return;
        }
        let mut layout = self.layout_snapshot();
        let from = layout.order.iter().position(|column| column == id).unwrap();
        let to = layout
            .order
            .iter()
            .position(|column| column == destination)
            .unwrap();
        let column = layout.order.remove(from);
        layout.order.insert(to, column);
        self.layout = layout;
        self.rebuild_display_columns();
    }

    /// Related-resource lists use row navigation without batch selection.
    pub(crate) fn without_selection(mut self) -> Self {
        self.selection_column = false;
        self.rebuild_display_columns();
        self
    }

    /// The containing cluster handles actions on the row under the pointer.
    pub fn set_context_view(&mut self, view: WeakEntity<ClusterView>) {
        self.context_view = Some(view);
        self.rebuild_display_columns();
    }

    /// Whether the current list still has pending pages or namespace scopes.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Stops the loading state for an explicit snapshot or failed operation.
    pub fn finish_loading(&mut self) -> bool {
        self.loading_scopes.clear();
        std::mem::replace(&mut self.loading, false)
    }

    /// Clears retained objects when leaving the object-table mode.
    pub(crate) fn clear_objects(&mut self) {
        self.store = ResourceStore::new();
        self.row_cache.borrow_mut().clear();
        self.pod_owners.clear();
        self.owner_retry_after.clear();
        self.owner_lookup = None;
        self.rows.clear();
        self.checked.clear();
        self.loading = false;
        self.loading_scopes.clear();
    }

    pub(crate) fn expect_scopes(&mut self, scopes: &[Option<String>]) {
        self.loading_scopes = scopes.iter().cloned().collect();
        self.loading = !self.loading_scopes.is_empty();
    }

    /// Replaces the usage figures. Returns whether anything changed, so a
    /// cluster without metrics-server costs one comparison and no renders.
    pub fn set_metrics(&mut self, metrics: Metrics) -> bool {
        if metrics.is_empty() && self.metrics.is_empty() {
            return false;
        }
        self.metrics = metrics;
        true
    }

    /// What one object is using, in the shape a column reads.
    fn usage(&self, key: &ObjectRef) -> Option<Usage> {
        self.metrics
            .get(key.namespace.as_deref(), &key.name)
            .map(|usage| Usage {
                cpu_millis: usage.cpu_millis,
                memory_bytes: usage.memory_bytes,
            })
    }

    /// Applies one coalesced batch from a watch.
    pub fn apply(&mut self, batch: DeltaBatch) {
        self.apply_from(None, batch);
    }

    /// Applies a batch that came from the watch on one namespace.
    ///
    /// `Delta::Reset` means "replace everything", which is exactly right when
    /// one watch owns the table and exactly wrong when several do: the second
    /// namespace to finish listing would wipe the first. So a Reset is
    /// narrowed to the namespace it came from -- remove what the table holds
    /// for that namespace, then add the snapshot -- and the other namespaces
    /// are left alone.
    pub fn apply_from(&mut self, namespace: Option<&str>, batch: DeltaBatch) {
        let scope = namespace.map(str::to_owned);
        for delta in &batch {
            match delta {
                Delta::Loading(true) => {
                    self.loading_scopes.insert(scope.clone());
                }
                Delta::Loading(false) | Delta::Reset(_) | Delta::Error(_) => {
                    self.loading_scopes.remove(&scope);
                }
                _ => {}
            }
        }
        self.loading = !self.loading_scopes.is_empty();
        let Some(namespace) = namespace else {
            // A cluster-wide watch is the only one feeding the table, so
            // Reset can keep meaning what it says.
            if self.store.apply_batch(batch) {
                self.prune_row_cache();
                self.reindex();
            }
            return;
        };

        let mut expanded = Vec::with_capacity(batch.len());
        for delta in batch {
            match delta {
                Delta::Reset(objects) => {
                    let stale: Vec<ObjectRef> = self
                        .store
                        .iter()
                        .filter(|(key, _)| key.namespace.as_deref() == Some(namespace))
                        .map(|(key, _)| key.clone())
                        .collect();
                    expanded.extend(stale.into_iter().map(Delta::Remove));
                    expanded.extend(objects.into_iter().map(Delta::Upsert));
                }
                delta => expanded.push(delta),
            }
        }

        if self.store.apply_batch(expanded) {
            self.prune_row_cache();
            self.reindex();
        }
    }

    /// Narrows the table to the rows matching a query.
    ///
    /// Fuzzy, against `namespace/name`: typing part of a namespace narrows to
    /// it, and typing part of a name finds it without knowing where it lives.
    /// Returns whether anything changed, so that a repeated keystroke that
    /// resolves to the same query costs nothing.
    pub fn set_filter(&mut self, query: &str) -> bool {
        if self.filter == query {
            return false;
        }
        self.filter = query.to_string();
        self.reindex();
        true
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub(crate) fn label_filter(&self) -> &str {
        &self.label_filter
    }

    pub(crate) fn label_selector(&self) -> &LabelSelector {
        &self.label_selector
    }

    /// Parse first: invalid drafts must never broaden the visible selection.
    pub(crate) fn set_label_filter(&mut self, query: &str) -> Result<bool, String> {
        let selector = LabelSelector::parse(query)?;
        let query = selector.to_string();
        if self.label_filter == query {
            return Ok(false);
        }
        self.label_filter = query;
        self.label_selector = selector;
        self.reindex();
        Ok(true)
    }

    /// Suggestions include labels on rows hidden by any active filter.
    pub(crate) fn label_values(&self) -> Vec<(String, String)> {
        self.store
            .iter()
            .flat_map(|(_, object)| {
                object
                    .metadata
                    .labels
                    .iter()
                    .flat_map(|labels| labels.iter())
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    pub(crate) fn filter_values(&self, field: Field) -> Vec<String> {
        if field == Field::PodStatus {
            return self
                .store
                .iter()
                .map(|(key, object)| self.pod_status(key, object))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
        }
        self.store
            .iter()
            .flat_map(|(_, object)| field.values(object, self.now))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn field_filter(&self, field: Field) -> Option<&str> {
        self.field_filters.get(&field).map(String::as_str)
    }

    pub(crate) fn set_field_filter(&mut self, field: Field, selected: Option<String>) -> bool {
        if self.field_filters.get(&field) == selected.as_ref() {
            return false;
        }
        if let Some(value) = selected {
            self.field_filters.insert(field, value);
        } else {
            self.field_filters.remove(&field);
        }
        self.reindex();
        true
    }

    pub(crate) fn clear_field_filters(&mut self) -> bool {
        if self.field_filters.is_empty() {
            return false;
        }
        self.field_filters.clear();
        self.reindex();
        true
    }

    /// How many objects the watch holds, before filtering. The table shows
    /// `len()`; this is what it is a fraction of.
    pub fn total(&self) -> usize {
        self.store.len()
    }

    /// The object a row is showing.
    pub fn key_at(&self, row: usize) -> Option<&ObjectRef> {
        self.rows.get(row)
    }

    pub fn selected_targets(&self) -> Vec<DeleteTarget> {
        self.checked
            .iter()
            .map(|(reference, uid)| DeleteTarget {
                reference: reference.clone(),
                uid: uid.clone(),
            })
            .collect()
    }

    pub fn selected_count(&self) -> usize {
        self.checked.len()
    }

    pub fn all_visible_selected(&self) -> bool {
        !self.rows.is_empty() && self.rows.iter().all(|key| self.checked.contains_key(key))
    }

    pub fn toggle_selected(&mut self, key: &ObjectRef) {
        if self.checked.remove(key).is_some() {
            return;
        }
        if let Some(uid) = self
            .store
            .get(key)
            .and_then(|object| object.metadata.uid.clone())
        {
            self.checked.insert(key.clone(), uid);
        }
    }

    pub fn toggle_all_visible(&mut self) {
        if self.all_visible_selected() {
            self.checked.clear();
            return;
        }
        for key in &self.rows {
            if let Some(uid) = self
                .store
                .get(key)
                .and_then(|object| object.metadata.uid.clone())
            {
                self.checked.insert(key.clone(), uid);
            }
        }
    }

    pub fn clear_selected(&mut self) {
        self.checked.clear();
    }

    pub fn remove_selected(&mut self, targets: &[DeleteTarget]) {
        for target in targets {
            if self.checked.get(&target.reference) == Some(&target.uid) {
                self.checked.remove(&target.reference);
            }
        }
    }

    /// Where a key sits in the current order, if it is on screen at all.
    ///
    /// `None` for an object the filter is hiding, which is why the palette
    /// clears the filter before revealing a row.
    pub fn row_of(&self, key: &ObjectRef) -> Option<usize> {
        self.rows.iter().position(|candidate| candidate == key)
    }

    pub fn object(&self, key: &ObjectRef) -> Option<&Arc<DynamicObject>> {
        self.store.get(key)
    }

    /// Every object the watch holds, unfiltered -- what the palette searches.
    pub fn keys(&self) -> Vec<ObjectRef> {
        let mut keys: Vec<ObjectRef> = self.store.iter().map(|(key, _)| key.clone()).collect();
        keys.sort();
        keys
    }

    /// Re-reads the clock. Ages are relative, so a table nobody is changing
    /// still has to be repainted for them to advance.
    pub fn tick(&mut self) {
        self.now = Timestamp::now();
    }

    /// Points the table at a different list: new columns, nothing in the
    /// store, and back to the natural order.
    ///
    /// Keeping the old rows visible while the new watch lists would show one
    /// namespace's pods under another namespace's heading.
    pub fn reset(&mut self, columns: ColumnSet) {
        self.is_pod_table = is_pod_column_set(&columns);
        self.column_ids = column_ids(&columns);
        self.layout = Default::default();
        self.columns = columns;
        self.rebuild_display_columns();
        self.store = ResourceStore::new();
        self.row_cache.borrow_mut().clear();
        self.pod_owners.clear();
        self.owner_retry_after.clear();
        self.owner_lookup = None;
        self.rows.clear();
        self.checked.clear();
        self.sort = Sort::Natural;
        // Every reset is followed by a new subscription, so from here until
        // that watch says something the table is waiting rather than empty.
        self.loading = true;
        self.loading_scopes = BTreeSet::from([None]);
    }

    /// Swaps the columns without disturbing the rows.
    ///
    /// A kind's own printer columns arrive from the cluster a moment after its
    /// list does. Re-listing to show them would throw away rows that are
    /// already on screen and correct.
    pub fn set_columns(&mut self, columns: ColumnSet) {
        self.layout = self.layout_snapshot();
        self.is_pod_table = is_pod_column_set(&columns);
        self.column_ids = column_ids(&columns);
        self.columns = columns;
        self.rebuild_display_columns();
        self.reindex();
    }

    /// How many rows are on screen, after filtering.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Reorders by a column, or back to the natural order with
    /// [`ColumnSort::Default`].
    pub fn sort_by(&mut self, index: usize, sort: ColumnSort) {
        self.sort = match sort {
            ColumnSort::Ascending => Sort::ByColumn {
                index,
                descending: false,
            },
            ColumnSort::Descending => Sort::ByColumn {
                index,
                descending: true,
            },
            ColumnSort::Default => Sort::Natural,
        };
        self.reindex();
    }

    /// Rebuilds the display order.
    ///
    /// Sorting by a column means resolving that column for every object, which
    /// for a computed column is real work. It is bounded to once per batch, and
    /// the default order costs nothing because it sorts the keys themselves.
    fn reindex(&mut self) {
        let mut ranked = self.matching();
        let by_score = !self.filter.is_empty() && matches!(self.sort, Sort::Natural);

        if by_score {
            // With a fuzzy filter and no column chosen, the best match belongs
            // at the top -- that is what the filter is for.
            ranked.sort_by(|(left_score, left), (right_score, right)| {
                right_score.cmp(left_score).then_with(|| left.cmp(right))
            });
            self.rows = ranked.into_iter().map(|(_, key)| key).collect();
            self.prune_selection();
            return;
        }

        let mut rows: Vec<ObjectRef> = ranked.into_iter().map(|(_, key)| key).collect();

        match self.sort {
            Sort::Natural => rows.sort(),
            Sort::ByColumn { index, descending } => {
                let Some(column) = self.columns.columns.get(index) else {
                    rows.sort();
                    self.rows = rows;
                    self.prune_selection();
                    return;
                };

                let mut keyed: Vec<(SortKey, ObjectRef)> = rows
                    .into_iter()
                    .map(|key| (self.sort_key(column, &key), key))
                    .collect();

                // Ties broken by the natural order, so that a sort on a column
                // where many rows are equal -- every pod Running -- still
                // produces a stable, readable list rather than hash order.
                keyed.sort_by(|(left_key, left), (right_key, right)| {
                    left_key.cmp(right_key).then_with(|| left.cmp(right))
                });
                if descending {
                    keyed.reverse();
                }

                rows = keyed.into_iter().map(|(_, key)| key).collect();
            }
        }

        self.rows = rows;
        self.prune_selection();
    }

    fn prune_selection(&mut self) {
        if self.checked.is_empty() {
            return;
        }
        let visible: BTreeSet<_> = self.rows.iter().collect();
        self.checked.retain(|key, uid| {
            visible.contains(key)
                && self
                    .store
                    .get(key)
                    .and_then(|object| object.metadata.uid.as_ref())
                    == Some(uid)
        });
    }

    fn prune_row_cache(&self) {
        let mut cache = self.row_cache.borrow_mut();
        cache.retain(|key, entry| {
            self.store
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(&entry.object, current))
        });
    }

    fn with_row_cache<R>(
        &self,
        key: &ObjectRef,
        object: &Arc<DynamicObject>,
        read: impl FnOnce(&mut RowCache) -> R,
    ) -> R {
        with_cache_entry(&self.row_cache, key, object, read)
    }

    fn pod_status(&self, key: &ObjectRef, object: &Arc<DynamicObject>) -> String {
        cached_pod_status(&self.row_cache, key, object)
    }

    fn pod_cell(
        &self,
        header: &str,
        key: &ObjectRef,
        object: &Arc<DynamicObject>,
    ) -> Option<CellValue> {
        if !matches!(header, "Ready" | "Status" | "Restarts") {
            return None;
        }
        let now = self.now;
        Some(self.with_row_cache(key, object, |entry| {
            let snap = entry.pod_snapshot.get_or_insert_with(|| {
                beacon_columns::pod::snapshot(&object.metadata, &object.data)
            });
            match header {
                "Ready" => CellValue::text(snap.ready.clone()),
                "Status" => CellValue::text(snap.status.clone()),
                "Restarts" => CellValue::text(snap.restarts_text(now)),
                _ => unreachable!(),
            }
        }))
    }

    fn containers_summary(
        &self,
        key: &ObjectRef,
        object: &Arc<DynamicObject>,
    ) -> (Arc<[beacon_columns::containers::ContainerSummary]>, String) {
        self.with_row_cache(key, object, |entry| {
            let (containers, summary) = entry.containers.get_or_insert_with(|| {
                let summarized = beacon_columns::containers::summarize(&object.data);
                let description = beacon_columns::containers::describe(&summarized);
                (summarized.into(), description)
            });
            (Arc::clone(containers), summary.clone())
        })
    }

    /// The keys that survive the filter, each with its match score.
    ///
    /// An empty filter scores everything zero, which costs one pass and keeps
    /// the two paths through `reindex` identical in shape.
    fn matching(&mut self) -> Vec<(u32, ObjectRef)> {
        let filters = &self.field_filters;
        let labels = &self.label_selector;
        let row_cache = &self.row_cache;
        let now = self.now;
        let accepts = |key: &ObjectRef, object: &Arc<DynamicObject>| {
            labels.matches(object.metadata.labels.as_ref())
                && filters.iter().all(|(field, value)| {
                    if *field == Field::PodStatus {
                        cached_pod_status(row_cache, key, object) == *value
                    } else {
                        field.values(object, now).contains(value)
                    }
                })
        };
        if self.filter.is_empty() {
            return self
                .store
                .iter()
                .filter(|(key, object)| accepts(key, object))
                .map(|(key, _)| (0, key.clone()))
                .collect();
        }

        let pattern = Pattern::parse(&self.filter, CaseMatching::Smart, Normalization::Smart);
        let mut buffer = Vec::new();
        let mut haystack = String::new();
        let mut matched = Vec::new();

        for (key, object) in self.store.iter() {
            if !accepts(key, object) {
                continue;
            }
            haystack.clear();
            let _ = write!(&mut haystack, "{key}");
            if let Some(score) =
                pattern.score(Utf32Str::new(&haystack, &mut buffer), &mut self.matcher)
            {
                matched.push((score, key.clone()));
            }
        }
        matched
    }

    fn sort_key(&self, column: &ColumnDef, key: &ObjectRef) -> SortKey {
        let Some(object) = self.store.get(key) else {
            return SortKey::Missing;
        };

        // Age sorts by the timestamp behind it. Sorting "3d" against "38d" as
        // text puts them next to each other and in the wrong order.
        if matches!(column.source, ColumnSource::Age) {
            return match &object.metadata.creation_timestamp {
                Some(created) => SortKey::Number(i128::from(created.0.as_second()) * SORT_SCALE),
                None => SortKey::Missing,
            };
        }

        // Metrics columns have exact numeric measurements available directly,
        // avoiding rounding ties between formatted strings such as `1.4Gi`.
        if column.header == "Memory"
            && matches!(column.source, ColumnSource::Computed(_))
            && let Some(usage) = self.usage(key)
        {
            return SortKey::Number(i128::from(usage.memory_bytes) * SORT_SCALE);
        }
        if column.header == "CPU"
            && matches!(column.source, ColumnSource::Computed(_))
            && let Some(usage) = self.usage(key)
        {
            return SortKey::Number(i128::from(usage.cpu_millis) * SORT_SCALE);
        }

        // Absolute execution times and CRD date columns sort by the underlying
        // instant rather than formatted text or truncated duration units.
        if matches!(
            &column.source,
            ColumnSource::JsonPath {
                kind: PathKind::Timestamp | PathKind::Date,
                ..
            }
        ) {
            return column
                .resolve_timestamp(&object.metadata, &object.data)
                .map(|time| SortKey::Number(i128::from(time.as_second()) * SORT_SCALE))
                .unwrap_or(SortKey::Missing);
        }

        SortKey::of(&self.resolve_cell(column, key, object))
    }

    fn resolve_cell(
        &self,
        column: &ColumnDef,
        key: &ObjectRef,
        object: &Arc<DynamicObject>,
    ) -> CellValue {
        if is_pod_owner_column(column) && !self.pod_owners.is_empty() {
            let owners = crate::owners::displayed_owners(object, &self.pod_owners);
            if !owners.is_empty() {
                return CellValue::text(
                    owners
                        .iter()
                        .map(|owner| owner.label())
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
        }
        if self.is_pod_table
            && matches!(column.source, ColumnSource::Computed(_))
            && let Some(value) = self.pod_cell(&column.header, key, object)
        {
            return value;
        }
        if matches!(column.source, ColumnSource::Containers) {
            let (_, summary) = self.containers_summary(key, object);
            return CellValue::text(summary);
        }
        column.resolve(&Cell {
            metadata: &object.metadata,
            data: &object.data,
            now: self.now,
            usage: self.usage(key),
        })
    }

    fn cell(&self, row: usize, column: usize) -> Option<(&ColumnDef, CellValue)> {
        let column = self.columns.columns.get(column)?;
        let key = self.rows.get(row)?;
        let object = self.store.get(key)?;

        Some((column, self.resolve_cell(column, key, object)))
    }

    pub(crate) fn with_owner_session(mut self, session: Arc<ClusterSession>) -> Self {
        self.owner_session = Some(session);
        self
    }

    pub(crate) fn resolve_pod_owners(&mut self, cx: &mut Context<TableState<Self>>) {
        use crate::owners;
        if self.owner_lookup.is_some() || !self.columns.columns.iter().any(is_pod_owner_column) {
            return;
        }
        let Some(session) = &self.owner_session else {
            return;
        };
        let Some(resource) = owners::replica_set_resource(session) else {
            return;
        };
        let mut targets: BTreeSet<_> = self
            .store
            .iter()
            .flat_map(|(_, pod)| owners::replica_set_targets(pod))
            .collect();
        let now = std::time::Instant::now();
        self.pod_owners.retain(|key, _| targets.contains(key));
        self.owner_retry_after
            .retain(|key, until| targets.contains(key) && *until > now);
        targets.retain(|key| {
            !self.pod_owners.contains_key(key) && !self.owner_retry_after.contains_key(key)
        });
        if targets.is_empty() {
            return;
        }
        let fetching = crate::bridge::Bridge::global(cx).run_cancellable(
            owners::resolve_replica_sets(session.clone(), resource, targets),
        );
        self.owner_lookup = Some(cx.spawn(async move |this, cx| {
            let result = fetching.result().await;
            let _ = this.update(cx, |state, cx| {
                let table = state.delegate_mut();
                table.owner_lookup = None;
                if let Ok(resolution) = result {
                    let retry_at = std::time::Instant::now() + std::time::Duration::from_secs(60);
                    for failed in resolution.failed {
                        table.owner_retry_after.insert(failed, retry_at);
                    }
                    let changed = !resolution.resolved.is_empty();
                    table.pod_owners.extend(resolution.resolved);
                    // Another Pod batch may have arrived while the lookups were in flight.
                    table.resolve_pod_owners(cx);
                    if changed {
                        table.reindex();
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn render_owner_links(
        &self,
        row: usize,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<AnyElement> {
        let session = self.owner_session.as_ref()?;
        let key = self.key_at(row)?;
        let object = self.object(key)?;
        let owners = crate::owners::displayed_owners(object, &self.pod_owners);
        if owners.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .size_full()
                .min_w_0()
                .overflow_hidden()
                .items_center()
                .text_color(cx.theme().muted_foreground)
                .children(owners.into_iter().enumerate().flat_map(|(index, owner)| {
                    let separator =
                        (index > 0).then(|| div().flex_shrink_0().child(", ").into_any_element());
                    let label = owner.label();
                    let content = match owner
                        .destination(session.discovery().kinds(), key.namespace.as_deref())
                    {
                        Some((kind, target)) => div()
                            .id(format!("pod-owner-{row}-{index}"))
                            .test_support()
                            .min_w_0()
                            .child(
                                Link::new("open-owner")
                                    .accessibility_label(label.clone())
                                    .w_full()
                                    .truncate()
                                    .cursor_pointer()
                                    .text_color(cx.theme().resource_link())
                                    .hover(|link| link.underline())
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(owner.label()).build(window, cx)
                                    })
                                    .child(label)
                                    .on_activate(cx.listener(move |_, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.emit(OwnerRequested {
                                            kind: kind.clone(),
                                            target: target.clone(),
                                        });
                                    })),
                            )
                            .into_any_element(),
                        None => div().min_w_0().truncate().child(label).into_any_element(),
                    };
                    separator.into_iter().chain(std::iter::once(content))
                }))
                .into_any_element(),
        )
    }
}

fn is_pod_owner_column(column: &ColumnDef) -> bool {
    column.header == "Owner" && matches!(column.source, ColumnSource::Computed(_))
}

/// Fixed-point multiplier for `SortKey::Number` so integers, decimals and
/// scaled Kubernetes quantities share one total order without floating-point NaN.
const SORT_SCALE: i128 = 1_000_000;

/// What a cell sorts by.
///
/// Cells are strings, but plenty of them carry structured values -- memory and
/// storage quantities (`800Ki`, `1.9Gi`), IP addresses (`10.0.2.1`), durations
/// (`45s`, `2d`), ratios (`2/3`), or numbers wearing a suffix (`5 (8d ago)`).
/// Sorting those as plain text or leading integers produces visibly inverted
/// orders.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SortKey {
    /// Scaled fixed-point number (value * `SORT_SCALE`): covers integers,
    /// decimals, timestamps, byte quantities and durations in seconds.
    Number(i128),
    /// Ratios such as `Ready` (`1/2`, `2/2`, `10/10`).
    Ratio(i64, i64),
    /// IPv4 and IPv6 addresses in network byte order.
    Ip(std::net::IpAddr),
    Text(String),
    /// Absent values sort after everything else, so an ascending sort leads
    /// with the rows that have something to show.
    Missing,
}

impl SortKey {
    fn of(value: &CellValue) -> Self {
        match value {
            CellValue::Missing => Self::Missing,
            CellValue::Text(text) => {
                let trimmed = text.trim();
                if let Some(ip) = parse_ip(trimmed) {
                    return Self::Ip(ip);
                }
                if let Some((ready, total)) = parse_ratio(trimmed) {
                    return Self::Ratio(ready, total);
                }
                if let Some(bytes) = parse_quantity_scaled(trimmed) {
                    return Self::Number(bytes);
                }
                if let Some(seconds) = parse_duration_seconds(trimmed) {
                    return Self::Number(seconds.saturating_mul(SORT_SCALE));
                }
                if let Some(scaled) = parse_decimal_scaled(trimmed) {
                    return Self::Number(scaled);
                }
                // A number long enough to overflow is not a number anybody is
                // sorting by; let it fall through to a text comparison.
                let digits_end = trimmed
                    .find(|ch: char| !ch.is_ascii_digit())
                    .unwrap_or(trimmed.len());
                if digits_end > 0
                    && let Ok(number) = trimmed[..digits_end].parse::<i64>()
                {
                    return Self::Number(i128::from(number) * SORT_SCALE);
                }
                Self::Text(text.to_lowercase())
            }
        }
    }
}

fn parse_ip(text: &str) -> Option<std::net::IpAddr> {
    if let Ok(ip) = text.parse::<std::net::IpAddr>() {
        return Some(ip);
    }
    let mut parts = text.split(',').map(str::trim);
    let first = parts.next()?.parse::<std::net::IpAddr>().ok()?;
    if parts.all(|part| part.parse::<std::net::IpAddr>().is_ok()) {
        Some(first)
    } else {
        None
    }
}

fn parse_ratio(text: &str) -> Option<(i64, i64)> {
    let (left, right) = text.split_once('/')?;
    if left.is_empty()
        || right.is_empty()
        || !left.bytes().all(|b| b.is_ascii_digit())
        || !right.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((left.parse().ok()?, right.parse().ok()?))
}

fn parse_decimal_scaled(text: &str) -> Option<i128> {
    if text.is_empty() {
        return None;
    }
    let (negative, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, frac) = match rest.split_once('.') {
        Some((w, f)) if !w.is_empty() && !f.is_empty() => (w, f),
        Some(_) => return None,
        None => (rest, ""),
    };
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole_val = whole.parse::<i128>().ok()?;
    let mut frac_scaled: i128 = 0;
    let mut factor: i128 = SORT_SCALE / 10;
    for byte in frac.bytes() {
        if factor == 0 {
            break;
        }
        frac_scaled += i128::from(byte - b'0') * factor;
        factor /= 10;
    }
    let total = whole_val
        .checked_mul(SORT_SCALE)?
        .checked_add(frac_scaled)?;
    Some(if negative { -total } else { total })
}

fn parse_quantity_scaled(text: &str) -> Option<i128> {
    let split = text.find(|ch: char| !ch.is_ascii_digit() && ch != '.' && ch != '-')?;
    let (number, unit) = text.split_at(split);
    if number.is_empty() || unit.is_empty() {
        return None;
    }
    let multiplier: i128 = match unit {
        "B" => 1,
        "Ki" => 1_024,
        "Mi" => 1_024 * 1_024,
        "Gi" => 1_024 * 1_024 * 1_024,
        "Ti" => 1_024_i128.pow(4),
        "Pi" => 1_024_i128.pow(5),
        "Ei" => 1_024_i128.pow(6),
        "k" | "K" | "KB" => 1_000,
        "M" | "MB" => 1_000_000,
        "G" | "GB" => 1_000_000_000,
        "T" | "TB" => 1_000_000_000_000,
        "P" | "PB" => 1_000_000_000_000_000,
        "E" | "EB" => 1_000_000_000_000_000_000,
        _ => return None,
    };
    parse_decimal_scaled(number)?.checked_mul(multiplier)
}

fn parse_duration_seconds(text: &str) -> Option<i128> {
    if text.is_empty() {
        return None;
    }
    let mut rest = text;
    let mut total: i128 = 0;
    let mut matched = false;
    while !rest.is_empty() {
        let digits_end = rest.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(0);
        if digits_end == 0 {
            return None;
        }
        let amount = rest[..digits_end].parse::<i128>().ok()?;
        let after = &rest[digits_end..];
        let mut chars = after.chars();
        let unit = chars.next()?;
        let seconds: i128 = match unit {
            's' => 1,
            'm' => 60,
            'h' => 3_600,
            'd' => 86_400,
            'y' => 365 * 86_400,
            _ => return None,
        };
        total = total.checked_add(amount.checked_mul(seconds)?)?;
        rest = chars.as_str();
        matched = true;
    }
    matched.then_some(total)
}

impl TableDelegate for ResourceTable {
    fn columns_count(&self, _: &App) -> usize {
        self.display_columns.len()
    }

    /// Draws the component's skeleton rows instead of an empty table. The
    /// alternative is an empty grid that reads as "nothing here" for as long
    /// as the first list takes.
    fn loading(&self, _: &App) -> bool {
        self.loading && self.rows.is_empty()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, index: usize, _: &App) -> Column {
        let apply_pin = |col: Column| match self.column_pin(col.key.as_ref()) {
            ColumnPin::Left => col.fixed_left(),
            ColumnPin::Right => col.fixed_right(),
            ColumnPin::Unpinned => col,
        };
        if self.is_action_column(index) {
            return apply_pin(
                Column::new("actions", crate::i18n::text("Actions"))
                    .width(px(72.))
                    .min_width(px(72.))
                    .resizable(false)
                    .selectable(false),
            );
        }
        if self.is_selection_column(index) {
            return apply_pin(
                Column::new("select", "")
                    .width(px(SELECTION_COLUMN_WIDTH))
                    .min_width(px(SELECTION_COLUMN_WIDTH))
                    .resizable(false)
                    .selectable(false),
            );
        }
        let Some(data_index) = self.data_column(index) else {
            return Column::new("", "");
        };
        let Some(definition) = self.columns.columns.get(data_index) else {
            return Column::new("", "");
        };

        let width = self
            .layout
            .widths
            .get(&self.column_ids[data_index])
            .copied()
            .unwrap_or(match definition.width {
                ColumnWidth::Fixed(pixels) => pixels,
                ColumnWidth::Flex(share) => share * FLEX_UNIT,
            });

        let sort = match self.sort {
            Sort::ByColumn {
                index: sorted,
                descending,
            } if sorted == data_index => {
                if descending {
                    ColumnSort::Descending
                } else {
                    ColumnSort::Ascending
                }
            }
            _ => ColumnSort::Default,
        };

        apply_pin(
            Column::new(
                self.column_ids[data_index].clone(),
                crate::i18n::text(&definition.header),
            )
            .width(px(width))
            .min_width(px(56.))
            .sort(sort),
        )
    }

    fn perform_sort(
        &mut self,
        index: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if self.is_selection_column(index) {
            return;
        }
        let Some(index) = self.data_column(index) else {
            return;
        };
        self.sort_by(index, sort);
        cx.emit(TableLayoutChanged(self.layout_snapshot()));
        cx.notify();
    }

    fn move_column(
        &mut self,
        from: usize,
        to: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.reorder_column(from, to);
        cx.emit(TableLayoutChanged(self.layout_snapshot()));
        cx.notify();
    }

    fn render_th(
        &mut self,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if !self.is_selection_column(column) {
            return div()
                .size_full()
                .child(self.column(column, cx).name)
                .into_any_element();
        }
        let table = cx.entity().downgrade();
        let cluster = self.context_view.clone();
        div()
            .id("select-all-cell")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                checkbox("select-all-resources")
                    .checked(self.all_visible_selected())
                    .disabled(self.rows.is_empty())
                    .accessibility_label(crate::i18n::text("Select all visible resources"))
                    .on_click(move |_, _, cx| {
                        let _ = table.update(cx, |state, cx| {
                            state.delegate_mut().toggle_all_visible();
                            cx.notify();
                        });
                        if let Some(cluster) = &cluster {
                            let _ = cluster.update(cx, |_, cx| cx.notify());
                        }
                    }),
            )
            .into_any_element()
    }

    fn context_menu(
        &mut self,
        row: usize,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        match self.key_at(row).cloned() {
            Some(target) => self.row_menu(target, menu, cx),
            None => menu,
        }
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if self.is_action_column(column) {
            let Some(target) = self.key_at(row).cloned() else {
                return h_flex().into_any_element();
            };
            let table = cx.entity().downgrade();
            return h_flex()
                .id(("resource-actions-cell", row))
                .size_full()
                .justify_center()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    Button::new(("resource-actions", row))
                        .xsmall()
                        .ghost()
                        .icon(IconName::Ellipsis)
                        .accessibility_label(
                            crate::i18n::message(
                                "messages.actions_for",
                                &[("value0", (target.name).to_string())],
                            )
                            .to_string(),
                        )
                        .tooltip(crate::i18n::text("Resource actions"))
                        .dropdown_menu(move |menu, _, cx| match table.upgrade() {
                            Some(table) => {
                                table.read(cx).delegate().row_menu(target.clone(), menu, cx)
                            }
                            None => menu,
                        }),
                )
                .into_any_element();
        }
        if self.is_selection_column(column) {
            let Some(key) = self.key_at(row).cloned() else {
                return h_flex().into_any_element();
            };
            let enabled = self
                .store
                .get(&key)
                .and_then(|object| object.metadata.uid.as_ref())
                .is_some();
            let checked = self.checked.contains_key(&key);
            let table = cx.entity().downgrade();
            let cluster = self.context_view.clone();
            return div()
                .id(SharedString::from(format!(
                    "select-cell-{}-{}",
                    key.namespace.as_deref().unwrap_or(""),
                    key.name
                )))
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    checkbox(SharedString::from(format!(
                        "select-{}-{}",
                        key.namespace.as_deref().unwrap_or(""),
                        key.name
                    )))
                    .checked(checked)
                    .disabled(!enabled)
                    .accessibility_label(format!("Select {key}"))
                    .on_click(move |_, _, cx| {
                        let _ = table.update(cx, |state, cx| {
                            state.delegate_mut().toggle_selected(&key);
                            cx.notify();
                        });
                        if let Some(cluster) = &cluster {
                            let _ = cluster.update(cx, |_, cx| cx.notify());
                        }
                    }),
                )
                .into_any_element();
        }
        let Some(data_column) = self.data_column(column) else {
            return h_flex().into_any_element();
        };
        let Some(definition) = self.columns.columns.get(data_column) else {
            return h_flex().into_any_element();
        };

        if matches!(definition.source, ColumnSource::Containers) {
            let Some(key) = self.key_at(row) else {
                return h_flex().into_any_element();
            };
            let Some(object) = self.object(key) else {
                return h_flex().into_any_element();
            };
            let (containers, summary) = self.containers_summary(key, object);
            return h_flex()
                .id(("container-states", row))
                .size_full()
                .items_center()
                .gap_1()
                .flex_wrap()
                .aria_label(summary.clone())
                .children(containers.iter().enumerate().map(|(index, container)| {
                    use beacon_columns::containers::ContainerHealth::*;
                    let color = match container.health {
                        Ready => cx.theme().tone(Tone::Healthy),
                        Running => cx.theme().tone(Tone::Warning),
                        Waiting => cx.theme().resource_link(),
                        Failed => cx.theme().tone(Tone::Critical),
                        Completed if container.init => cx.theme().tone(Tone::Healthy),
                        Completed | Unknown => cx.theme().muted_foreground,
                    };
                    div()
                        .id(("container-dot", index))
                        .size(px(9.))
                        .flex_shrink_0()
                        .rounded_full()
                        .border_1()
                        .border_color(color)
                        .when(!container.init, |dot| dot.bg(color))
                }))
                .tooltip(move |window, cx| Tooltip::new(summary.clone()).build(window, cx))
                .into_any_element();
        }

        let Some((definition, value)) = self.cell(row, data_column) else {
            return h_flex().into_any_element();
        };

        if is_pod_owner_column(definition)
            && let Some(links) = self.render_owner_links(row, cx)
        {
            return links;
        }

        if matches!(definition.header.as_str(), "Hosts" | "Address")
            && let Some(object) = self.key_at(row).and_then(|key| self.object(key))
        {
            let ingress = self
                .context_view
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .and_then(|view| {
                    view.read(cx).kind().map(|kind| {
                        kind.resource.group == "networking.k8s.io"
                            && kind.resource.kind == "Ingress"
                    })
                })
                .unwrap_or_else(|| {
                    object.types.as_ref().is_some_and(|types| {
                        types.api_version == "networking.k8s.io/v1" && types.kind == "Ingress"
                    })
                });
            if ingress {
                return h_flex()
                    .id(SharedString::from(format!(
                        "ingress-links-{row}-{}",
                        definition.header
                    )))
                    .test_support()
                    .size_full()
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(crate::ingress_links::table_cell(
                        &object.data,
                        &definition.header,
                        value.display(),
                        cx,
                    ))
                    .into_any_element();
            }
        }

        if matches!(definition.source, ColumnSource::Taints) {
            let Some(object) = self.key_at(row).and_then(|key| self.object(key)) else {
                return h_flex().into_any_element();
            };
            let taints = beacon_columns::node::taint_descriptions(&object.data);
            let summary = if taints.is_empty() {
                "No taints".to_string()
            } else {
                taints.join("\n")
            };
            return h_flex()
                .id(("node-taints", row))
                .size_full()
                .items_center()
                .aria_label(format!("{} taints: {summary}", taints.len()))
                .text_color(if taints.is_empty() {
                    cx.theme().muted_foreground
                } else {
                    cx.theme().foreground
                })
                .child(value.display().to_string())
                .tooltip(move |window, cx| {
                    let taints = taints.clone();
                    Tooltip::element(move |_, _| {
                        v_flex()
                            .max_w(px(560.))
                            .gap_1()
                            .child(format!("Taints · {}", taints.len()))
                            .when(taints.is_empty(), |this| {
                                this.child(crate::i18n::text("No taints"))
                            })
                            .children(taints.iter().map(|taint| div().child(taint.clone())))
                    })
                    .build(window, cx)
                })
                .into_any_element();
        }

        let color = if value.is_missing() {
            cx.theme().muted_foreground
        } else if matches!(definition.header.as_str(), "Status" | "Sync" | "Health") {
            cx.theme().tone(status::tone(value.display()))
        } else if definition.header == "Name" {
            cx.theme().foreground
        } else {
            cx.theme().muted_foreground
        };

        h_flex()
            .size_full()
            .items_center()
            .text_color(color)
            .child(if definition.header == "Status" {
                crate::i18n::text(value.display())
            } else {
                value.display().to_string().into()
            })
            .into_any_element()
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        h_flex()
            .size_full()
            .justify_center()
            .items_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(crate::i18n::text("Nothing here"))
    }

    /// The table's own keyboard navigation and copy support read cells through
    /// this, so it has to produce the same text the row shows.
    fn cell_text(&self, row: usize, column: usize, _: &App) -> String {
        self.display_cell_text(row, column)
    }
}

fn detail_item(
    label: &'static str,
    view: &WeakEntity<ClusterView>,
    target: &ObjectRef,
    tab: DetailTab,
) -> PopupMenuItem {
    let view = view.clone();
    let target = target.clone();
    let icon = match tab {
        DetailTab::Yaml => IconName::FileCode,
        DetailTab::UsedBy | DetailTab::Related => IconName::Link,
        DetailTab::Configuration => IconName::Settings,
        DetailTab::Network => IconName::Network,
        DetailTab::History => IconName::RotateCcw,
        _ => IconName::Info,
    };
    PopupMenuItem::new(crate::i18n::text(label))
        .icon(icon)
        .on_click(move |_, window, cx| {
            let _ = view.update(cx, |cluster, cx| {
                cluster.open_target(&target, tab, window, cx);
            });
        })
}

fn pod_tools_item(
    label: &'static str,
    view: &WeakEntity<ClusterView>,
    target: &ObjectRef,
    tab: PodToolTab,
) -> PopupMenuItem {
    let view = view.clone();
    let target = target.clone();
    let icon = match tab {
        PodToolTab::Logs => IconName::FileText,
        PodToolTab::Exec => IconName::SquareTerminal,
        PodToolTab::Shell => IconName::Terminal,
    };
    PopupMenuItem::new(crate::i18n::text(label))
        .icon(icon)
        .on_click(move |_, window, cx| {
            let _ = view.update(cx, |cluster, cx| {
                cluster.open_pod_tools(&target, tab, window, cx);
            });
        })
}

#[cfg(all(test, feature = "ui-tests"))]
mod rendering_tests {
    use super::*;
    use crate::data_table::TableEvent;
    use crate::feature_test_support as support;
    use crate::feature_test_support::OpenTestWindow as _;
    use gpui_kit::test::TestWindowExt as _;
    use std::{cell::Cell as Counter, rc::Rc};

    struct IngressTable(Entity<TableState<ResourceTable>>);
    impl Render for IngressTable {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    struct ScrollableTable(Entity<TableState<ResourceTable>>);
    impl Render for ScrollableTable {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            // Exercise the Windows/Linux presentation on every test host.
            with_horizontal_scrollbar(&self.0, cx)
        }
    }

    #[::core::prelude::v1::test]
    fn horizontal_scrollbar_reveals_offscreen_columns_and_tracks_window_resizes() {
        for &retained in crate::feature_test_support::RETENTION_MODES {
            let cx = &mut support::context();
            let (window, view) = cx.open_test_window(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            Point::default(),
                            size(px(640.), px(400.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    move |window, cx| {
                        crate::feature_test_support::set_view_retention(window, retained);
                        let state = cx.new(|cx| {
                            let mut delegate = ResourceTable::new(ColumnSet {
                                columns: (0..5)
                                    .map(|index| ColumnDef::new(
                                        format!("Column {index}"),
                                        ColumnWidth::Fixed(240.),
                                        ColumnSource::Name,
                                    ))
                                    .collect(),
                            });
                            delegate.apply(vec![Delta::Reset(vec![Arc::new(
                                serde_json::from_value(serde_json::json!({
                                    "apiVersion": "v1", "kind": "Pod",
                                    "metadata": {"name": "demo", "namespace": "default", "uid": "demo"}
                                })).unwrap(),
                            )])]);
                            crate::i18n::table(delegate, window, cx)
                        });
                        cx.new(|_| ScrollableTable(state))
                    },
                )
            });
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.render_frame(cx);
                let rail = window.find("resource-table-horizontal-scrollbar").bounds();
                let fixed = window.find(("col-header", 0usize)).bounds();
                let state = view.read(cx).0.read(cx);
                assert!(state.horizontal_scroll_handle.max_offset().x > px(0.));
                assert!(
                    state
                        .vertical_scroll_handle
                        .0
                        .borrow()
                        .base_handle
                        .bounds()
                        .bottom()
                        <= rail.top()
                );
                let start = point(fixed.right() + px(12.), rail.center().y);
                let end = point(rail.right() - px(12.), start.y);
                window.drag(start, end, cx);
                assert!(view.read(cx).0.read(cx).horizontal_scroll_handle.offset().x < px(0.));
                let last = window.find(("col-header", 5usize)).bounds();
                assert!(
                    last.left() >= fixed.right() && last.right() <= rail.right() + px(1.),
                    "last column must be readable: {last:?}"
                );
                assert_eq!(window.find(("col-header", 0usize)).bounds(), fixed);
            })
            .unwrap();
            cx.simulate_window_resize(window, size(px(1600.), px(400.)));
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.render_frame(cx);
                assert_eq!(
                    view.read(cx).0.read(cx).horizontal_scroll_handle.offset().x,
                    px(0.)
                );
            })
            .unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn ingress_hosts_can_be_previewed_copied_and_opened_without_selecting_the_row() {
        let cx = &mut support::context();
        let first_host = concat!(
            "a-very-long-ingress-host-that-must-fit-within-the-column.",
            "production-services-in-a-regional-kubernetes-cluster.",
            "internal-applications.secure.example.com"
        );
        let second_host = "another-long-ingress-host-that-must-not-wrap.plain.example.com";
        let address = "a-long-load-balancer-address-that-must-stay-inside-its-cell.example.com";
        let object = Arc::new(serde_json::from_value(serde_json::json!({
            "apiVersion":"networking.k8s.io/v1", "kind":"Ingress",
            "metadata":{"name":"routes", "namespace":"default", "uid":"routes-id"},
            "spec":{"rules":[{"host":first_host}, {"host":second_host}, {"host":"*.dev"}], "tls":[{"hosts":[first_host]}]},
            "status":{"loadBalancer":{"ingress":[{"hostname":address}]}}
        })).unwrap());
        let (window, view) = cx.open_test_window(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1400.), px(600.)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    crate::feature_test_support::set_view_retention(window, false);
                    let state = cx.new(|cx| {
                        let mut delegate = ResourceTable::new(ColumnSet::for_kind(
                            "networking.k8s.io",
                            "Ingress",
                            true,
                        ));
                        delegate.apply(vec![Delta::Reset(vec![object])]);
                        TableState::new(delegate, window, cx).row_selectable(true)
                    });
                    cx.new(|_| IngressTable(state))
                },
            )
        });
        let selections = Rc::new(Counter::new(0usize));
        let observe = selections.clone();
        let _subscription = cx.update(|cx| {
            let table = view.read(cx).0.clone();
            cx.subscribe(&table, move |_, event: &TableEvent, _| {
                if matches!(event, TableEvent::SelectRow(_)) {
                    observe.set(observe.get() + 1);
                }
            })
        });
        for (column, start, destination) in [
            ("Hosts", 0usize, format!("https://{first_host}/")),
            (
                "Hosts",
                first_host.len() + 1,
                format!("http://{second_host}/"),
            ),
            ("Address", 0usize, format!("http://{address}/")),
        ] {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .within(SharedString::from(format!("ingress-links-0-{column}")))
                    .click(("web-link", start), cx);
                let cell = window
                    .find(SharedString::from(format!("ingress-links-0-{column}")))
                    .bounds();
                let link = window
                    .within(SharedString::from(format!("ingress-links-0-{column}")))
                    .find(("web-link", start))
                    .bounds();
                assert!(
                    link.top() >= cell.top() && link.bottom() <= cell.bottom(),
                    "link must fit the fixed row: {link:?} in {cell:?}"
                );
                assert!(
                    link.left() >= cell.left() && link.right() <= cell.right(),
                    "link must fit the column: {link:?} in {cell:?}"
                );
                if column == "Hosts" {
                    let first = window
                        .within("ingress-links-0-Hosts")
                        .find(("web-link", 0usize))
                        .bounds();
                    assert_eq!(
                        link.top(),
                        first.top(),
                        "multiple hosts must share one line"
                    );
                }
            })
            .unwrap();
            assert_eq!(cx.opened_url().as_deref(), Some(destination.as_str()));
            assert_eq!(selections.get(), 0);
        }
        cx.update_window(window, |_, window, cx| {
            window
                .within("ingress-links-0-Hosts")
                .hover(("web-link", 0usize), cx);
        })
        .unwrap();
        let hover_delay = std::time::Duration::from_secs(1);
        cx.run_until_parked();
        cx.executor().advance_clock(hover_delay);
        support::render_until(cx, window, |window| {
            window.try_find("ingress-host-preview").is_some()
        });
        cx.update_window(window, |_, window, _| {
            let preview = window.find("ingress-host-preview").bounds();
            let long_name = window.find(("ingress-host-name", 0usize)).bounds();
            let wildcard = window.find(("ingress-host-name", 2usize)).bounds();
            let copy = window.find(("copy-ingress-host", 0usize)).bounds();
            assert!(
                long_name.size.height > wildcard.size.height,
                "long host should wrap: {long_name:?}, {wildcard:?}"
            );
            assert!(
                preview.size.width <= px(560.)
                    && long_name.right() <= copy.left()
                    && copy.right() <= preview.right()
            );
        })
        .unwrap();
        let previously_opened = cx.opened_url();
        for (index, host) in [first_host, second_host, "*.dev"].into_iter().enumerate() {
            let copy = ("copy-ingress-host", index);
            cx.update_window(window, |_, window, cx| window.hover(copy, cx))
                .unwrap();
            cx.run_until_parked();
            cx.executor().advance_clock(hover_delay);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click(copy, cx);
                assert_eq!(
                    cx.read_from_clipboard()
                        .and_then(|item| item.text())
                        .as_deref(),
                    Some(host)
                );
            })
            .unwrap();
            assert_eq!(cx.opened_url(), previously_opened);
            assert_eq!(selections.get(), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    // Imported by name rather than with `use super::*`: this module globs
    // `gpui_kit`, whose test-support build exports its own `#[test]`, and a
    // glob would shadow Rust's.
    use super::{ResourceColumn, ResourceTable, SortKey};
    use crate::data_table::ColumnSort;
    use crate::filters::Field;
    use beacon_columns::{CellValue, ColumnSet};
    use beacon_kube::{Delta, DynamicObject, resources};
    use std::{collections::BTreeMap, sync::Arc};

    fn key(value: &str) -> SortKey {
        SortKey::of(&CellValue::text(value))
    }

    /// `10` after `5`, not before it.
    #[test]
    fn numbers_in_a_cell_sort_as_numbers() {
        assert!(key("5") < key("10"));
        assert!(key("5 (8d ago)") < key("10 (2m ago)"));
        assert!(key("0/2") < key("1/2"));
        assert!(key("1/2") < key("2/2"));
        assert!(key("2/2") < key("2/3"));
        assert!(key("2/3") < key("10/10"));
    }

    #[test]
    fn memory_capacity_durations_and_ips_sort_by_value() {
        assert!(key("0") < key("512"));
        assert!(key("512") < key("800Ki"));
        assert!(key("800Ki") < key("512Mi"));
        assert!(key("512Mi") < key("1.4Gi"));
        assert!(key("1.4Gi") < key("1.9Gi"));
        assert!(key("1.9Gi") < key("10Gi"));
        assert!(key("10Gi") < key("1Ti"));

        assert!(key("0s") < key("45s"));
        assert!(key("45s") < key("3m12s"));
        assert!(key("3m12s") < key("5m"));
        assert!(key("5m") < key("2h"));
        assert!(key("2h") < key("2d"));
        assert!(key("2d") < key("2y5d"));

        assert!(key("10.0.2.1") < key("10.0.10.1"));
        assert!(key("10.0.10.1") < key("10.244.1.8"));
        assert!(key("10.244.1.8") < key("192.168.1.1"));
        assert!(key("10.0.2.1, 10.0.2.2") < key("10.0.10.1"));
    }

    #[test]
    fn pod_memory_sorts_by_raw_bytes_and_crd_dates_sort_by_timestamp() {
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));
        table.apply(vec![Delta::Reset(vec![
            named("default", "small"),
            named("default", "medium"),
            named("default", "large"),
            named("default", "larger"),
            named("default", "none"),
        ])]);
        let mut metrics = beacon_kube::Metrics::default();
        for (name, cpu_millis, memory_bytes) in [
            ("small", 50, 800 * 1024),
            ("medium", 150, 512 * 1024 * 1024),
            ("large", 500, 1_503_238_554),   // ~1.4Gi
            ("larger", 1200, 2_040_109_466), // ~1.9Gi
        ] {
            metrics.insert(
                Some("default"),
                name,
                beacon_kube::Usage {
                    cpu_millis,
                    memory_bytes,
                },
            );
        }
        table.set_metrics(metrics);
        let memory = table
            .columns
            .columns
            .iter()
            .position(|column| column.header == "Memory")
            .unwrap();
        table.sort_by(memory, ColumnSort::Ascending);
        assert_eq!(
            table
                .rows
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["small", "medium", "large", "larger", "none"]
        );

        let crd_columns = ColumnSet::resolve(
            "example.com",
            "Widget",
            false,
            Some(&serde_json::json!([
                {"name": "Last Sync", "type": "date", "jsonPath": ".status.syncedAt"}
            ])),
        );
        let widget = |name: &str, synced: &str| {
            Arc::new(
                serde_json::from_value::<DynamicObject>(serde_json::json!({
                    "apiVersion": "example.com/v1",
                    "kind": "Widget",
                    "metadata": {"name": name},
                    "status": {"syncedAt": synced}
                }))
                .unwrap(),
            )
        };
        let mut crd_table = ResourceTable::new(crd_columns);
        crd_table.apply(vec![Delta::Reset(vec![
            widget("recent", "2026-10-06T11:59:15Z"),
            widget("older", "2026-10-04T12:00:00Z"),
        ])]);
        crd_table.sort_by(1, ColumnSort::Ascending);
        assert_eq!(
            crd_table
                .rows
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["older", "recent"]
        );
    }

    #[test]
    fn text_sorts_case_insensitively() {
        assert!(key("apache") < key("Zookeeper"));
        assert_eq!(key("Redis"), key("redis"));
    }

    /// A cell with nothing in it should not push its way to the top of a sort.
    #[test]
    fn missing_values_sort_last() {
        assert!(key("anything") < SortKey::Missing);
        assert!(key("0") < SortKey::Missing);
    }

    #[test]
    fn workflow_execution_columns_sort_by_instants_instead_of_years() {
        let workflow = |name, started, finished| {
            Arc::new(
                serde_json::from_value::<DynamicObject>(serde_json::json!({
                    "apiVersion":"argoproj.io/v1alpha1", "kind":"Workflow",
                    "metadata":{"name":name},
                    "status":{"startedAt":started,"finishedAt":finished}
                }))
                .unwrap(),
            )
        };
        let mut table = ResourceTable::new(ColumnSet::for_kind("argoproj.io", "Workflow", false));
        table.apply(vec![Delta::Reset(vec![
            workflow("alpha", "2026-10-06T12:00:00Z", "2026-10-06T12:05:00Z"),
            workflow("beta", "2026-10-06T19:54:46+08:00", "2026-10-06T12:10:00Z"),
            workflow("gamma", "0001-01-01T00:00:00Z", "0001-01-01T00:00:00Z"),
        ])]);
        table.sort_by(1, ColumnSort::Ascending);
        assert_eq!(
            table
                .rows
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["beta", "alpha", "gamma"]
        );
        table.sort_by(2, ColumnSort::Ascending);
        assert_eq!(
            table
                .rows
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["alpha", "beta", "gamma"]
        );
    }

    /// One pod per namespace-and-index, with a restart count that is
    /// deliberately out of step with the name so that sorting by it has to
    /// actually move rows.
    fn pod(index: usize) -> Arc<DynamicObject> {
        let namespace = format!("ns-{:02}", index % 20);
        let mut object = DynamicObject::new(&format!("pod-{index:05}"), &resources::pod())
            .within(&namespace)
            .data(serde_json::json!({
                "spec": { "containers": [{}] },
                "status": {
                    "phase": "Running",
                    "containerStatuses": [{
                        "ready": true,
                        "restartCount": 5000 - index,
                        "state": { "running": {} }
                    }]
                }
            }));
        object.metadata.resource_version = Some("1".into());
        Arc::new(object)
    }

    fn filled(count: usize) -> ResourceTable {
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));
        table.apply(vec![Delta::Reset((0..count).map(pod).collect())]);
        table
    }

    #[test]
    fn new_pod_columns_follow_containers_in_saved_layouts() {
        let mut old_columns = ColumnSet::for_kind("", "Pod", true);
        old_columns
            .columns
            .retain(|column| !matches!(column.header.as_str(), "Owner" | "Pod IP"));
        let mut old = ResourceTable::new(old_columns);
        let memory = old
            .columns
            .columns
            .iter()
            .position(|column| column.header == "Memory")
            .unwrap();
        old.toggle_column(&old.column_ids[memory].clone());
        old.reorder_column(4, 1);
        let layout = old.layout_snapshot();
        let previous_order = layout.order.clone();
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));
        table.apply_layout(layout);
        let headers: Vec<_> = table
            .ordered_columns()
            .into_iter()
            .filter_map(|column| match column {
                ResourceColumn::Data(index) => Some(table.columns.columns[index].header.as_str()),
                _ => None,
            })
            .collect();
        let containers = headers
            .iter()
            .position(|header| *header == "Containers")
            .unwrap();
        assert_eq!(
            &headers[containers + 1..containers + 3],
            &["Owner", "Pod IP"]
        );
        let snapshot = table.layout_snapshot();
        assert_eq!(
            snapshot
                .order
                .iter()
                .filter(|id| previous_order.contains(id))
                .cloned()
                .collect::<Vec<_>>(),
            previous_order
        );
        table.apply_layout(snapshot.clone());
        assert_eq!(table.layout_snapshot(), snapshot);
        assert!(
            !table
                .column_choices()
                .iter()
                .find(|c| c.name == "Memory")
                .unwrap()
                .visible
        );
    }

    #[test]
    fn layout_keeps_sort_widths_and_copy_values_after_hiding_reordering_and_rescoping() {
        let mut table = filled(3);
        let name = table.column_ids[0].clone();
        let namespace = table.column_ids[1].clone();
        let restarts_index = table
            .columns
            .columns
            .iter()
            .position(|column| column.header == "Restarts")
            .unwrap();
        let restarts = table.column_ids[restarts_index].clone();
        table.sort_by(restarts_index, ColumnSort::Ascending);
        table.toggle_column(&namespace);
        let restarts_display = table
            .display_columns
            .iter()
            .position(|col| *col == ResourceColumn::Data(restarts_index))
            .unwrap();
        table.reorder_column(restarts_display, 1);
        assert_eq!(table.display_cell_text(0, 1), "4998");
        assert_eq!(table.display_cell_text(0, 2), "pod-00002");
        table.update_widths(&[gpui_kit::px(44.), gpui_kit::px(230.), gpui_kit::px(320.)]);
        let layout = table.layout_snapshot();
        assert_eq!(layout.widths[&restarts], 230.);
        assert_eq!(layout.widths[&name], 320.);
        assert!(layout.hidden.contains(&namespace));

        let encoded = serde_json::to_string(&layout).unwrap();
        let mut restored = filled(3);
        restored.apply_layout(serde_json::from_str(&encoded).unwrap());
        assert_eq!(restored.key_at(0).unwrap().name, "pod-00002");
        assert_eq!(restored.display_cell_text(0, 1), "4998");
        restored.set_columns(ColumnSet::for_kind("", "Pod", false));
        assert_eq!(restored.display_cell_text(0, 1), "4998");
        restored.set_columns(ColumnSet::for_kind("", "Pod", true));
        assert!(!restored.display_columns.contains(&ResourceColumn::Data(1)));
        assert_eq!(restored.layout_snapshot(), layout);
        restored.toggle_column(&name);
        assert!(
            restored.display_columns.contains(&ResourceColumn::Data(0)),
            "the identifying Name column remains visible"
        );
        restored.reorder_column(0, 1);
        assert_eq!(
            restored.display_cell_text(0, 1),
            "4998",
            "the fixed selection column cannot move"
        );
    }

    #[test]
    fn named_filters_restore_search_labels_facets_and_sort_without_bulk_selection() {
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", false));
        table.apply(vec![Delta::Reset(vec![
            labeled("web-one", "web", "prod"),
            labeled("web-two", "web", "prod"),
            labeled("database", "db", "prod"),
        ])]);
        table.set_filter("web");
        table.set_label_filter("app=web,env in (prod,qa)").unwrap();
        let phase = Field::PodStatus
            .values(table.store.iter().next().unwrap().1, table.now)
            .into_iter()
            .next()
            .unwrap();
        table.set_field_filter(Field::PodStatus, Some(phase));
        table.sort_by(0, ColumnSort::Descending);
        let preset = table.filter_preset(
            ["default".to_owned(), "staging".to_owned()]
                .into_iter()
                .collect(),
        );
        let preset = serde_json::from_str(&serde_json::to_string(&preset).unwrap()).unwrap();
        table.set_filter("");
        table.clear_field_filters();
        table.set_label_filter("").unwrap();
        table.sort_by(0, ColumnSort::Ascending);
        table.toggle_all_visible();
        table.apply_preset(&preset).unwrap();
        assert_eq!(table.len(), 2);
        assert_eq!(table.key_at(0).unwrap().name, "web-two");
        assert_eq!(table.selected_count(), 0);
        assert_eq!(table.filter_preset(preset.namespaces.clone()), preset);
        let mut invalid = preset.clone();
        invalid.labels = "app in (".into();
        assert!(table.apply_preset(&invalid).is_err());
        assert_eq!(table.filter_preset(preset.namespaces.clone()), preset);
    }

    fn named(namespace: &str, name: &str) -> Arc<DynamicObject> {
        let mut object = DynamicObject::new(name, &resources::pod())
            .within(namespace)
            .data(serde_json::json!({ "spec": { "containers": [{}] } }));
        object.metadata.resource_version = Some("1".into());
        object.metadata.uid = Some(format!("uid-{namespace}-{name}"));
        Arc::new(object)
    }

    #[test]
    fn checked_resources_track_uid_and_never_include_hidden_rows() {
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));
        table.apply(vec![Delta::Reset(vec![
            named("default", "one"),
            named("default", "two"),
        ])]);
        table.toggle_all_visible();
        assert_eq!(table.selected_count(), 2);
        assert!(table.all_visible_selected());

        table.set_filter("one");
        assert_eq!(table.selected_count(), 1);
        assert_eq!(table.selected_targets()[0].reference.name, "one");
        table.set_filter("");
        assert_eq!(table.selected_count(), 1, "hidden rows stay unselected");

        let mut replacement = (*named("default", "one")).clone();
        replacement.metadata.uid = Some("replacement-uid".into());
        replacement.metadata.resource_version = Some("2".into());
        table.apply(vec![Delta::Upsert(Arc::new(replacement))]);
        assert_eq!(
            table.selected_count(),
            0,
            "a replacement is never deleted by stale selection"
        );
    }

    fn secret(name: &str, secret_type: Option<&str>) -> Arc<DynamicObject> {
        let mut data = serde_json::json!({});
        if let Some(secret_type) = secret_type {
            data["type"] = serde_json::json!(secret_type);
        }
        Arc::new(
            DynamicObject::new(name, &resources::pod())
                .within("default")
                .data(data),
        )
    }

    fn labeled(name: &str, app: &str, env: &str) -> Arc<DynamicObject> {
        let mut object = (*named("default", name)).clone();
        object.metadata.labels = Some(BTreeMap::from([
            ("app".into(), app.into()),
            ("env".into(), env.into()),
        ]));
        Arc::new(object)
    }

    #[test]
    fn split_filters_preserve_order_without_sharing_filters_or_delete_selection() {
        let objects: Vec<_> = [
            ("web-one", "web", "prod", "Failed"),
            ("web-two", "web", "qa", "Failed"),
            ("web-running", "web", "prod", "Running"),
            ("db-one", "db", "prod", "Failed"),
        ]
        .into_iter()
        .map(|(name, app, env, phase)| {
            let mut object = (*labeled(name, app, env)).clone();
            object.data["status"] = serde_json::json!({"phase": phase});
            Arc::new(object)
        })
        .collect();
        let mut source = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));
        source.apply(vec![Delta::Reset(objects.clone())]);
        source.set_filter("web");
        source.set_label_filter("app=web").unwrap();
        source.set_field_filter(Field::PodStatus, Some("Failed".into()));
        source.sort_by(0, ColumnSort::Descending);
        source.toggle_all_visible();
        assert_eq!(source.selected_count(), 2);

        let mut split = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));
        split.restore_filters(source.view_filters());
        split.apply(vec![Delta::Reset(objects)]);
        assert_eq!(split.len(), 2);
        assert_eq!(split.key_at(0).unwrap().name, "web-two");
        assert_eq!(split.selected_count(), 0);
        assert_eq!(split.filter(), "web");
        assert_eq!(split.label_filter(), "app=web");

        source.set_filter("one");
        assert_eq!(source.len(), 1);
        assert_eq!(split.len(), 2);
        split.set_label_filter("env=qa").unwrap();
        assert_eq!(split.len(), 1);
        assert_eq!(split.key_at(0).unwrap().name, "web-two");
        assert_eq!(source.key_at(0).unwrap().name, "web-one");
    }

    #[test]
    fn label_filters_combine_with_search_facets_sort_and_safe_selection() {
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));
        let mut stopped = (*labeled("web-stopped", "web", "prod")).clone();
        stopped.data["status"] = serde_json::json!({"phase":"Failed"});
        table.apply(vec![Delta::Reset(vec![
            labeled("web-one", "web", "prod"),
            labeled("web-two", "web", "qa"),
            labeled("db-one", "db", "prod"),
            Arc::new(stopped),
        ])]);
        table.toggle_all_visible();
        table.sort_by(0, ColumnSort::Descending);
        assert!(table.set_label_filter("app=web,env in (prod,qa)").unwrap());
        assert_eq!(table.len(), 3);
        assert_eq!(table.selected_count(), 3);
        table.set_field_filter(Field::PodStatus, Some("Failed".into()));
        assert_eq!(table.len(), 1);
        assert_eq!(table.key_at(0).unwrap().name, "web-stopped");
        assert_eq!(
            table.label_values(),
            vec![
                ("app".into(), "db".into()),
                ("app".into(), "web".into()),
                ("env".into(), "prod".into()),
                ("env".into(), "qa".into()),
            ],
            "hidden resources still contribute suggestions"
        );
        let previous = table.label_filter().to_string();
        assert!(table.set_label_filter("app in (").is_err());
        assert_eq!(table.label_filter(), previous);
        assert_eq!(table.selected_count(), 1);
        table.set_filter("one");
        assert_eq!(table.len(), 0);
        assert_eq!(
            table.selected_count(),
            0,
            "bulk deletion cannot include hidden rows"
        );
        table.set_filter("");
        table.clear_field_filters();
        table.set_label_filter("").unwrap();
        assert_eq!(table.total(), 4);
        assert_eq!(table.len(), 4);
        assert_eq!(
            table.key_at(0).unwrap().name,
            "web-two",
            "the chosen sort survives"
        );
    }

    #[test]
    fn label_filters_follow_watch_updates_and_remain_local_to_each_table() {
        let mut table = ResourceTable::new(ColumnSet::fallback(true));
        let mut other = ResourceTable::new(ColumnSet::fallback(true));
        let objects = vec![labeled("one", "web", "prod"), labeled("two", "db", "prod")];
        table.apply(vec![Delta::Reset(objects.clone())]);
        other.apply(vec![Delta::Reset(objects)]);
        table.set_label_filter("app=web").unwrap();
        assert_eq!(table.len(), 1);
        assert_eq!(other.len(), 2);
        let mut changed = (*labeled("two", "web", "prod")).clone();
        changed.metadata.resource_version = Some("2".into());
        table.apply(vec![Delta::Upsert(Arc::new(changed))]);
        assert_eq!(
            table.len(),
            2,
            "a live label update brings the row into view"
        );
        let mut changed = (*labeled("one", "db", "prod")).clone();
        changed.metadata.resource_version = Some("2".into());
        table.apply(vec![Delta::Upsert(Arc::new(changed))]);
        assert_eq!(table.key_at(0).unwrap().name, "two");
        table.reset(ColumnSet::fallback(true));
        table.apply_from(
            Some("default"),
            vec![Delta::Reset(vec![labeled("three", "db", "prod")])],
        );
        assert_eq!(
            table.len(),
            0,
            "changing namespace or relisting retains the label filter"
        );
        assert_eq!(table.label_filter(), "app=web");
        assert!(other.label_selector().is_empty());
    }

    #[test]
    fn claim_filters_combine_modes_scope_search_and_watch_updates() {
        let claim = |name: &str, phase: &str, class: &str, modes: Vec<&str>| {
            let mut object = (*named("default", name)).clone();
            object.data = serde_json::json!({"spec":{"volumeName":"pv-one","storageClassName":class,"accessModes":modes,"volumeMode":"Filesystem"},"status":{"phase":phase}});
            Arc::new(object)
        };
        let mut table = ResourceTable::new(ColumnSet::fallback(true));
        table.apply(vec![Delta::Reset(vec![
            claim(
                "one",
                "Bound",
                "fast",
                vec!["ReadWriteOnce", "ReadOnlyMany"],
            ),
            claim("two", "Pending", "slow", vec!["ReadWriteMany"]),
        ])]);
        table.set_field_filter(Field::ClaimStatus, Some("Bound".into()));
        table.set_field_filter(Field::StorageClass, Some("fast".into()));
        table.set_field_filter(Field::AccessMode, Some("ReadOnlyMany".into()));
        assert_eq!(table.len(), 1);
        assert_eq!(
            table.filter_values(Field::ClaimStatus),
            ["Bound", "Pending"]
        );
        table.set_filter("two");
        assert_eq!(table.len(), 0);
        table.set_filter("");
        let mut changed = (*claim("one", "Lost", "fast", vec!["ReadOnlyMany"])).clone();
        changed.metadata.resource_version = Some("new".into());
        table.apply(vec![Delta::Upsert(Arc::new(changed))]);
        assert_eq!(table.len(), 0);
        table.clear_field_filters();
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn secret_type_filter_is_exact_and_combines_with_name_search() {
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Secret", true));
        table.apply(vec![Delta::Reset(vec![
            secret("registry-main", Some("kubernetes.io/dockerconfigjson")),
            secret("registry-alt", Some("example.com/dockerconfigjson")),
            secret("service-token", Some("kubernetes.io/service-account-token")),
            secret("plain", None),
        ])]);

        assert_eq!(
            table.filter_values(Field::SecretType),
            [
                "Opaque",
                "example.com/dockerconfigjson",
                "kubernetes.io/dockerconfigjson",
                "kubernetes.io/service-account-token",
            ]
        );

        assert!(table.set_field_filter(
            Field::SecretType,
            Some("kubernetes.io/dockerconfigjson".into())
        ));
        assert_eq!(table.len(), 1);
        assert_eq!(table.key_at(0).unwrap().name, "registry-main");
        assert_eq!(table.total(), 4);

        table.set_filter("token");
        assert_eq!(table.len(), 0, "the name search also applies");
        table.set_filter("registry");
        assert_eq!(table.len(), 1);
        assert_eq!(table.key_at(0).unwrap().name, "registry-main");

        table.set_field_filter(Field::SecretType, Some("Opaque".into()));
        table.set_filter("");
        assert_eq!(table.key_at(0).unwrap().name, "plain");
        table.set_field_filter(Field::SecretType, None);
        assert_eq!(table.len(), 4);
    }

    /// Two namespaces watched at once, each listing in its own time. The
    /// second one's initial Reset must not take the first one's rows with it.
    #[test]
    fn one_namespaces_reset_leaves_the_others_alone() {
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));

        table.apply_from(
            Some("alpha"),
            vec![Delta::Reset(vec![named("alpha", "one")])],
        );
        table.apply_from(Some("beta"), vec![Delta::Reset(vec![named("beta", "two")])]);

        assert_eq!(table.total(), 2, "both namespaces are still in the table");

        // A re-list of one namespace -- a watch desync, say -- replaces that
        // namespace and nothing else.
        table.apply_from(
            Some("alpha"),
            vec![Delta::Reset(vec![named("alpha", "three")])],
        );

        let names: Vec<&str> = table.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, vec!["three", "two"]);
    }

    /// The cluster-wide watch is the only one feeding the table, so its Reset
    /// keeps meaning "replace everything".
    #[test]
    fn a_cluster_wide_reset_replaces_the_table() {
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));

        table.apply_from(None, vec![Delta::Reset(vec![named("alpha", "one")])]);
        table.apply_from(None, vec![Delta::Reset(vec![named("beta", "two")])]);

        let names: Vec<&str> = table.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, vec!["two"]);
    }

    #[test]
    fn partial_lists_track_each_scope_and_reconcile_only_after_completion() {
        let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));
        table.expect_scopes(&[Some("alpha".into()), Some("beta".into())]);
        table.apply_from(
            Some("alpha"),
            vec![Delta::Loading(true), Delta::Upsert(named("alpha", "old"))],
        );
        assert!(table.is_loading());
        assert_eq!(table.len(), 1);
        table.apply_from(
            Some("beta"),
            vec![Delta::Reset(vec![named("beta", "keep")])],
        );
        assert!(
            table.is_loading(),
            "one namespace must not finish another's pending pages"
        );
        table.apply_from(
            Some("alpha"),
            vec![
                Delta::Upsert(named("alpha", "current")),
                Delta::Loading(false),
            ],
        );
        assert!(!table.is_loading());
        assert_eq!(
            table.len(),
            3,
            "an interrupted list retains the usable rows"
        );
        table.apply_from(
            Some("alpha"),
            vec![
                Delta::Loading(true),
                Delta::Upsert(named("alpha", "current")),
            ],
        );
        assert!(table.is_loading());
        table.apply_from(
            Some("alpha"),
            vec![Delta::Reset(vec![named("alpha", "current")])],
        );
        assert!(!table.is_loading());
        assert_eq!(table.len(), 2);
        assert!(
            table
                .object(&beacon_kube::ObjectRef::new(Some("beta".into()), "keep"))
                .is_some()
        );
        assert!(
            table
                .object(&beacon_kube::ObjectRef::new(Some("alpha".into()), "old"))
                .is_none()
        );
        table.apply_from(Some("alpha"), vec![Delta::Reset(vec![])]);
        assert_eq!(
            table.len(),
            1,
            "empty snapshots still reconcile their namespace"
        );
    }

    /// The natural order is what `kubectl get -A` prints: namespace, then name.
    #[test]
    fn the_default_order_is_namespace_then_name() {
        let table = filled(40);
        let first = table.rows.first().expect("rows");
        let second = &table.rows[1];

        assert_eq!(first.namespace.as_deref(), Some("ns-00"));
        assert_eq!(first.name, "pod-00000");
        assert_eq!(second.name, "pod-00020", "same namespace, next name");
    }

    /// Filtering runs on every keystroke, over every object in the store. At
    /// M1's target size that is five thousand fuzzy matches between one frame
    /// and the next, so it has to stay a single pass that allocates nothing
    /// per row beyond the key it keeps.
    #[test]
    fn a_large_list_filters_on_every_keystroke() {
        let mut table = filled(5_000);

        // Typing out a name, one character at a time, the way the search box
        // delivers it.
        for query in ["p", "po", "pod", "pod-0", "pod-04", "pod-049", "pod-04990"] {
            assert!(table.set_filter(query), "{query:?} is a new query");
        }

        // Matching is fuzzy, so the survivors are not only the literal
        // substring matches -- but the best match is what leads, and that is
        // what makes the filter usable.
        assert_eq!(table.rows.first().expect("rows").name, "pod-04990");
        assert!(table.len() < 5_000, "the filter narrowed something");
        assert_eq!(table.total(), 5_000, "the store is untouched by filtering");

        assert!(
            !table.set_filter("pod-04990"),
            "the same query changes nothing"
        );

        table.set_filter("");
        assert_eq!(table.len(), 5_000);
    }

    /// A filter narrows the rows; it does not overrule a column the user chose
    /// to sort by.
    #[test]
    fn a_chosen_sort_survives_a_filter() {
        let mut table = filled(200);
        let restarts = table
            .columns
            .columns
            .iter()
            .position(|column| column.header == "Restarts")
            .expect("Restarts column");
        table.sort_by(restarts, ColumnSort::Ascending);
        table.set_filter("pod-001");

        assert!(table.len() < 200, "the filter narrowed something");

        // Restarts is `5000 - index`, so ascending by it means descending by
        // the index in the name. The filter decides which rows; the column
        // still decides their order.
        let indices: Vec<u32> = table
            .rows
            .iter()
            .map(|key| key.name.trim_start_matches("pod-").parse().expect("index"))
            .collect();
        assert!(
            indices.windows(2).all(|pair| pair[0] > pair[1]),
            "not ordered by the chosen column: {indices:?}"
        );
    }

    /// Sorting by a computed column resolves that column for every object, so
    /// this is the case that scales worst. M1 targets a 5,000-object list; the
    /// order has to be right at that size and the rebuild has to stay a single
    /// pass rather than resolving cells inside the comparator.
    #[test]
    fn a_large_list_sorts_by_a_computed_column() {
        let mut table = filled(5_000);
        assert_eq!(table.len(), 5_000);

        // Restarts is `5000 - index`.
        let restarts = table
            .columns
            .columns
            .iter()
            .position(|column| column.header == "Restarts")
            .expect("Restarts column");
        table.sort_by(restarts, ColumnSort::Ascending);
        assert_eq!(table.rows.first().expect("rows").name, "pod-04999");
        assert_eq!(table.rows.last().expect("rows").name, "pod-00000");

        table.sort_by(restarts, ColumnSort::Descending);
        assert_eq!(table.rows.first().expect("rows").name, "pod-00000");

        table.sort_by(restarts, ColumnSort::Default);
        assert_eq!(table.rows.first().expect("rows").name, "pod-00000");
        assert_eq!(
            table.rows.first().expect("rows").namespace.as_deref(),
            Some("ns-00")
        );
    }

    #[test]
    #[ignore = "performance benchmark; run with --ignored --nocapture"]
    fn bench_resource_table_10k_pods() {
        use std::hint::black_box;
        use std::time::Instant;

        let make_pods = |n: usize, total: usize, rv_offset: usize| -> Vec<Arc<DynamicObject>> {
            (0..n)
                .map(|i| {
                    let ns = format!("ns-{:02}", i % 25);
                    let restarts = (total - i) as i64;
                    let phase = match i % 20 {
                        0 => "Pending",
                        1 => "Failed",
                        _ => "Running",
                    };
                    let mut object = DynamicObject::new(&format!("pod-{i:05}"), &resources::pod())
                        .within(&ns)
                        .data(serde_json::json!({
                            "spec": {
                                "nodeName": format!("node-{:02}", i % 50),
                                "containers": [
                                    { "name": "app" },
                                    { "name": "sidecar" }
                                ]
                            },
                            "status": {
                                "phase": phase,
                                "podIP": format!("10.244.{}.{}", (i / 250) % 255, i % 250 + 1),
                                "containerStatuses": [
                                    {
                                        "name": "app",
                                        "ready": phase == "Running",
                                        "restartCount": restarts,
                                        "state": { "running": {} }
                                    },
                                    {
                                        "name": "sidecar",
                                        "ready": true,
                                        "restartCount": 0,
                                        "state": { "running": {} }
                                    }
                                ]
                            }
                        }));
                    object.metadata.uid = Some(format!("uid-{i:05}"));
                    object.metadata.resource_version = Some((1_000 + i + rv_offset).to_string());
                    object.metadata.labels = Some(BTreeMap::from([
                        (
                            "app".into(),
                            if i.is_multiple_of(4) { "web" } else { "worker" }.into(),
                        ),
                        (
                            "env".into(),
                            if i.is_multiple_of(2) {
                                "prod"
                            } else {
                                "staging"
                            }
                            .into(),
                        ),
                    ]));
                    Arc::new(object)
                })
                .collect()
        };

        for count in [5_000usize, 10_000usize] {
            let pods = make_pods(count, count, 0);
            let mut table = ResourceTable::new(ColumnSet::for_kind("", "Pod", true));

            let t0 = Instant::now();
            table.apply(vec![Delta::Reset(pods)]);
            let reset_ms = t0.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(table.len(), count);

            let updates: Vec<Delta> = make_pods(200, count, 50_000)
                .into_iter()
                .map(Delta::Upsert)
                .collect();
            let t1 = Instant::now();
            table.apply(updates);
            let batch_200_ms = t1.elapsed().as_secs_f64() * 1_000.0;

            let restarts_col = table
                .columns
                .columns
                .iter()
                .position(|c| c.header == "Restarts")
                .expect("Restarts column");

            let t2 = Instant::now();
            table.sort_by(restarts_col, ColumnSort::Ascending);
            let sort_cold_ms = t2.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(
                table.rows.first().unwrap().name,
                format!("pod-{:05}", count - 1)
            );

            let t3 = Instant::now();
            table.sort_by(restarts_col, ColumnSort::Descending);
            let sort_warm_ms = t3.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(table.rows.first().unwrap().name, "pod-00000");

            table.sort_by(restarts_col, ColumnSort::Default);

            let queries = ["p", "po", "pod", "pod-0", "pod-04", "pod-04990"];
            let t4 = Instant::now();
            for query in queries {
                table.set_filter(query);
            }
            let fuzzy_total_ms = t4.elapsed().as_secs_f64() * 1_000.0;
            let fuzzy_avg_ms = fuzzy_total_ms / queries.len() as f64;
            assert_eq!(table.rows.first().unwrap().name, "pod-04990");
            table.set_filter("");

            let t5 = Instant::now();
            table.set_label_filter("app=web,env=prod").unwrap();
            table.set_field_filter(Field::PodStatus, Some("Running".into()));
            let facet_ms = t5.elapsed().as_secs_f64() * 1_000.0;
            assert!(!table.is_empty() && table.len() < count);
            black_box(table.len());

            println!(
                "[beacon-ui::table] pods={count} reset={reset_ms:.2}ms \
                 batch_200_upserts={batch_200_ms:.2}ms sort_restarts_cold={sort_cold_ms:.2}ms \
                 sort_restarts_warm={sort_warm_ms:.2}ms fuzzy_avg={fuzzy_avg_ms:.2}ms \
                 label_and_status_filter={facet_ms:.2}ms",
            );
        }
    }
}
