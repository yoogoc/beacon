//! Application icons bundled with the binary; no external files are needed.
use crate::catalog::{Category, Section};
use gpui_kit::component::{Icon, IconName};
use gpui_kit::{AssetSource, SharedString};
use std::borrow::Cow;

gpui_kit::assets::icon_assets!(
    SettingsAssets,
    [
        Paintbrush,
        Download,
        ShipWheel,
        Unplug,
        ChartNoAxesCombined,
        RadioTower,
        SlidersHorizontal,
        RotateCcw,
        Upload,
        Activity,
        Hexagon,
        Menu,
        X,
        Tags,
        Shapes,
        Layers,
        Columns3,
        Columns2,
        ArrowLeftRight,
        ArrowRightLeft,
        CircleAlert,
        GripVertical,
        Bookmark,
        Logs,
        Database,
        ShieldCheck,
        CircleCheck,
        CircleX,
        Trash,
        FolderPlus,
        Pencil,
        Lock,
        Link,
        FileCode,
        GitCompareArrows,
        List,
        FileArchive,
        Files,
        FileKey,
        ClipboardPaste,
        Pin,
        ListFilter,
        TextWrap,
        Unlink,
        PanelLeft,
        LayoutDashboard,
        Server,
        Box,
        Cpu,
        MemoryStick,
        Terminal,
        TextCursorInput,
        Circle,
        Workflow,
        CalendarCheck,
        LockOpen,
        Send,
    ]
);

/// The default component icons plus those used by settings and resource tools.
pub struct Assets;
impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some(icon) = SettingsAssets.load(path)? {
            return Ok(Some(icon));
        }
        gpui_kit::assets::Assets.load(path)
    }
    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(SettingsAssets.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

pub(crate) fn kubernetes() -> Icon {
    Icon::default().data(include_bytes!("../assets/kubernetes.svg"))
}

pub(crate) fn section(grouping: &Section) -> Icon {
    match grouping {
        Section::Builtin(Category::Cluster) => {
            Icon::default().data(include_bytes!("../assets/server.svg"))
        }
        Section::Builtin(Category::Workloads) => {
            Icon::default().data(include_bytes!("../assets/boxes.svg"))
        }
        Section::Builtin(Category::ArgoCd) => {
            Icon::new(gpui_kit::assets::IconName::GitCompareArrows)
        }
        Section::Builtin(Category::ArgoWorkflows) => workflow(),
        Section::Builtin(Category::Config) => Icon::new(IconName::Settings),
        Section::Builtin(Category::Network) => Icon::new(IconName::Network),
        Section::Builtin(Category::Storage) => {
            Icon::default().data(include_bytes!("../assets/database.svg"))
        }
        Section::Builtin(Category::AccessControl) => {
            Icon::default().data(include_bytes!("../assets/shield.svg"))
        }
        Section::Builtin(Category::Other) => {
            Icon::default().data(include_bytes!("../assets/layers.svg"))
        }
        Section::Group(group) => match group.as_ref() {
            "authentication.k8s.io" | "authorization.k8s.io" => {
                section(&Section::Builtin(Category::AccessControl))
            }
            "flowcontrol.apiserver.k8s.io" => section(&Section::Builtin(Category::Network)),
            "metrics.k8s.io" => Icon::new(IconName::ChartPie),
            _ if grouping.is_custom_group() => custom(),
            _ => section(&Section::Builtin(Category::Other)),
        },
    }
}

pub(crate) fn custom() -> Icon {
    Icon::default().data(include_bytes!("../assets/puzzle.svg"))
}
pub(crate) fn tools() -> Icon {
    Icon::default().data(include_bytes!("../assets/wrench.svg"))
}

pub(crate) fn workflow() -> Icon {
    Icon::default().data(include_bytes!("../assets/workflow.svg"))
}

pub(crate) fn resource(group: &str, kind: &str) -> Icon {
    if beacon_kube::argocd::rank(group, kind).is_some() {
        return section(&Section::Builtin(Category::ArgoCd));
    }
    if beacon_kube::argo::rank(group, kind).is_some() {
        return workflow();
    }
    let category = match (group, kind) {
        ("", "Pod" | "ReplicationController" | "PodTemplate") | ("apps", _) | ("batch", _) => {
            Category::Workloads
        }
        ("", "Node" | "Namespace" | "Event") => Category::Cluster,
        ("", "Service" | "Endpoints") | ("networking.k8s.io", _) => Category::Network,
        ("", "PersistentVolume" | "PersistentVolumeClaim") | ("storage.k8s.io", _) => {
            Category::Storage
        }
        ("", "ConfigMap" | "Secret") => Category::Config,
        ("", "ServiceAccount") | ("rbac.authorization.k8s.io", _) => Category::AccessControl,
        _ => return custom(),
    };
    section(&Section::Builtin(category))
}

pub(crate) fn overview(title: &str) -> Icon {
    match title {
        "Execution" | "Template graph" | "Templates" | "Child nodes" => workflow(),
        "Containers" | "Pod template" | "Runtime" | "Replicas & rollout" => {
            section(&Section::Builtin(Category::Workloads))
        }
        "Networking" | "Ports" | "Routing" | "Default backend" => {
            section(&Section::Builtin(Category::Network))
        }
        "Storage" | "Capacity & allocatable" => section(&Section::Builtin(Category::Storage)),
        "Configuration" | "Secret" | "Data keys" => section(&Section::Builtin(Category::Config)),
        "System" => section(&Section::Builtin(Category::Cluster)),
        _ => Icon::new(IconName::Info),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referenced_icons_are_available_from_the_application_bundle() {
        use gpui_kit::assets::IconName as Glyph;
        use std::{
            collections::{BTreeMap, BTreeSet},
            path::Path,
        };

        fn sources(directory: &Path, output: &mut String) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, output);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    output.push_str(&std::fs::read_to_string(path).unwrap());
                    output.push('\n');
                }
            }
        }

        // The enum includes the full upstream catalog, while Assets embeds a
        // smaller selection. Compilation alone cannot detect a missing SVG.
        let mut source = String::new();
        sources(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut source,
        );
        let used: BTreeSet<_> = regex::Regex::new(r"\bIconName::(\w+)")
            .unwrap()
            .captures_iter(&source)
            .map(|capture| capture[1].to_owned())
            .collect();
        assert!(!used.is_empty());
        let icons: BTreeMap<_, _> = Glyph::ALL
            .iter()
            .map(|icon| (format!("{icon:?}"), *icon))
            .collect();

        let paths = Assets.list("icons/").unwrap();
        for name in used {
            let icon = icons
                .get(&name)
                .unwrap_or_else(|| panic!("unknown referenced icon: {name}"));
            let path = icon.path();
            let data = Assets.load(&path).unwrap().unwrap_or_else(|| {
                panic!("missing application icon: {path}");
            });
            assert!(
                std::str::from_utf8(&data).unwrap().contains("<svg"),
                "{path}"
            );
            assert!(paths.contains(&path), "unlisted application icon: {path}");
        }
    }
}
