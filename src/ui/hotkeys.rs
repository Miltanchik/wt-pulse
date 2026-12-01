use crate::config::HotkeyBinding;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};

pub const HOTKEY_ID_TOGGLE_VISIBLE: i32 = 101;
pub const HOTKEY_ID_TOGGLE_LOCK: i32 = 102;

pub fn register_global_hotkeys(
    hwnd: HWND,
    vis_hk: HotkeyBinding,
    lock_hk: HotkeyBinding,
) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID_TOGGLE_VISIBLE);
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID_TOGGLE_LOCK);

        let _ = RegisterHotKey(
            hwnd,
            HOTKEY_ID_TOGGLE_VISIBLE,
            HOT_KEY_MODIFIERS(vis_hk.modifiers) | MOD_NOREPEAT,
            vis_hk.vk,
        );
        let _ = RegisterHotKey(
            hwnd,
            HOTKEY_ID_TOGGLE_LOCK,
            HOT_KEY_MODIFIERS(lock_hk.modifiers) | MOD_NOREPEAT,
            lock_hk.vk,
        );
    }
}

pub fn unregister_global_hotkeys(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID_TOGGLE_VISIBLE);
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID_TOGGLE_LOCK);
    }
}
