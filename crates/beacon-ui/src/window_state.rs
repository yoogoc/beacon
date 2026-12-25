//! Main-window placement, kept separate from editable application preferences.
#[cfg(target_os = "macos")]
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui_kit::{component::TitleBar, *};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

thread_local! {
    /// Reuse the placement loaded for `main_window_options` across
    /// `restore_main_window` and `track` so startup reads `window-state.json`
    /// once instead of three times.
    static STARTUP_PLACEMENT: RefCell<Option<(PathBuf, Placement)>> = const { RefCell::new(None) };
}

fn load_cached(path: &Path, consume: bool) -> Placement {
    STARTUP_PLACEMENT.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some((cached_path, placement)) = slot.as_ref()
            && cached_path == path
        {
            return if consume {
                slot.take().unwrap().1
            } else {
                placement.clone()
            };
        }
        let placement = Placement::load(path);
        if !consume {
            *slot = Some((path.to_path_buf(), placement.clone()));
        }
        placement
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Windowed,
    Maximized,
    Fullscreen,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Placement {
    mode: Mode,
    /// Keep the ordinary window's size even while maximized or fullscreen.
    width: f32,
    height: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    y: Option<f32>,
    /// AppKit distinguishes Zoom, Fill, and their restore frames. A size and
    /// a boolean cannot represent all of those states reliably.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_state: Option<String>,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            mode: Mode::Windowed,
            width: 1280.,
            height: 800.,
            x: None,
            y: None,
            native_state: None,
        }
    }
}

impl Placement {
    fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|state| {
                state.width.is_finite()
                    && state.height.is_finite()
                    && state.width > 0.
                    && state.height > 0.
            })
            .unwrap_or_default()
    }

    fn record(&mut self, reported: WindowBounds, maximized: bool, fullscreen: bool) {
        let next = if fullscreen || matches!(reported, WindowBounds::Fullscreen(_)) {
            Mode::Fullscreen
        } else if maximized || matches!(reported, WindowBounds::Maximized(_)) {
            Mode::Maximized
        } else {
            Mode::Windowed
        };
        // macOS reports Windowed bounds while zoomed. Do not mistake those
        // enlarged bounds for the size to restore when leaving maximization.
        let restore = match reported {
            WindowBounds::Windowed(bounds) if next == Mode::Windowed => Some(bounds),
            WindowBounds::Maximized(bounds) => Some(bounds),
            WindowBounds::Fullscreen(bounds) if self.mode == Mode::Windowed => Some(bounds),
            _ => None,
        };
        if let Some(bounds) = restore {
            self.width = bounds.size.width.as_f32();
            self.height = bounds.size.height.as_f32();
            self.x = Some(bounds.origin.x.as_f32());
            self.y = Some(bounds.origin.y.as_f32());
        }
        self.mode = next;
    }

    fn bounds(&self, cx: &App) -> WindowBounds {
        let display_size = cx
            .primary_display()
            .map(|display| display.visible_bounds().size)
            .unwrap_or(size(px(1280.), px(800.)));
        // A previously attached, larger monitor may no longer be available.
        let restored_size = size(
            px(self.width.max(720.)).min(display_size.width),
            px(self.height.max(480.)).min(display_size.height),
        );
        #[cfg(target_os = "macos")]
        let restored_size = {
            if self.native_state().is_some() {
                // Restoring the AppKit archive below already restores its
                // maximized frame. Calling zoom as well would toggle it back.
                return WindowBounds::Windowed(Bounds::centered(None, restored_size, cx));
            }
            if self.mode == Mode::Maximized
                && restored_size.width >= display_size.width - px(32.)
                && restored_size.height >= display_size.height - px(48.)
            {
                // Migrate old records whose "ordinary" size was nearly the
                // screen size. AppKit can consider such a new window zoomed
                // already, so zoom: would shrink it instead of maximizing it.
                size(
                    (display_size.width * 0.8)
                        .max(px(720.))
                        .min(display_size.width),
                    (display_size.height * 0.8)
                        .max(px(480.))
                        .min(display_size.height),
                )
            } else {
                restored_size
            }
        };
        let bounds = self
            .restored_bounds(restored_size, cx)
            .unwrap_or_else(|| Bounds::centered(None, restored_size, cx));
        match self.mode {
            Mode::Windowed => WindowBounds::Windowed(bounds),
            Mode::Maximized => WindowBounds::Maximized(bounds),
            Mode::Fullscreen => WindowBounds::Fullscreen(bounds),
        }
    }

    fn restored_bounds(&self, restored_size: Size<Pixels>, cx: &App) -> Option<Bounds<Pixels>> {
        let (Some(x), Some(y)) = (self.x, self.y) else {
            return None;
        };
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let candidate = Bounds::new(point(px(x), px(y)), restored_size);
        let display = cx
            .displays()
            .into_iter()
            .find(|display| display.visible_bounds().intersects(&candidate))?;
        let visible = display.visible_bounds();
        let clamped_size = size(
            restored_size.width.min(visible.size.width),
            restored_size.height.min(visible.size.height),
        );
        let max_x = (visible.right() - clamped_size.width).max(visible.left());
        let max_y = (visible.bottom() - clamped_size.height).max(visible.top());
        Some(Bounds::new(
            point(
                candidate.origin.x.max(visible.left()).min(max_x),
                candidate.origin.y.max(visible.top()).min(max_y),
            ),
            clamped_size,
        ))
    }

    #[cfg(target_os = "macos")]
    fn native_state(&self) -> Option<Vec<u8>> {
        if self.mode == Mode::Fullscreen {
            return None;
        }
        let encoded = self.native_state.as_ref()?;
        if encoded.len() > 1024 * 1024 {
            return None;
        }
        let bytes = STANDARD.decode(encoded).ok()?;
        bytes.starts_with(b"bplist00").then_some(bytes)
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(path.parent().ok_or("No window state directory.")?)
            .map_err(|error| error.to_string())?;
        crate::settings::atomic_write(path, &bytes)
    }
}

pub(crate) const WORKSPACE_BAR_HEIGHT: Pixels = px(44.);

/// Main and detached workspaces share a taller caption than utility windows.
pub(crate) fn workspace_window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            traffic_light_position: Some(point(px(14.), (WORKSPACE_BAR_HEIGHT - px(14.)) / 2.)),
            ..TitleBar::title_bar_options()
        }),
        ..TitleBar::window_options()
    }
}

/// Restore the main window's last mode and its ordinary size.
pub fn main_window_options(cx: &App) -> WindowOptions {
    let path = crate::settings::store(cx)
        .read(cx)
        .directory
        .join("window-state.json");
    let placement = Placement::load(&path);
    STARTUP_PLACEMENT.with(|slot| {
        *slot.borrow_mut() = Some((path, placement.clone()));
    });
    WindowOptions {
        window_bounds: Some(placement.bounds(cx)),
        window_min_size: Some(size(px(720.), px(480.))),
        ..workspace_window_options()
    }
}

/// Apply AppKit's saved Zoom/Fill state once, without a second zoom toggle.
pub fn restore_main_window(window: &mut Window, cx: &App) {
    #[cfg(target_os = "macos")]
    {
        let path = crate::settings::store(cx)
            .read(cx)
            .directory
            .join("window-state.json");
        if let Some(state) = load_cached(&path, false).native_state() {
            window.restore_native_window_state(&state);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, cx);
}

/// Only the main workspace registers these observers. Detached resource and
/// settings windows must never overwrite its placement.
pub(crate) fn track<T: 'static>(window: &mut Window, cx: &mut Context<T>) -> Vec<Subscription> {
    let path = crate::settings::store(cx)
        .read(cx)
        .directory
        .join("window-state.json");
    let placement = Rc::new(RefCell::new(load_cached(&path, true)));
    let observed = placement.clone();
    let debounced_path = path.clone();
    let pending_save: Rc<RefCell<Option<Task<()>>>> = Rc::new(RefCell::new(None));
    let bounds = cx.observe_window_bounds(window, move |_, window, cx| {
        observed.borrow_mut().record(
            window.window_bounds(),
            window.is_maximized(),
            window.is_fullscreen(),
        );
        let snapshot = observed.borrow().clone();
        let save_path = debounced_path.clone();
        let slot = pending_save.clone();
        *slot.borrow_mut() = Some(cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = snapshot.save(&save_path) {
                        tracing::warn!(%error, "could not save main window state");
                    }
                })
                .await;
        }));
    });
    let handle = window.window_handle();
    let quit = cx.on_app_quit(move |_, cx| {
        // Read once more before GPUI removes the windows. This also covers
        // quitting immediately after a resize or an updater-triggered restart.
        let _ = handle.update(cx, |_, window, _| {
            placement.borrow_mut().record(
                window.window_bounds(),
                window.is_maximized(),
                window.is_fullscreen(),
            );
            #[cfg(target_os = "macos")]
            {
                placement.borrow_mut().native_state = window
                    .native_window_state()
                    .map(|bytes| STANDARD.encode(bytes));
            }
        });
        let placement = placement.borrow().clone();
        let path = path.clone();
        if let Err(error) = placement.save(&path) {
            tracing::warn!(%error, "could not save main window state");
        }
        Task::ready(())
    });
    vec![bounds, quit]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(20.), px(40.)), size(px(width), px(height)))
    }

    #[::core::prelude::v1::test]
    fn macos_zoom_keeps_ordinary_size_and_unmaximize_resets_mode() {
        let mut state = Placement::default();
        state.record(WindowBounds::Windowed(bounds(1000., 700.)), false, false);
        state.record(WindowBounds::Windowed(bounds(1920., 1080.)), true, false);
        assert_eq!(state.mode, Mode::Maximized);
        assert_eq!((state.width, state.height), (1000., 700.));
        state.record(WindowBounds::Windowed(bounds(1000., 700.)), false, false);
        assert_eq!(state.mode, Mode::Windowed);
    }

    #[::core::prelude::v1::test]
    fn native_restore_bounds_and_fullscreen_preserve_windowed_size() {
        let mut state = Placement::default();
        state.record(WindowBounds::Maximized(bounds(1100., 750.)), true, false);
        state.record(WindowBounds::Fullscreen(bounds(1920., 1080.)), false, true);
        assert_eq!(state.mode, Mode::Fullscreen);
        assert_eq!((state.width, state.height), (1100., 750.));
        state.record(WindowBounds::Maximized(bounds(1100., 750.)), true, false);
        assert_eq!(state.mode, Mode::Maximized);
    }

    #[cfg(all(target_os = "macos", feature = "ui-tests"))]
    #[::core::prelude::v1::test]
    fn native_archive_restoration_does_not_schedule_a_second_zoom() {
        let cx = crate::feature_test_support::context();
        let state = Placement {
            mode: Mode::Maximized,
            native_state: Some(STANDARD.encode(b"bplist00native-window-state")),
            ..Default::default()
        };
        cx.read(|cx| assert!(matches!(state.bounds(cx), WindowBounds::Windowed(_))));
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("window-state.json");
        state.save(&path).unwrap();
        assert_eq!(Placement::load(&path), state);
    }

    #[cfg(all(target_os = "macos", feature = "ui-tests"))]
    #[::core::prelude::v1::test]
    fn legacy_near_maximized_records_start_unzoomed_before_the_native_zoom() {
        let cx = crate::feature_test_support::context();
        cx.read(|cx| {
            let available = cx.primary_display().unwrap().visible_bounds().size;
            for native_state in [None, Some("broken archive".to_owned())] {
                let state = Placement {
                    mode: Mode::Maximized,
                    width: available.width.as_f32() - 2.,
                    height: available.height.as_f32() - 10.,
                    native_state,
                    ..Default::default()
                };
                let WindowBounds::Maximized(bounds) = state.bounds(cx) else {
                    panic!("legacy records must still request native maximization");
                };
                assert!(bounds.size.width < available.width - px(32.));
                assert!(bounds.size.height < available.height - px(48.));
            }
        });
    }

    #[::core::prelude::v1::test]
    fn placement_round_trips_and_invalid_files_fall_back() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/window-state.json");
        assert_eq!(Placement::load(&path), Placement::default());
        let state = Placement {
            mode: Mode::Maximized,
            width: 1100.,
            height: 750.,
            x: Some(120.),
            y: Some(80.),
            native_state: None,
        };
        state.save(&path).unwrap();
        assert_eq!(Placement::load(&path), state);
        for invalid in ["{", r#"{"mode":"maximized","width":0,"height":800}"#] {
            std::fs::write(&path, invalid).unwrap();
            assert_eq!(Placement::load(&path), Placement::default());
        }
    }
}
