use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, SetForegroundWindow,
    TrackPopupMenu, IDI_APPLICATION, MF_SEPARATOR, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RETURNCMD,
};

pub const WM_TRAY_CALLBACK: u32 = 0x8002;
const TRAY_UID: u32 = 1;

pub const MENU_TOGGLE_LOCK: usize = 2001;
pub const MENU_TOGGLE_VISIBLE: usize = 2002;
pub const MENU_OPEN_DATA_DIR: usize = 2003;
pub const MENU_RESET_SESSION: usize = 2004;
pub const MENU_RESET_MATCH_TACTICS: usize = 2006;
pub const MENU_EXIT: usize = 2005;

pub fn add_tray_icon(hwnd: HWND) {
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        // Load embedded resource icon ID 1, fallback to system icon
        let hicon = LoadIconW(hinstance, PCWSTR(1usize as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();

        let mut nid = NOTIFYICONDATAW {
            cbSize: core::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: hicon,
            ..Default::default()
        };

        let tip: Vec<u16> = "WT Pulse — Компаньон War Thunder (ПКМ — меню)\0"
            .encode_utf16()
            .collect();
        let copy_len = tip.len().min(nid.szTip.len() - 1);
        nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

pub fn remove_tray_icon(hwnd: HWND) {
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: core::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

pub fn show_tray_context_menu(hwnd: HWND, unlocked: bool, visible: bool) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };

        let lock_txt = if unlocked {
            "Закрепить оверлей (Click-Through)\0"
        } else {
            "Настройки / Перемещение (Unlock)\0"
        };
        let vis_txt = if visible {
            "Скрыть оверлей\0"
        } else {
            "Показать оверлей\0"
        };

        let to_w = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };

        let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_LOCK, PCWSTR(to_w(lock_txt).as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_VISIBLE, PCWSTR(to_w(vis_txt).as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_OPEN_DATA_DIR,
            PCWSTR(to_w("Открыть папку JSON-баз техники\0").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_RESET_MATCH_TACTICS,
            PCWSTR(to_w("Новый бой (сброс памяти ОВ / Tab)\0").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_RESET_SESSION,
            PCWSTR(to_w("Сбросить статистику сессии\0").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT, PCWSTR(to_w("Выход\0").as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        cmd.0 as usize
    }
}
