use super::Settings;
use gpui_kit::{Global, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, DestroyIcon, GetSystemMetrics, HICON, ICON_BIG, ICON_SMALL,
    SM_CXICON, SM_CXSMICON, SendMessageW, WM_SETICON,
};

pub(super) struct Icon([HICON; 2]);
impl Global for Icon {}

impl Icon {
    pub fn new(settings: &Settings) -> Self {
        let image = settings.image();
        Self([SM_CXSMICON, SM_CXICON].map(|metric| {
            // SAFETY: Win32 accepts a PNG icon resource. The normalized buffer
            // stays alive for this call and LR_SHARED is not set.
            unsafe {
                let size = GetSystemMetrics(metric);
                CreateIconFromResourceEx(
                    image.bytes.as_ptr(),
                    image.bytes.len() as u32,
                    1,
                    0x30000,
                    size,
                    size,
                    0,
                )
            }
        }))
    }

    pub fn install(&self, window: &Window) {
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        self.install_on(handle.hwnd.get() as HWND);
    }

    fn install_on(&self, hwnd: HWND) {
        for (kind, icon) in [ICON_SMALL, ICON_BIG].into_iter().zip(self.0) {
            // SAFETY: The window belongs to this thread. The global Icon
            // keeps both handles alive until all windows have switched.
            unsafe { SendMessageW(hwnd, WM_SETICON, kind as usize, icon as isize) };
        }
    }
}

#[cfg(test)]
#[test]
fn restoring_original_replaces_both_window_icons() {
    use super::Choice;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WM_GETICON};

    // SAFETY: STATIC is a built-in class. The hidden test window is created
    // and destroyed on this thread and never receives user input.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            null(),
            0,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        )
    };
    assert!(!hwnd.is_null());
    let mut settings = Settings::default();
    let mut active = Icon::new(&settings);
    active.install_on(hwnd);
    for choice in [
        Choice::Dusk,
        Choice::Tide,
        Choice::Sunrise,
        Choice::Original,
    ] {
        settings.selected = choice;
        let next = Icon::new(&settings);
        next.install_on(hwnd);
        for (index, kind) in [ICON_SMALL, ICON_BIG].into_iter().enumerate() {
            // SAFETY: hwnd and both icon sets are still live.
            let actual = unsafe { SendMessageW(hwnd, WM_GETICON, kind as usize, 0) } as HICON;
            assert!(!actual.is_null());
            assert_ne!(actual, active.0[index]);
            assert_eq!(actual, next.0[index]);
        }
        active = next;
    }
    // SAFETY: Release the window before dropping its final icon set.
    unsafe { DestroyWindow(hwnd) };
}

impl Drop for Icon {
    fn drop(&mut self) {
        for icon in self.0 {
            if !icon.is_null() {
                // SAFETY: only release our own non-shared handles, once.
                unsafe { DestroyIcon(icon) };
            }
        }
    }
}
