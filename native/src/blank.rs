//! A window's first moments: black, where Windows would show white.
//!
//! winit registers its window class with no background brush, so a window shown before its renderer's first frame -
//! a second or two while a GPU starts, longer on Direct3D 12 - is never painted, and the compositor shows it white,
//! as it does the strips a resize uncovers. Every window Nagare makes is made hidden (with a dark title bar, `DARK`)
//! and shown through `show`, which first gives the class a black brush and then erases the window with it at once,
//! before the renderer has started. Every winit window of the process shares that class, so one brush serves them all.

use winit::window::{Theme, Window};

/// The title bar every Nagare window asks for: dark, over a scene that is.
pub const DARK: Option<Theme> = Some(Theme::Dark);

/// Gives winit's window class a black background, through `window`; once is enough for the process, and again is
/// harmless.
pub fn prepare(window: &Window) {
    #[cfg(windows)]
    if let Some(hwnd) = hwnd(window) {
        use windows_sys::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH};
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetClassLongPtrW, GCLP_HBRBACKGROUND};
        // SAFETY: plain Win32 calls on a window of this process; a stock brush is never freed.
        unsafe { SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, GetStockObject(BLACK_BRUSH) as isize) };
    }
    #[cfg(not(windows))]
    let _ = window;
}

/// Shows `window` black: the class's brush given, then the window erased with it now, rather than when the event loop
/// next runs - which is after the renderer has started.
pub fn show(window: &Window) {
    prepare(window);
    window.set_visible(true);
    #[cfg(windows)]
    if let Some(hwnd) = hwnd(window) {
        use windows_sys::Win32::Graphics::Gdi::{RedrawWindow, RDW_ERASE, RDW_ERASENOW, RDW_INVALIDATE};
        // SAFETY: as above; no rectangle and no region: the whole window.
        unsafe { RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ERASENOW) };
    }
}

#[cfg(windows)]
fn hwnd(window: &Window) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as _),
        _ => None,
    }
}
