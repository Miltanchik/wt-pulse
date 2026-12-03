use crate::audio::cues::{next_builtin_sound, sound_display_name, SoundCueKind};
use crate::config::vehicle_db::TacticalDatabase;
use crate::config::{AppConfig, HotkeyBinding};
use crate::domain::state::OverlaySnapshot;
use crate::domain::tactical_advisor::RESET_CONFIRMATION_MSG;
use crate::net::poller::{WorkerCommand, WM_APP_SNAPSHOT_UPDATED};
use crate::ui::d2d_context::D2DRenderer;
use crate::ui::focus_guard::{
    find_running_war_thunder_hwnd, FocusHookGuard, ForegroundProcessChecker,
    WM_APP_FOREGROUND_CHANGED,
};
use crate::ui::hotkeys::{
    register_global_hotkeys, unregister_global_hotkeys, HOTKEY_ID_TOGGLE_LOCK,
    HOTKEY_ID_TOGGLE_VISIBLE,
};
use crate::ui::tray::{
    add_tray_icon, remove_tray_icon, show_tray_context_menu, MENU_EXIT, MENU_OPEN_DATA_DIR,
    MENU_RESET_MATCH_TACTICS, MENU_RESET_SESSION, MENU_TOGGLE_LOCK, MENU_TOGGLE_VISIBLE,
    WM_TRAY_CALLBACK,
};
use crate::ui::widgets::{
    render_overlay_scene, FrameHitMap, HotkeyCaptureTarget, InteractiveControl, UiRenderParams,
    WidgetId,
};
use crate::updater::{UpdateManager, WM_APP_UPDATER_CHANGED, WM_APP_UPDATER_RESTART};
use std::process::Command;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{ScreenToClient, ValidateRect};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_LMENU,
    VK_LSHIFT, VK_MENU, VK_RETURN, VK_RMENU, VK_RSHIFT, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, GWLP_USERDATA, GWL_EXSTYLE, HCURSOR, HTCLIENT, HTTRANSPARENT,
    HWND_TOPMOST, IDC_ARROW, MSG, SM_CXSCREEN, SM_CYSCREEN, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOW, SW_SHOWNA, WM_CAPTURECHANGED, WM_CHAR,
    WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const TIMER_SMOKE_EXIT: usize = 9001;
const CF_UNICODETEXT_ID: u32 = 13;
const WM_APP_PICK_AUDIO_FILE: u32 = 0x8012;
const WM_APP_SHOW_TRAY_MENU: u32 = 0x8013;

#[derive(Debug, Clone, Copy)]
enum DragOperation {
    None,
    MoveWidget {
        id: WidgetId,
        grab_offset_x: f32,
        grab_offset_y: f32,
    },
    AdjustSlider {
        ctrl: InteractiveControl,
        track_rect: D2D_RECT_F,
    },
}

pub struct AppWindowState {
    pub hwnd: HWND,
    pub renderer: D2DRenderer,
    pub cfg: AppConfig,
    pub shared_snapshot: Arc<Mutex<OverlaySnapshot>>,
    pub worker_tx: Sender<WorkerCommand>,
    pub updater: UpdateManager,
    pub hit_map: FrameHitMap,

    focus_hook: FocusHookGuard,
    fg_checker: ForegroundProcessChecker,
    wt_in_foreground: bool,
    smoke_test_mode: bool,

    /// Master user visibility toggle (`Alt+F1`)
    pub user_visible: bool,
    /// Actual OS window `SW_SHOWNA` / `SW_HIDE` state so we call `SetWindowPos(HWND_TOPMOST)` strictly ONCE on show
    window_currently_shown: bool,

    pub first_run_modal: bool,
    pub unlocked: bool,
    pub nickname_focused: bool,
    pub hk_capture: HotkeyCaptureTarget,
    pub expanded_alert: Option<SoundCueKind>,
    pub roster_scroll_offset: usize,
    drag_op: DragOperation,
    last_drag_render: Instant,
    config_dirty: bool,
    status_toast: Option<String>,
}

impl AppWindowState {
    /// Overlay is shown ONLY when `aces.exe` is in foreground OR Settings/First-Run modal is open.
    pub fn should_be_shown(&self) -> bool {
        if !self.user_visible {
            return false;
        }
        self.smoke_test_mode || self.first_run_modal || self.unlocked || self.wt_in_foreground
    }

    pub fn is_interactive_mode(&self) -> bool {
        self.first_run_modal || self.unlocked
    }

    /// Updates `SW_SHOW`/`SW_SHOWNA`/`SW_HIDE` and calls `SetWindowPos(HWND_TOPMOST)` strictly ONCE upon showing.
    pub fn sync_visibility_and_interactivity(&mut self, interactivity_changed: bool) {
        let interactive = self.is_interactive_mode();

        unsafe {
            if interactivity_changed {
                let mut ex_style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
                if interactive {
                    ex_style &= !WS_EX_TRANSPARENT.0;
                    ex_style &= !WS_EX_NOACTIVATE.0;
                } else {
                    // CRITICAL: Always enforce WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE when locked
                    // so Windows completely bypasses our HWND for mouse hit-testing & cursor rendering!
                    ex_style |= WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0;
                    self.nickname_focused = false;
                    self.hk_capture = HotkeyCaptureTarget::None;
                    self.expanded_alert = None;
                    self.drag_op = DragOperation::None;
                    self.roster_scroll_offset = 0;
                }
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex_style as isize);
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );

                // When locking Settings back into gameplay, immediately return focus to War Thunder
                // so the game re-locks raw mouse input and hides the Windows cursor!
                if !interactive {
                    if let Some(wt_hwnd) = find_running_war_thunder_hwnd() {
                        let _ = SetForegroundWindow(wt_hwnd);
                        self.wt_in_foreground = true;
                    } else {
                        self.wt_in_foreground = self.fg_checker.is_war_thunder_active(self.hwnd);
                    }
                }
            }

            let target_shown = self.should_be_shown();
            if target_shown && !self.window_currently_shown {
                let _ = ShowWindow(self.hwnd, if interactive { SW_SHOW } else { SW_SHOWNA });
                // Assert HWND_TOPMOST strictly ONCE when transitioning from hidden -> shown!
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                self.window_currently_shown = true;
                self.render_now();
            } else if !target_shown && self.window_currently_shown {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                self.window_currently_shown = false;
                self.hit_map.clear();
            }

            // Always focus AFTER ShowWindow so First-Run Modal & Settings immediately accept keyboard input!
            if interactivity_changed && interactive && self.window_currently_shown {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
    }

    pub fn render_now(&mut self) {
        if !self.window_currently_shown {
            return;
        }

        let snap_clone = self
            .shared_snapshot
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let updater_snap = self.updater.snapshot();

        self.renderer.begin_frame();
        let params = UiRenderParams {
            cfg: &self.cfg,
            snap: &snap_clone,
            updater: &updater_snap,
            unlocked: self.unlocked,
            first_run_modal: self.first_run_modal,
            nickname_focused: self.nickname_focused,
            hk_capture: self.hk_capture,
            expanded_alert: self.expanded_alert,
            roster_scroll_offset: self.roster_scroll_offset,
            status_toast: self.status_toast.as_deref(),
        };
        render_overlay_scene(&mut self.renderer, &params, &mut self.hit_map);
        if self.renderer.end_frame().is_err() {
            // Direct2D / DXGI device-lost recovery (e.g. GPU driver reset or fullscreen exclusive switch)
            let w = self.renderer.width;
            let h = self.renderer.height;
            if let Ok(recreated) = D2DRenderer::new(self.hwnd, w, h, self.cfg.ui_scale) {
                self.renderer = recreated;
                self.renderer.begin_frame();
                render_overlay_scene(&mut self.renderer, &params, &mut self.hit_map);
                let _ = self.renderer.end_frame();
            }
        }
    }

    /// Sends config to background worker thread to persist asynchronously (zero UI-thread disk I/O!).
    fn save_config_async(&mut self) {
        self.cfg.clamp_values();
        let _ = self
            .worker_tx
            .send(WorkerCommand::UpdateAndSaveConfig(self.cfg.clone()));
        self.config_dirty = false;
    }

    fn complete_first_run_modal(&mut self) {
        if self.cfg.player_nickname.trim().is_empty() {
            self.nickname_focused = true;
            self.render_now();
            return;
        }
        self.first_run_modal = false;
        self.unlocked = false;
        self.nickname_focused = false;
        self.save_config_async();
        self.wt_in_foreground = self.fg_checker.is_war_thunder_active(self.hwnd);
        self.sync_visibility_and_interactivity(true);
        if self.window_currently_shown {
            self.render_now();
        }
    }

    fn update_slider_at(&mut self, ctrl: InteractiveControl, rect: D2D_RECT_F, mouse_x: f32) {
        let span = (rect.right - rect.left).max(1.0);
        let t = ((mouse_x - rect.left) / span).clamp(0.0, 1.0);
        match ctrl {
            InteractiveControl::OpacitySlider => {
                self.cfg.opacity = (t * 0.92).clamp(0.0, 0.92);
            }
            InteractiveControl::ScaleSlider => {
                self.cfg.ui_scale = (0.75 + t * 0.85).clamp(0.75, 1.60);
            }
            InteractiveControl::VolumeSlider => {
                self.cfg.sound_volume = t.clamp(0.0, 1.0);
            }
            InteractiveControl::AlertVolumeSlider(cue) => {
                self.cfg.alert_rule_mut(cue).volume = t.clamp(0.0, 1.0);
            }
            _ => {}
        }
        self.config_dirty = true;
        let now = Instant::now();
        if now.duration_since(self.last_drag_render) >= Duration::from_millis(16) {
            self.last_drag_render = now;
            self.render_now();
        }
    }
}

pub fn create_and_run_overlay(
    initial_cfg: AppConfig,
    shared_snapshot: Arc<Mutex<OverlaySnapshot>>,
    worker_tx: Sender<WorkerCommand>,
    smoke_test_mode: bool,
) -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name: Vec<u16> = "WTPulseOverlayWndClass\0".encode_utf16().collect();

        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            // Null class cursor so Windows NEVER draws a default arrow cursor over War Thunder;
            // arrow cursor is set explicitly in WM_SETCURSOR strictly when Settings is unlocked!
            hCursor: HCURSOR::default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(800);
        let screen_h = GetSystemMetrics(SM_CYSCREEN).max(600);

        let first_run_modal = initial_cfg.player_nickname.trim().is_empty() && !smoke_test_mode;
        let start_interactive = first_run_modal;

        // CRITICAL: WS_EX_LAYERED MUST remain set so WS_EX_TRANSPARENT performs true cross-process
        // kernel mouse click-through without ever capturing or showing the desktop cursor over War Thunder!
        let mut ex_flags = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW;
        if !start_interactive {
            ex_flags |= WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
        }

        let wnd_title: Vec<u16> = "WT Pulse Tactical Overlay\0".encode_utf16().collect();
        let hwnd = CreateWindowExW(
            ex_flags,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(wnd_title.as_ptr()),
            WS_POPUP,
            0,
            0,
            screen_w,
            screen_h,
            None,
            None,
            hinstance,
            None,
        )?;

        let corner_pref = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const _ as *const core::ffi::c_void,
            core::mem::size_of_val(&corner_pref) as u32,
        );

        let renderer = D2DRenderer::new(
            hwnd,
            screen_w as u32,
            screen_h as u32,
            initial_cfg.ui_scale,
        )?;

        register_global_hotkeys(
            hwnd,
            initial_cfg.hotkey_toggle_visible,
            initial_cfg.hotkey_toggle_lock,
        );
        add_tray_icon(hwnd);

        let focus_hook = FocusHookGuard::install(hwnd);
        let mut fg_checker = ForegroundProcessChecker::default();
        let wt_in_foreground = fg_checker.is_war_thunder_active(hwnd);

        let mut state = Box::new(AppWindowState {
            hwnd,
            renderer,
            cfg: initial_cfg,
            shared_snapshot,
            worker_tx,
            updater: UpdateManager::new(hwnd.0 as isize),
            hit_map: FrameHitMap::default(),
            focus_hook,
            fg_checker,
            wt_in_foreground,
            smoke_test_mode,
            user_visible: true,
            window_currently_shown: false,
            first_run_modal,
            unlocked: false,
            nickname_focused: first_run_modal,
            hk_capture: HotkeyCaptureTarget::None,
            expanded_alert: None,
            roster_scroll_offset: 0,
            drag_op: DragOperation::None,
            last_drag_render: Instant::now() - Duration::from_secs(1),
            config_dirty: false,
            status_toast: None,
        });

        state.sync_visibility_and_interactivity(start_interactive);

        if !smoke_test_mode {
            state.updater.trigger_one_time_startup_check();
        }

        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        if smoke_test_mode {
            let _ = SetTimer(hwnd, TIMER_SMOKE_EXIT, 350, None);
        }

        Ok(hwnd)
    }
}

pub fn run_message_loop() {
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Handle modal dialogs, context menus, and WM_CLOSE BEFORE creating `&mut AppWindowState`
    // so nested Win32 modal loops / synchronous WM_DESTROY can NEVER alias a live `&mut` reference!
    if msg == WM_CLOSE {
        let _ = DestroyWindow(hwnd);
        return LRESULT(0);
    }

    // Resize overlay on display resolution change BEFORE borrowing `&mut AppWindowState`
    // so the synchronous `WM_SIZE` emitted by `SetWindowPos` can never alias `&mut`.
    if msg == WM_DISPLAYCHANGE {
        let new_w = GetSystemMetrics(SM_CXSCREEN).max(640);
        let new_h = GetSystemMetrics(SM_CYSCREEN).max(480);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            new_w,
            new_h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        return LRESULT(0);
    }

    if msg == WM_APP_PICK_AUDIO_FILE {
        if let Some(cue) = cue_from_wparam(wparam.0) {
            if let Some(chosen_path) = pick_audio_file_dialog(hwnd) {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppWindowState;
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    let label = sound_display_name(cue, &chosen_path);
                    st.cfg.alert_rule_mut(cue).sound_path = chosen_path;
                    st.save_config_async();
                    st.status_toast = Some(format!("Звук выбран: {}", label));
                    let _ = SetForegroundWindow(hwnd);
                    st.render_now();
                }
            }
        }
        return LRESULT(0);
    }

    if msg == WM_APP_SHOW_TRAY_MENU {
        let (is_unlocked, is_visible) = {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const AppWindowState;
            if ptr.is_null() {
                return LRESULT(0);
            }
            ((*ptr).unlocked, (*ptr).user_visible)
        };
        // TrackPopupMenu runs a nested modal loop with ZERO active `&mut AppWindowState` borrow!
        let cmd = show_tray_context_menu(hwnd, is_unlocked, is_visible);
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppWindowState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            match cmd {
                MENU_TOGGLE_LOCK => {
                    let was_shown = st.window_currently_shown;
                    st.user_visible = true;
                    st.first_run_modal = false;
                    st.unlocked = !st.unlocked;
                    st.wt_in_foreground = st.fg_checker.is_war_thunder_active(hwnd);
                    st.sync_visibility_and_interactivity(true);
                    if st.window_currently_shown && was_shown {
                        st.render_now();
                    }
                }
                MENU_TOGGLE_VISIBLE => {
                    st.user_visible = !st.user_visible;
                    if !st.user_visible {
                        st.unlocked = false;
                    }
                    st.wt_in_foreground = st.fg_checker.is_war_thunder_active(hwnd);
                    st.sync_visibility_and_interactivity(true);
                }
                MENU_OPEN_DATA_DIR => {
                    open_data_folder_in_explorer();
                }
                MENU_RESET_MATCH_TACTICS => {
                    let _ = st.worker_tx.send(WorkerCommand::ResetMatchTactics);
                }
                MENU_RESET_SESSION => {
                    let _ = st.worker_tx.send(WorkerCommand::ResetSession);
                }
                MENU_EXIT => {
                    let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                _ => {}
            }
        }
        return LRESULT(0);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppWindowState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_NCHITTEST => {
            if !st.is_interactive_mode() || !st.window_currently_shown {
                return LRESULT(HTTRANSPARENT as isize);
            }
            let (cx, cy) = lparam_screen_to_client(hwnd, lparam);
            if st.hit_map.hit_control(cx, cy).is_some() || st.hit_map.hit_widget(cx, cy).is_some() {
                return LRESULT(HTCLIENT as isize);
            }
            return LRESULT(HTTRANSPARENT as isize);
        }

        WM_SETCURSOR => {
            if st.is_interactive_mode() && (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                let _ = SetCursor(LoadCursorW(None, IDC_ARROW).unwrap_or_default());
                return LRESULT(1);
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        WM_APP_FOREGROUND_CHANGED => {
            st.wt_in_foreground = st.fg_checker.is_war_thunder_active(hwnd);
            st.sync_visibility_and_interactivity(false);
            return LRESULT(0);
        }

        WM_APP_SNAPSHOT_UPDATED => {
            // Re-verify foreground lazily without spamming SetWindowPos or double-rendering on show!
            let was_shown = st.window_currently_shown;
            st.wt_in_foreground = st.fg_checker.is_war_thunder_active(hwnd);
            st.sync_visibility_and_interactivity(false);
            if st.window_currently_shown && was_shown {
                st.render_now();
            }
            return LRESULT(0);
        }

        WM_APP_UPDATER_CHANGED => {
            // Repaint ONLY when Settings panel is open — zero frame impact during gameplay!
            if st.unlocked && st.window_currently_shown {
                st.render_now();
            }
            return LRESULT(0);
        }

        WM_APP_UPDATER_RESTART => {
            // Cleanly persist config & session before posting WM_CLOSE (no aliased `&mut st` across DestroyWindow).
            if st.config_dirty {
                st.save_config_async();
            }
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            return LRESULT(0);
        }

        WM_PAINT => {
            // DirectComposition retains the DXGI surface in DWM — validate GDI region without re-presenting!
            let _ = ValidateRect(hwnd, None);
            return LRESULT(0);
        }

        WM_SIZE => {
            let new_w = (lparam.0 & 0xFFFF) as u32;
            let new_h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if new_w >= 64 && new_h >= 64 {
                let _ = st.renderer.resize(new_w, new_h);
                if st.window_currently_shown {
                    st.render_now();
                }
            }
            return LRESULT(0);
        }

        WM_CAPTURECHANGED => {
            if !matches!(st.drag_op, DragOperation::None) {
                st.drag_op = DragOperation::None;
                if st.config_dirty {
                    st.save_config_async();
                }
                if st.window_currently_shown {
                    st.render_now();
                }
            }
            return LRESULT(0);
        }

        WM_HOTKEY => {
            let hk_id = wparam.0 as i32;
            if hk_id == HOTKEY_ID_TOGGLE_VISIBLE {
                st.user_visible = !st.user_visible;
                let was_interactive = st.is_interactive_mode();
                if !st.user_visible {
                    st.unlocked = false;
                }
                st.wt_in_foreground = st.fg_checker.is_war_thunder_active(hwnd);
                st.sync_visibility_and_interactivity(was_interactive != st.is_interactive_mode());
            } else if hk_id == HOTKEY_ID_TOGGLE_LOCK {
                let was_shown = st.window_currently_shown;
                st.user_visible = true;
                st.first_run_modal = false;
                st.unlocked = !st.unlocked;
                st.status_toast = None;
                st.wt_in_foreground = st.fg_checker.is_war_thunder_active(hwnd);
                st.sync_visibility_and_interactivity(true);
                if st.window_currently_shown && was_shown {
                    st.render_now();
                }
            }
            return LRESULT(0);
        }

        WM_TRAY_CALLBACK => {
            let event = (lparam.0 & 0xFFFF) as u32;
            if event == WM_LBUTTONDBLCLK || event == WM_LBUTTONDOWN {
                let was_shown = st.window_currently_shown;
                st.user_visible = true;
                st.first_run_modal = false;
                st.unlocked = !st.unlocked;
                st.wt_in_foreground = st.fg_checker.is_war_thunder_active(hwnd);
                st.sync_visibility_and_interactivity(true);
                if st.window_currently_shown && was_shown {
                    st.render_now();
                }
            } else if event == WM_RBUTTONUP {
                let _ = PostMessageW(hwnd, WM_APP_SHOW_TRAY_MENU, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }

        WM_LBUTTONDOWN => {
            if !st.is_interactive_mode() {
                return LRESULT(0);
            }
            let (mx, my) = lparam_client_coords(lparam);
            st.status_toast = None;

            if let Some((ctrl, ctrl_rect)) = st.hit_map.hit_control(mx, my) {
                st.nickname_focused = ctrl == InteractiveControl::NicknameInputBox;
                if !matches!(
                    ctrl,
                    InteractiveControl::RebindVisibleHotkey | InteractiveControl::RebindLockHotkey
                ) {
                    st.hk_capture = HotkeyCaptureTarget::None;
                }

                match ctrl {
                    InteractiveControl::FirstRunSaveBtn => {
                        st.complete_first_run_modal();
                    }
                    InteractiveControl::LockOverlayBtn => {
                        st.unlocked = false;
                        st.save_config_async();
                        st.wt_in_foreground = st.fg_checker.is_war_thunder_active(hwnd);
                        st.sync_visibility_and_interactivity(true);
                        if st.window_currently_shown {
                            st.render_now();
                        }
                    }
                    InteractiveControl::ResetSessionBtn => {
                        let _ = st.worker_tx.send(WorkerCommand::ResetSession);
                        st.status_toast = Some("Статистика сессии сброшена".to_string());
                        st.render_now();
                    }
                    InteractiveControl::ResetMatchTacticsBtn => {
                        let _ = st.worker_tx.send(WorkerCommand::ResetMatchTactics);
                        st.status_toast = Some(RESET_CONFIRMATION_MSG.to_string());
                        st.render_now();
                    }
                    InteractiveControl::NicknameInputBox => {
                        let _ = SetForegroundWindow(hwnd);
                        st.render_now();
                    }
                    InteractiveControl::OpacitySlider
                    | InteractiveControl::ScaleSlider
                    | InteractiveControl::VolumeSlider
                    | InteractiveControl::AlertVolumeSlider(_) => {
                        let _ = SetCapture(hwnd);
                        st.drag_op = DragOperation::AdjustSlider {
                            ctrl,
                            track_rect: ctrl_rect,
                        };
                        st.update_slider_at(ctrl, ctrl_rect, mx);
                    }
                    InteractiveControl::ToggleEnemyRoster => {
                        st.cfg.show_enemy_roster = !st.cfg.show_enemy_roster;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleDeadEnemies => {
                        st.cfg.show_dead_enemies = !st.cfg.show_dead_enemies;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleShowAllies => {
                        st.cfg.show_allies_in_roster = !st.cfg.show_allies_in_roster;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleKdaHud => {
                        st.cfg.show_kda_hud = !st.cfg.show_kda_hud;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleSessionStats => {
                        st.cfg.show_session_stats = !st.cfg.show_session_stats;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleTacticalHud => {
                        st.cfg.show_tactical_hud = !st.cfg.show_tactical_hud;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleScreenOcr => {
                        st.cfg.enable_screen_ocr = !st.cfg.enable_screen_ocr;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleAutoHideHangar => {
                        st.cfg.auto_hide_in_hangar = !st.cfg.auto_hide_in_hangar;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleSoundMaster => {
                        st.cfg.sound_enabled = !st.cfg.sound_enabled;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleAlertEnabled(cue) => {
                        let now_enabled = {
                            let rule = st.cfg.alert_rule_mut(cue);
                            rule.enabled = !rule.enabled;
                            rule.enabled
                        };
                        if !now_enabled && st.expanded_alert == Some(cue) {
                            st.expanded_alert = None;
                        }
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::ToggleAlertSound(cue) => {
                        if st.cfg.alert_rule(cue).enabled {
                            let rule = st.cfg.alert_rule_mut(cue);
                            rule.sound_enabled = !rule.sound_enabled;
                            st.save_config_async();
                            st.render_now();
                        }
                    }
                    InteractiveControl::ExpandAlertSettings(cue) => {
                        if st.cfg.alert_rule(cue).enabled {
                            st.expanded_alert = if st.expanded_alert == Some(cue) {
                                None
                            } else {
                                Some(cue)
                            };
                            st.render_now();
                        }
                    }
                    InteractiveControl::AlertPickSoundFile(cue) => {
                        let _ = PostMessageW(
                            hwnd,
                            WM_APP_PICK_AUDIO_FILE,
                            WPARAM(cue_to_wparam(cue)),
                            LPARAM(0),
                        );
                    }
                    InteractiveControl::AlertCycleBuiltinSound(cue) => {
                        let next = {
                            let rule = st.cfg.alert_rule_mut(cue);
                            let n = next_builtin_sound(cue, &rule.sound_path);
                            rule.sound_path = n.clone();
                            n
                        };
                        let lbl = sound_display_name(cue, &next);
                        st.save_config_async();
                        st.status_toast = Some(format!("Звук: {}", lbl));
                        st.render_now();
                    }
                    InteractiveControl::AlertResetSound(cue) => {
                        st.cfg.alert_rule_mut(cue).sound_path.clear();
                        st.save_config_async();
                        st.status_toast = Some("Звук сброшен на стандартный".to_string());
                        st.render_now();
                    }
                    InteractiveControl::AlertPickColor(cue, rgb) => {
                        st.cfg.alert_rule_mut(cue).color = rgb;
                        st.save_config_async();
                        st.render_now();
                    }
                    InteractiveControl::TestSound(cue) => {
                        let rule = st.cfg.alert_rule(cue).clone();
                        let _ = st.worker_tx.send(WorkerCommand::TestSound(cue, rule));
                    }
                    InteractiveControl::RebindVisibleHotkey => {
                        let _ = SetForegroundWindow(hwnd);
                        st.hk_capture = HotkeyCaptureTarget::ToggleVisible;
                        st.render_now();
                    }
                    InteractiveControl::RebindLockHotkey => {
                        let _ = SetForegroundWindow(hwnd);
                        st.hk_capture = HotkeyCaptureTarget::ToggleLock;
                        st.render_now();
                    }
                    InteractiveControl::ReloadJsonBtn => {
                        let _ = st.worker_tx.send(WorkerCommand::ReloadDatabases);
                        st.status_toast = Some("JSON базы техники успешно обновлены".to_string());
                        st.render_now();
                    }
                    InteractiveControl::OpenDataFolderBtn => {
                        open_data_folder_in_explorer();
                    }
                    InteractiveControl::CheckUpdatesBtn => {
                        st.updater.check_for_updates_async();
                        st.render_now();
                    }
                    InteractiveControl::InstallUpdateBtn => {
                        if st.config_dirty {
                            st.save_config_async();
                        }
                        st.updater.start_download_and_apply_async();
                        st.render_now();
                    }
                    InteractiveControl::ExitAppBtn => {
                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                return LRESULT(0);
            }

            if !st.first_run_modal {
                st.nickname_focused = false;
                st.hk_capture = HotkeyCaptureTarget::None;

                if let Some((wid, wrect)) = st.hit_map.hit_widget(mx, my) {
                    if wid != WidgetId::FirstRunModal {
                        let _ = SetCapture(hwnd);
                        st.drag_op = DragOperation::MoveWidget {
                            id: wid,
                            grab_offset_x: mx - wrect.left,
                            grab_offset_y: my - wrect.top,
                        };
                        st.render_now();
                    }
                }
            }
            return LRESULT(0);
        }

        WM_MOUSEMOVE => {
            if !st.unlocked {
                return LRESULT(0);
            }
            let (mx, my) = lparam_client_coords(lparam);
            match st.drag_op {
                DragOperation::None => {}
                DragOperation::AdjustSlider { ctrl, track_rect } => {
                    st.update_slider_at(ctrl, track_rect, mx);
                }
                DragOperation::MoveWidget {
                    id,
                    grab_offset_x,
                    grab_offset_y,
                } => {
                    let sw = (st.renderer.width as f32).max(1.0);
                    let sh = (st.renderer.height as f32).max(1.0);
                    let nx = ((mx - grab_offset_x) / sw).clamp(0.0, 0.94);
                    let ny = ((my - grab_offset_y) / sh).clamp(0.0, 0.94);
                    match id {
                        WidgetId::KdaHud => st.cfg.pos_kda_hud = (nx, ny),
                        WidgetId::SessionStats => st.cfg.pos_session_stats = (nx, ny),
                        WidgetId::EnemyRoster => st.cfg.pos_enemy_roster = (nx, ny),
                        WidgetId::TacticalHud => st.cfg.pos_tactical_hud = (nx, ny),
                        WidgetId::SettingsPanel => {
                            st.cfg.pos_settings_panel =
                                (nx.clamp(0.02, 0.85), ny.clamp(0.02, 0.85))
                        }
                        WidgetId::FirstRunModal => {}
                    }
                    st.config_dirty = true;
                    let now = Instant::now();
                    if now.duration_since(st.last_drag_render) >= Duration::from_millis(16) {
                        st.last_drag_render = now;
                        st.render_now();
                    }
                }
            }
            return LRESULT(0);
        }

        WM_LBUTTONUP => {
            if !matches!(st.drag_op, DragOperation::None) {
                let _ = ReleaseCapture();
                st.drag_op = DragOperation::None;
                st.render_now();
                if st.config_dirty {
                    st.save_config_async();
                }
            }
            return LRESULT(0);
        }

        WM_MOUSEWHEEL => {
            if st.unlocked && st.window_currently_shown {
                let (cx, cy) = lparam_screen_to_client(hwnd, lparam);
                if let Some((WidgetId::EnemyRoster, _)) = st.hit_map.hit_widget(cx, cy) {
                    let delta = ((wparam.0 >> 16) as u16) as i16;
                    let total_enemies = st
                        .shared_snapshot
                        .lock()
                        .map(|s| s.enemies.len())
                        .unwrap_or(0);
                    if delta < 0 {
                        st.roster_scroll_offset =
                            st.roster_scroll_offset.saturating_add(1).min(total_enemies);
                    } else if delta > 0 {
                        st.roster_scroll_offset = st.roster_scroll_offset.saturating_sub(1);
                    }
                    st.render_now();
                }
            }
            return LRESULT(0);
        }

        WM_KEYDOWN => {
            let vk = wparam.0 as u32;

            if st.hk_capture != HotkeyCaptureTarget::None {
                if vk == VK_ESCAPE.0 as u32 {
                    st.hk_capture = HotkeyCaptureTarget::None;
                    st.render_now();
                    return LRESULT(0);
                }
                if matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C) {
                    return LRESULT(0);
                }

                let mut mods = 0u32;
                if key_down(VK_MENU.0 as i32)
                    || key_down(VK_LMENU.0 as i32)
                    || key_down(VK_RMENU.0 as i32)
                {
                    mods |= 0x0001;
                }
                if key_down(VK_CONTROL.0 as i32) {
                    mods |= 0x0002;
                }
                if key_down(VK_SHIFT.0 as i32)
                    || key_down(VK_LSHIFT.0 as i32)
                    || key_down(VK_RSHIFT.0 as i32)
                {
                    mods |= 0x0004;
                }

                let binding = HotkeyBinding {
                    modifiers: mods,
                    vk,
                };
                match st.hk_capture {
                    HotkeyCaptureTarget::ToggleVisible => st.cfg.hotkey_toggle_visible = binding,
                    HotkeyCaptureTarget::ToggleLock => st.cfg.hotkey_toggle_lock = binding,
                    HotkeyCaptureTarget::None => {}
                }
                st.hk_capture = HotkeyCaptureTarget::None;
                register_global_hotkeys(
                    hwnd,
                    st.cfg.hotkey_toggle_visible,
                    st.cfg.hotkey_toggle_lock,
                );
                st.save_config_async();
                st.status_toast = Some("Горячая клавиша сохранена".to_string());
                st.render_now();
                return LRESULT(0);
            }

            if st.nickname_focused {
                if vk == VK_RETURN.0 as u32 {
                    if st.first_run_modal {
                        st.complete_first_run_modal();
                    } else {
                        st.nickname_focused = false;
                        st.save_config_async();
                        st.status_toast = Some("Никнейм сохранен".to_string());
                        st.render_now();
                    }
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE.0 as u32 && !st.first_run_modal {
                    st.nickname_focused = false;
                    st.save_config_async();
                    st.render_now();
                    return LRESULT(0);
                }
                if vk == 0x56 && key_down(VK_CONTROL.0 as i32) {
                    if let Some(pasted) = read_clipboard_text() {
                        for ch in pasted.chars() {
                            if !ch.is_control() && st.cfg.player_nickname.chars().count() < 32 {
                                st.cfg.player_nickname.push(ch);
                            }
                        }
                        let _ = st
                            .worker_tx
                            .send(WorkerCommand::UpdateConfigRuntimeOnly(st.cfg.clone()));
                        st.config_dirty = true;
                        st.render_now();
                    }
                    return LRESULT(0);
                }
            }
            return LRESULT(0);
        }

        WM_CHAR => {
            if st.nickname_focused && st.hk_capture == HotkeyCaptureTarget::None {
                let code = wparam.0 as u32;
                let mut edited = false;
                if code == VK_BACK.0 as u32 {
                    st.cfg.player_nickname.pop();
                    edited = true;
                } else if let Some(ch) = char::from_u32(code) {
                    if !ch.is_control() && st.cfg.player_nickname.chars().count() < 32 {
                        st.cfg.player_nickname.push(ch);
                        edited = true;
                    }
                }
                if edited {
                    // Runtime-only update during typing; disk save happens on Enter / Lock / Close!
                    let _ = st
                        .worker_tx
                        .send(WorkerCommand::UpdateConfigRuntimeOnly(st.cfg.clone()));
                    st.config_dirty = true;
                    st.render_now();
                }
            }
            return LRESULT(0);
        }

        WM_TIMER => {
            if wparam.0 == TIMER_SMOKE_EXIT {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }

        WM_DESTROY => {
            st.updater.shutdown();
            st.focus_hook.uninstall();
            if st.config_dirty {
                st.save_config_async();
            }
            let _ = st.worker_tx.send(WorkerCommand::Shutdown);
            unregister_global_hotkeys(hwnd);
            remove_tray_icon(hwnd);

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            PostQuitMessage(0);
            return LRESULT(0);
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn lparam_client_coords(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

unsafe fn lparam_screen_to_client(hwnd: HWND, lparam: LPARAM) -> (f32, f32) {
    let mut pt = POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    let _ = ScreenToClient(hwnd, &mut pt);
    (pt.x as f32, pt.y as f32)
}

unsafe fn key_down(vk: i32) -> bool {
    (GetAsyncKeyState(vk) as u16 & 0x8000) != 0
}

fn open_data_folder_in_explorer() {
    let dir = TacticalDatabase::data_dir();
    let _ = Command::new("explorer.exe").arg(dir).spawn();
}

fn cue_to_wparam(cue: SoundCueKind) -> usize {
    match cue {
        SoundCueKind::SpaaDetected => 1,
        SoundCueKind::CasOrNukeDetected => 2,
        SoundCueKind::RevengeThreat => 3,
    }
}

fn cue_from_wparam(raw: usize) -> Option<SoundCueKind> {
    match raw {
        1 => Some(SoundCueKind::SpaaDetected),
        2 => Some(SoundCueKind::CasOrNukeDetected),
        3 => Some(SoundCueKind::RevengeThreat),
        _ => None,
    }
}

unsafe fn pick_audio_file_dialog(owner: HWND) -> Option<String> {
    let mut file_buf = vec![0u16; 4096];
    let filter: Vec<u16> =
        "Аудиофайлы (*.wav;*.mp3;*.ogg)\0*.wav;*.mp3;*.ogg\0WAV (*.wav)\0*.wav\0MP3 (*.mp3)\0*.mp3\0OGG (*.ogg)\0*.ogg\0Все файлы (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
    let title: Vec<u16> = "Выберите звук оповещения WT Pulse\0"
        .encode_utf16()
        .collect();

    let mut ofn: OPENFILENAMEW = core::mem::zeroed();
    ofn.lStructSize = core::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = PCWSTR(filter.as_ptr());
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = PWSTR(file_buf.as_mut_ptr());
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrTitle = PCWSTR(title.as_ptr());
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

    if GetOpenFileNameW(&mut ofn).as_bool() {
        let len = file_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(file_buf.len());
        let path = String::from_utf16_lossy(&file_buf[..len]);
        if !path.trim().is_empty() {
            return Some(path);
        }
    }
    None
}

unsafe fn read_clipboard_text() -> Option<String> {
    if OpenClipboard(None).is_err() {
        return None;
    }
    let result = (|| -> Option<String> {
        let handle: HANDLE = GetClipboardData(CF_UNICODETEXT_ID).ok()?;
        let hglobal = HGLOBAL(handle.0);
        let locked = GlobalLock(hglobal) as *const u16;
        if locked.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < 256 && *locked.add(len) != 0 {
            len += 1;
        }
        let slice = core::slice::from_raw_parts(locked, len);
        let text = String::from_utf16_lossy(slice);
        let _ = GlobalUnlock(hglobal);
        Some(text)
    })();
    let _ = CloseClipboard();
    result
}
