//! Runtime application icons. Never modify the signed bundle or installed shortcuts.
use crate::settings;
use gpui_kit::{App, Image, ImageFormat};
use image::{ImageFormat as Format, ImageReader, Limits, imageops};
use serde::{Deserialize, Serialize};
use std::{
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Choice {
    Dusk,
    Tide,
    Sunrise,
    Custom,
    #[default]
    #[serde(other)]
    Original,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub selected: Choice,
    custom_id: Option<u64>,
    #[serde(skip)]
    custom: Option<Arc<Image>>,
}

fn png(bytes: Vec<u8>) -> Arc<Image> {
    Arc::new(Image::from_bytes(ImageFormat::Png, bytes))
}

impl Settings {
    pub fn preview(&self, choice: Choice) -> Option<Arc<Image>> {
        static ORIGINAL: LazyLock<Arc<Image>> =
            LazyLock::new(|| png(include_bytes!("../../../assets/app-icon/icon-256.png").to_vec()));
        static DUSK: LazyLock<Arc<Image>> = LazyLock::new(|| {
            png(include_bytes!("../../../assets/app-icon/presets/dusk.png").to_vec())
        });
        static TIDE: LazyLock<Arc<Image>> = LazyLock::new(|| {
            png(include_bytes!("../../../assets/app-icon/presets/tide.png").to_vec())
        });
        static SUNRISE: LazyLock<Arc<Image>> = LazyLock::new(|| {
            png(include_bytes!("../../../assets/app-icon/presets/sunrise.png").to_vec())
        });
        Some(match choice {
            Choice::Original => ORIGINAL.clone(),
            Choice::Dusk => DUSK.clone(),
            Choice::Tide => TIDE.clone(),
            Choice::Sunrise => SUNRISE.clone(),
            Choice::Custom => self.custom.clone()?,
        })
    }

    pub fn image(&self) -> Arc<Image> {
        self.preview(self.selected)
            .unwrap_or_else(|| self.preview(Choice::Original).unwrap())
    }

    pub fn set_custom(&mut self, image: Arc<Image>) {
        self.custom_id = Some(image.id());
        self.custom = Some(image);
        self.selected = Choice::Custom;
    }

    pub fn clear_custom(&mut self) {
        self.custom = None;
        self.custom_id = None;
        if self.selected == Choice::Custom {
            self.selected = Choice::Original;
        }
    }

    fn path(&self, directory: &Path) -> Option<PathBuf> {
        Some(
            directory
                .join("icons")
                .join(format!("app-{:016x}.png", self.custom_id?)),
        )
    }

    pub fn restore(&mut self, directory: &Path) {
        self.custom = self
            .path(directory)
            .and_then(|path| read_image(&path, true).ok());
        if self.custom.is_none() {
            self.clear_custom();
        }
    }

    // A replacement gets its own filename so a failed settings write leaves
    // the previously selected file intact.
    pub fn persist(&self, directory: &Path, previous: &Self) -> Result<(), String> {
        if self.custom_id != previous.custom_id
            && let (Some(path), Some(image)) = (self.path(directory), &self.custom)
        {
            std::fs::create_dir_all(directory.join("icons")).map_err(|e| e.to_string())?;
            settings::atomic_write(&path, &image.bytes)?;
        }
        Ok(())
    }

    pub fn remove_superseded_copy(&self, directory: &Path, previous: &Self) {
        if self.custom_id != previous.custom_id
            && let Some(path) = previous.path(directory)
            && let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "could not remove previous app icon");
        }
    }
}

pub(crate) const INVALID: &str =
    "Choose a PNG, JPEG, WebP or ICO image up to 8 MB and 4096 × 4096 pixels.";

pub(crate) fn import(path: &Path) -> Result<Arc<Image>, &'static str> {
    read_image(path, false).map_err(|_| INVALID)
}

// The ICO decoder only accepts RGBA PNG frames. For RGB and palette PNGs
// decode the largest embedded PNG directly, with the same resource limits.
fn embedded_png(bytes: &[u8]) -> Option<&[u8]> {
    let count = u16::from_le_bytes(bytes.get(4..6)?.try_into().ok()?) as usize;
    let entry = bytes
        .get(6..6 + count * 16)?
        .as_chunks::<16>()
        .0
        .iter()
        .max_by_key(|e| {
            let size = |n: u8| if n == 0 { 256 } else { u32::from(n) };
            size(e[0]) * size(e[1])
        })?;
    let len = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
    let start = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
    let data = bytes.get(start..start.checked_add(len)?)?;
    (image::guess_format(data).ok()? == Format::Png).then_some(data)
}

fn read_image(path: &Path, saved: bool) -> anyhow::Result<Arc<Image>> {
    const MAX: u64 = 8 * 1024 * 1024;
    let file = std::fs::File::open(path)?;
    anyhow::ensure!(file.metadata()?.is_file(), "not a file");
    let mut bytes = Vec::new();
    file.take(MAX + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= MAX, "file too large");
    let format = image::guess_format(&bytes)?;
    anyhow::ensure!(
        matches!(
            format,
            Format::Png | Format::Jpeg | Format::WebP | Format::Ico
        ),
        "unsupported image"
    );
    let mut reader = if format == Format::Ico
        && let Some(frame) = embedded_png(&bytes)
    {
        ImageReader::with_format(Cursor::new(frame), Format::Png)
    } else {
        ImageReader::with_format(Cursor::new(bytes.as_slice()), format)
    };
    let mut limits = Limits::default();
    let limit = if saved { 256 } else { 4096 };
    limits.max_image_width = Some(limit);
    limits.max_image_height = Some(limit);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode()?;
    if saved {
        anyhow::ensure!(
            format == Format::Png && decoded.width() == 256 && decoded.height() == 256,
            "invalid saved icon"
        );
        return Ok(png(bytes));
    }

    Ok(png(square_png(decoded, 256)?))
}

// Preserve the whole image, padding non-square artwork with transparency.
fn square_png(decoded: image::DynamicImage, extent: u32) -> image::ImageResult<Vec<u8>> {
    let scaled = decoded
        .resize(extent, extent, imageops::FilterType::Lanczos3)
        .into_rgba8();
    let mut square = image::RgbaImage::new(256, 256);
    imageops::overlay(
        &mut square,
        &scaled,
        (256 - scaled.width()) as i64 / 2,
        (256 - scaled.height()) as i64 / 2,
    );
    let mut output = Cursor::new(Vec::new());
    square.write_to(&mut output, Format::Png)?;
    Ok(output.into_inner())
}

#[cfg(any(target_os = "macos", test))]
fn dock_icon_png(bytes: &[u8]) -> image::ImageResult<Vec<u8>> {
    // Match the 824/1024 tile in assets/app-icon/beacon-macos.svg.
    // Only the Dock gets this inset. Stored icons and previews stay full size.
    let decoded = image::load_from_memory_with_format(bytes, Format::Png)?;
    square_png(decoded, 206)
}

pub(crate) fn init(cx: &mut App) {
    #[cfg(any(windows, target_os = "linux"))]
    cx.observe_new::<gpui_kit::component::Root>(|_, window, cx| {
        if let Some(window) = window
            && let Some(icon) = cx.try_global::<native::Icon>()
        {
            icon.install(window);
        }
    })
    .detach();
    if cfg!(windows)
        || settings::store(cx).read(cx).preferences.app_icon.selected != Choice::Original
    {
        apply(cx);
    }
}

pub(crate) fn apply(cx: &mut App) {
    let current = &settings::store(cx).read(cx).preferences.app_icon;
    // Windows may keep showing the last taskbar image when WM_SETICON clears
    // a handle. Install the original artwork explicitly, just like a preset.
    #[cfg(windows)]
    let icon = native::Icon::new(current);
    #[cfg(not(windows))]
    let image = (current.selected != Choice::Original).then(|| current.image());
    #[cfg(target_os = "linux")]
    let icon = native::Icon::new(image.as_deref());
    #[cfg(target_os = "macos")]
    {
        use objc2::{AnyThread, MainThreadMarker};
        use objc2_app_kit::{NSApplication, NSImage};
        use objc2_foundation::NSData;
        if let Some(main) = MainThreadMarker::new() {
            let icon = image.and_then(|image| {
                let bytes = dock_icon_png(&image.bytes)
                    .inspect_err(|error| tracing::warn!(%error, "could not prepare Dock icon"))
                    .ok()?;
                NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&bytes))
            });
            // SAFETY: AppKit runs on the main thread. Passing nil restores the bundle icon.
            unsafe {
                NSApplication::sharedApplication(main).setApplicationIconImage(icon.as_deref())
            };
        }
    }
    #[cfg(any(windows, target_os = "linux"))]
    cx.defer(move |cx| {
        // The settings window is borrowed until the save callback returns.
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, _| icon.install(window));
        }
        // Keep native handles alive until all windows have switched.
        cx.set_global(icon);
    });
}

#[cfg(windows)]
#[path = "app_icon/windows.rs"]
mod native;
#[cfg(target_os = "linux")]
#[path = "app_icon/linux.rs"]
mod native;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_distinct_square_pngs() {
        let mut ids = std::collections::HashSet::new();
        for choice in [
            Choice::Original,
            Choice::Dusk,
            Choice::Tide,
            Choice::Sunrise,
        ] {
            let image = Settings::default().preview(choice).unwrap();
            let decoded = image::load_from_memory_with_format(&image.bytes, Format::Png).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (256, 256));
            assert!(ids.insert(image.id()));
        }
    }

    #[test]
    fn dock_icons_match_the_bundled_icon_margins() {
        let mut settings = Settings::default();
        let custom = image::RgbImage::from_pixel(256, 256, image::Rgb([100, 150, 180]));
        settings.set_custom(png(square_png(custom.into(), 256).unwrap()));
        for choice in [Choice::Dusk, Choice::Tide, Choice::Sunrise, Choice::Custom] {
            let source = settings.preview(choice).unwrap();
            let bytes = dock_icon_png(&source.bytes).unwrap();
            let icon = image::load_from_memory_with_format(&bytes, Format::Png)
                .unwrap()
                .into_rgba8();
            assert_eq!(icon.dimensions(), (256, 256));
            for (x, y, pixel) in icon.enumerate_pixels() {
                if !(25..231).contains(&x) || !(25..231).contains(&y) {
                    assert_eq!(pixel[3], 0, "{choice:?} at ({x}, {y})");
                }
            }
            for (x, y) in [(25, 128), (230, 128), (128, 25), (128, 230)] {
                assert!(icon.get_pixel(x, y)[3] > 0, "{choice:?} at ({x}, {y})");
            }
        }
    }

    #[test]
    fn import_normalizes_formats_and_preserves_aspect_ratio() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("icon");
        let original = image::RgbImage::from_pixel(32, 16, image::Rgb([100, 150, 180]));
        for format in [Format::Png, Format::Jpeg, Format::WebP, Format::Ico] {
            original.save_with_format(&file, format).unwrap();
            let normalized = import(&file).unwrap_or_else(|error| panic!("{format:?}: {error}"));
            let rgba = image::load_from_memory_with_format(&normalized.bytes, Format::Png)
                .unwrap()
                .into_rgba8();
            assert_eq!(rgba.dimensions(), (256, 256));
            assert_eq!(rgba.get_pixel(128, 63)[3], 0);
            assert_eq!(rgba.get_pixel(128, 64)[3], 255);
            assert_eq!(rgba.get_pixel(128, 191)[3], 255);
            assert_eq!(rgba.get_pixel(128, 192)[3], 0);
        }
    }

    #[test]
    fn invalid_or_oversized_images_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("icon.png");
        std::fs::write(&file, b"invalid").unwrap();
        assert!(import(&file).is_err());
        image::RgbImage::new(4097, 1).save(&file).unwrap();
        assert!(import(&file).is_err());
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(8 * 1024 * 1024 + 1)
            .unwrap();
        assert!(import(&file).is_err());
    }

    #[test]
    fn custom_icon_survives_switching_presets_and_missing_files_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut icon = Settings::default();
        let image = icon.preview(Choice::Tide).unwrap();
        icon.set_custom(image.clone());
        icon.selected = Choice::Dusk;
        icon.persist(dir.path(), &Settings::default()).unwrap();
        let mut restored: Settings =
            serde_json::from_value(serde_json::to_value(&icon).unwrap()).unwrap();
        restored.restore(dir.path());
        assert_eq!(restored.selected, Choice::Dusk);
        restored.selected = Choice::Custom;
        assert_eq!(restored.image(), image);
        std::fs::remove_file(restored.path(dir.path()).unwrap()).unwrap();
        restored.restore(dir.path());
        assert_eq!(restored, Settings::default());
    }
}
