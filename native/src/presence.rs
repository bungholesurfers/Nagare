//! Whether anyone can see the scene, Windows only: a hidden window of the app's own hears when the session is locked and
//! unlocked, and when the session's display goes off and on. While either holds, `main.rs` draws nothing - with the
//! display off there is no refresh for vsync to wait on, and the frames would run as fast as the GPU goes, unseen.
//! The window is a top-level one of its own, since the scene's may be a child of the desktop's.
//!
//! A session can be locked before Nagare starts in it: Windows' automatic restart sign-on (ARSO, "Use my sign-in info
//! to automatically finish setting up", on by default) signs the user in after a restart and locks the session at once,
//! and the programs that start with Windows start behind the lock screen. No WTS_SESSION_LOCK comes for a lock that was
//! there first, so the session's state is asked for as the notifications begin (WTSSessionInfoEx, after registering, so
//! that no change between the two is lost), and asked again once a second while that lock stands, in case its unlock
//! is not heard. A lock that was heard ends only with its unlock: asked at once, the session's state may not say it is
//! locked yet, and the scene would then draw behind the whole lock.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSRegisterSessionNotification, WTSSessionInfoEx, NOTIFY_FOR_THIS_SESSION,
    WTSINFOEXW, WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK,
};
use windows_sys::Win32::System::SystemServices::GUID_SESSION_DISPLAY_STATUS;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static LOCKED: AtomicBool = AtomicBool::new(false);
static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);
/// Whether the session was locked as Nagare started in it.
static LOCKED_AT_START: AtomicBool = AtomicBool::new(false);
/// Whether the lock standing was found by asking, at the start (or played by NAGARE_LOCKED): only such a lock may be
/// ended by asking again. A lock heard (WTS_SESSION_LOCK) waits for its unlock.
static LOCK_ASKED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// When the session's state was last asked for, while it is locked.
    static ASKED: Cell<Option<Instant>> = const { Cell::new(None) };
    /// `NAGARE_LOCKED=SEC`, for trying the wait: the session played as locked at the start, until SEC seconds after.
    static PRETEND: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Whether the session is locked now, as Windows says (WTSSessionInfoEx's SessionFlags): None when it does not say.
/// (Windows 7 had the two values the wrong way round; Nagare runs on 10 and later.)
fn session_locked() -> Option<bool> {
    unsafe {
        let mut buffer: windows_sys::core::PWSTR = std::ptr::null_mut();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buffer, &mut bytes) == 0 || buffer.is_null() {
            return None;
        }
        let info = &*(buffer as *const WTSINFOEXW);
        // Read only from a whole level-1 record.
        let flags = if info.Level == 1 && bytes as usize >= std::mem::size_of::<WTSINFOEXW>() { Some(info.Data.WTSInfoExLevel1.SessionFlags as u32) } else { None };
        WTSFreeMemory(buffer as _);
        match flags {
            Some(WTS_SESSIONSTATE_LOCK) => Some(true),
            Some(WTS_SESSIONSTATE_UNLOCK) => Some(false),
            _ => None,
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_WTSSESSION_CHANGE => {
            match wparam as u32 {
                WTS_SESSION_LOCK => {
                    LOCK_ASKED.store(false, Ordering::SeqCst);
                    LOCKED.store(true, Ordering::SeqCst);
                }
                WTS_SESSION_UNLOCK => {
                    LOCK_ASKED.store(false, Ordering::SeqCst);
                    LOCKED.store(false, Ordering::SeqCst);
                }
                _ => {}
            }
            0
        }
        // The session's display: 0 off, 1 on, 2 dimmed (still seen).
        WM_POWERBROADCAST if wparam as u32 == PBT_POWERSETTINGCHANGE && lparam != 0 => {
            let setting = &*(lparam as *const POWERBROADCAST_SETTING);
            if setting.DataLength >= 1 {
                DISPLAY_OFF.store(setting.Data[0] == 0, Ordering::SeqCst);
            }
            1
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Makes the window and asks for the notifications; they arrive through the thread's message loop, winit's.
pub fn start() -> Result<(), String> {
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let class: Vec<u16> = "NagarePresence\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err("could not make the presence window".into());
        }
        if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) == 0 {
            eprintln!("presence: no session notifications");
        }
        // A lock already there. Unknown is taken as unlocked: a scene drawn behind a lock costs a little, one never
        // drawn would cost the scene.
        let pretend = std::env::var("NAGARE_LOCKED").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v > 0.0);
        if let Some(secs) = pretend {
            PRETEND.set(Some(Instant::now() + Duration::from_secs_f64(secs)));
            eprintln!("presence: NAGARE_LOCKED plays a session locked for {secs} s");
        }
        if pretend.is_some() || session_locked() == Some(true) {
            LOCK_ASKED.store(true, Ordering::SeqCst);
            LOCKED.store(true, Ordering::SeqCst);
            LOCKED_AT_START.store(true, Ordering::SeqCst);
        }
        // Windows sends the display's state at once, then each change.
        if RegisterPowerSettingNotification(hwnd as _, &GUID_SESSION_DISPLAY_STATUS, DEVICE_NOTIFY_WINDOW_HANDLE) == 0 {
            eprintln!("presence: no display notifications");
        }
        Ok(())
    }
}

/// Whether the scene cannot be seen now: the session locked, or its display off. While a lock found at the start
/// stands, the session's state is asked for again once a second, so that an unlock whose notification never came still
/// ends the wait; a lock that was heard waits for its unlock.
pub fn unseen() -> bool {
    if LOCKED.load(Ordering::SeqCst) && LOCK_ASKED.load(Ordering::SeqCst) {
        let now = Instant::now();
        if ASKED.get().is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1)) {
            ASKED.set(Some(now));
            let unlocked = match PRETEND.get() {
                Some(end) => now >= end,
                None => session_locked() == Some(false),
            };
            if unlocked {
                PRETEND.set(None);
                LOCK_ASKED.store(false, Ordering::SeqCst);
                LOCKED.store(false, Ordering::SeqCst);
            }
        }
    } else {
        ASKED.set(None);
    }
    LOCKED.load(Ordering::SeqCst) || DISPLAY_OFF.load(Ordering::SeqCst)
}

/// Whether the session was locked as Nagare started in it - signed in by Windows, its user not there yet.
pub fn locked_at_start() -> bool {
    LOCKED_AT_START.load(Ordering::SeqCst)
}

/// Why, for the overlay and the log.
pub fn why() -> &'static str {
    match (LOCKED.load(Ordering::SeqCst), DISPLAY_OFF.load(Ordering::SeqCst)) {
        (true, true) => "locked, display off",
        (true, false) => "locked",
        (false, true) => "display off",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    /// Run by hand from a signed-in, unlocked session: Windows says it is unlocked.
    #[test]
    #[ignore]
    fn this_session_unlocked() {
        assert_eq!(super::session_locked(), Some(false));
    }
}
