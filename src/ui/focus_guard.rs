use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetClassNameW, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, PostMessageW, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

pub const WM_APP_FOREGROUND_CHANGED: u32 = 0x8003;

static OVERLAY_HWND_ATOM: AtomicIsize = AtomicIsize::new(0);

pub struct FocusHookGuard {
    hook_fg: HWINEVENTHOOK,
    hook_min: HWINEVENTHOOK,
}

impl FocusHookGuard {
    pub fn install(overlay_hwnd: HWND) -> Self {
        OVERLAY_HWND_ATOM.store(overlay_hwnd.0 as isize, Ordering::Release);
        unsafe {
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            let hook_fg = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(win_event_callback),
                0,
                0,
                flags,
            );
            let hook_min = SetWinEventHook(
                EVENT_SYSTEM_MINIMIZESTART,
                EVENT_SYSTEM_MINIMIZEEND,
                None,
                Some(win_event_callback),
                0,
                0,
                flags,
            );
            Self { hook_fg, hook_min }
        }
    }

    pub fn uninstall(&mut self) {
        OVERLAY_HWND_ATOM.store(0, Ordering::Release);
        unsafe {
            if !self.hook_fg.is_invalid() {
                let _ = UnhookWinEvent(self.hook_fg);
                self.hook_fg = HWINEVENTHOOK::default();
            }
            if !self.hook_min.is_invalid() {
                let _ = UnhookWinEvent(self.hook_min);
                self.hook_min = HWINEVENTHOOK::default();
            }
        }
    }
}

impl Drop for FocusHookGuard {
    fn drop(&mut self) {
        self.uninstall();
    }
}

unsafe extern "system" fn win_event_callback(
    _h_win_event_hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if id_object != 0 {
        return;
    }
    let raw = OVERLAY_HWND_ATOM.load(Ordering::Acquire);
    if raw != 0 {
        let target = HWND(raw as *mut core::ffi::c_void);
        let _ = PostMessageW(target, WM_APP_FOREGROUND_CHANGED, WPARAM(0), LPARAM(0));
    }
}

/// Zero-overhead foreground detector for War Thunder (`aces.exe` / `DagorWClass`).
/// First checks pure `user32.dll` window class (`DagorWClass` + `"War Thunder"` title) in ~2 µs
/// without opening any process handle on `aces.exe`, with memoized `QueryFullProcessImageNameW` fallback.
#[derive(Debug, Default)]
pub struct ForegroundProcessChecker {
    cached_hwnd: isize,
    cached_pid: u32,
    cached_is_wt: bool,
}

impl ForegroundProcessChecker {
    pub fn is_war_thunder_active(&mut self, overlay_hwnd: HWND) -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() || fg == overlay_hwnd {
                return false;
            }
            if IsIconic(fg).as_bool() {
                return false;
            }

            let fg_raw = fg.0 as isize;
            if fg_raw == self.cached_hwnd && self.cached_hwnd != 0 {
                return self.cached_is_wt;
            }

            // Fast zero-handle check via DagorWClass + Window Title
            let mut cls_buf = [0u16; 64];
            let cls_len = GetClassNameW(fg, &mut cls_buf) as usize;
            if cls_len > 0 {
                let cls_name = String::from_utf16_lossy(&cls_buf[..cls_len]);
                if cls_name == "DagorWClass" {
                    let mut title_buf = [0u16; 128];
                    let t_len = GetWindowTextW(fg, &mut title_buf) as usize;
                    let title = String::from_utf16_lossy(&title_buf[..t_len]).to_ascii_lowercase();
                    if title.starts_with("war thunder") || title.contains("тундра") {
                        self.cached_hwnd = fg_raw;
                        self.cached_pid = 0; // Never leave a stale non-WT PID paired with `cached_is_wt = true`!
                        self.cached_is_wt = true;
                        return true;
                    }
                }
            }

            let mut pid: u32 = 0;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == 0 {
                return false;
            }

            if pid == self.cached_pid && self.cached_pid != 0 {
                self.cached_hwnd = fg_raw;
                return self.cached_is_wt;
            }

            let is_wt = query_pid_is_war_thunder(pid);
            self.cached_hwnd = fg_raw;
            self.cached_pid = pid;
            self.cached_is_wt = is_wt;
            is_wt
        }
    }
}

unsafe fn query_pid_is_war_thunder(pid: u32) -> bool {
    let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return false;
    };

    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        proc_handle,
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = CloseHandle(proc_handle);

    if !ok || len == 0 {
        return false;
    }

    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let file_name = path
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(&path)
        .to_ascii_lowercase();

    matches!(
        file_name.as_str(),
        "aces.exe" | "aces-min-cpu.exe" | "aces_be.exe" | "aces-be.exe"
    )
}

/// Finds a visible, non-minimized War Thunder (`DagorWClass`) window so locking Settings
/// immediately returns mouse/keyboard focus back to the game (preventing lingering desktop cursor).
pub fn find_running_war_thunder_hwnd() -> Option<HWND> {
    unsafe {
        let cls: Vec<u16> = "DagorWClass\0".encode_utf16().collect();
        let hwnd = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()).ok()?;
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 && query_pid_is_war_thunder(pid) {
            Some(hwnd)
        } else {
            None
        }
    }
}
