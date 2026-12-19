use gpui_kit::{Global, Image, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::{
    connection::Connection as _,
    protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode},
    wrapper::ConnectionExt as _,
};

pub(super) struct Icon(Option<Vec<u32>>);
impl Global for Icon {}

impl Icon {
    pub fn new(image: Option<&Image>) -> Self {
        Self(image.map(|image| {
            // _NET_WM_ICON uses 32-bit ARGB, prefixed by width and height.
            // 128px fits the standard X11 maximum request size.
            let rgba = image::load_from_memory(&image.bytes)
                .expect("validated icon")
                .thumbnail(128, 128)
                .into_rgba8();
            let mut data = vec![rgba.width(), rgba.height()];
            data.extend(
                rgba.pixels()
                    .map(|p| u32::from_be_bytes([p[3], p[0], p[1], p[2]])),
            );
            data
        }))
    }

    pub fn install(&self, window: &Window) {
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let id = match handle.as_raw() {
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            RawWindowHandle::Xlib(handle) => handle.window as u32,
            _ => return,
        };
        if let Err(error) = self.set_property(id) {
            tracing::warn!(%error, "could not set X11 window icon");
        }
    }

    fn set_property(&self, id: u32) -> anyhow::Result<()> {
        let (connection, _) = x11rb::connect(None)?;
        let atom = connection
            .intern_atom(false, b"_NET_WM_ICON")?
            .reply()?
            .atom;
        if let Some(data) = &self.0 {
            connection
                .change_property32(PropMode::REPLACE, id, atom, AtomEnum::CARDINAL, data)?
                .check()?;
        } else {
            connection.delete_property(id, atom)?.check()?;
        }
        connection.flush()?;
        Ok(())
    }
}
