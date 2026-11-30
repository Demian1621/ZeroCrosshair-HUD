//! Layer 1 single-thread Win32 daemon: owns the overlay surface, System Tray icon,
//! global hotkeys, event-driven foreground game detector, conditional Raw Input (ADS),
//! and spawns the Slint editor child process strictly on demand.

use crate::backend::OverlayBackend;
use crate::fps_etw::FpsEtwMonitor;
use crate::game_detect::{
    get_exe_name_for_hwnd, get_pid_for_hwnd, is_fullscreen_game_window, ForegroundHook,
    WM_APP_FOREGROUND_CHANGED,
};
use crate::input::{
    AdsRawInput, HotkeysGuard, HOTKEY_EXIT, HOTKEY_OPEN_EDITOR, HOTKEY_TOGGLE_OVERLAY,
};
use crate::ipc::{parse_ipc, IpcMessage};
use crate::monitor::{compute_centered_origin, enumerate_monitors, select_monitor};
use crate::overlay_fps::FpsOverlayPresenter;
use crate::overlay_gamebar::GameBarBackend;
use crate::overlay_win32::{Win32LayeredBackend, WM_APP_DISPLAY_CHANGED};
use crate::profiles::{AppConfig, OverlayBackendKind};
use crate::renderer::render_profile_bgra;
use crate::tray::{TrayIcon, IDM_EXIT, IDM_OPEN_EDITOR, IDM_TOGGLE_OVERLAY, WM_APP_TRAY};
use crate::win32_raii::OwnedHandle;
use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::process::{Child, Command};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetForegroundWindow, GetMessageW, GetWindowLongPtrW, IsWindow, KillTimer, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, GWLP_USERDATA, HMENU, MSG, SW_RESTORE,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_HOTKEY, WM_INPUT, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW,
    WS_POPUP,
};

const CONTROL_CLASS_NAME: PCWSTR = w!("ZeroCrosshairControlClass");
const INSTANCE_MUTEX_NAME: PCWSTR = w!("Local\\ZeroCrosshair_SingleInstance_Mutex");
const WM_APP_OPEN_EDITOR: u32 = WM_APP + 4;
const FPS_TIMER_ID: usize = 0x5A43_0001;
const FPS_REFRESH_MS: u32 = 50;
// Bounded settle timer fired briefly after a game window opens in Auto mode
// (catches delayed 4:3 / DirectX exclusive fullscreen startups without requiring Alt+Tab,
// then kills itself immediately so steady-state CPU stays 0.0%).
const AUTO_RECHECK_TIMER_ID: usize = 0x5A43_0002;
const AUTO_RECHECK_INTERVAL_MS: u32 = 1000;
const AUTO_RECHECK_MAX_TICKS: u8 = 8;

/// Asks Windows to trim unused pageable working-set pages once the daemon enters idle sleep.
fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

struct DaemonState {
    control_hwnd: HWND,
    own_exe_lower: String,
    config: AppConfig,
    win32_backend: Win32LayeredBackend,
    gamebar_backend: Option<GameBarBackend>,
    active_is_gamebar: bool,
    fg_is_fullscreen_game: bool,
    auto_recheck_remaining: u8,
    fps_overlay: Option<FpsOverlayPresenter>,
    fps_etw: Option<FpsEtwMonitor>,
    fps_timer_active: bool,
    active_game_pid: u32,
    raw_input: AdsRawInput,
    tray: TrayIcon,
    taskbar_created_msg: u32,
    _hotkeys: HotkeysGuard,
    _hook: Option<ForegroundHook>,
    user_enabled: bool,
    desktop_hidden: bool,
    ads_hidden: bool,
    last_surface_w: i32,
    last_surface_h: i32,
    editor_child: Option<Child>,
    editor_hwnd: Option<HWND>,
}

impl DaemonState {
    fn effective_visible(&self) -> bool {
        self.user_enabled
            && self.config.active_profile().enabled
            && !self.desktop_hidden
            && !self.ads_hidden
    }

    fn resolve_wants_gamebar(&self) -> bool {
        match self.config.overlay_backend {
            OverlayBackendKind::Win32 => false,
            OverlayBackendKind::GameBar => self.gamebar_backend.is_some(),
            OverlayBackendKind::Auto => {
                self.fg_is_fullscreen_game
                    && self.gamebar_backend.is_some()
                    && GameBarBackend::is_widget_alive()
            }
        }
    }

    fn sync_visibility(&mut self) {
        self.active_is_gamebar = self.resolve_wants_gamebar();
        let should_show = self.effective_visible();

        // Strictly guarantee at most ONE backend is ever visible (zero double crosshair).
        if self.active_is_gamebar {
            if self.win32_backend.is_visible() {
                self.win32_backend.set_visible(false);
            }
            if let Some(ref mut gb) = self.gamebar_backend {
                if gb.is_visible() != should_show {
                    gb.set_visible(should_show);
                }
            }
        } else {
            if let Some(ref mut gb) = self.gamebar_backend {
                if gb.is_visible() {
                    gb.set_visible(false);
                }
            }
            if self.win32_backend.is_visible() != should_show {
                self.win32_backend.set_visible(should_show);
            }
        }
        self.sync_fps_subsystem(false);
    }

    fn arm_auto_recheck(&mut self) {
        if self.config.overlay_backend == OverlayBackendKind::Auto {
            self.auto_recheck_remaining = AUTO_RECHECK_MAX_TICKS;
            unsafe {
                let _ = SetTimer(
                    Some(self.control_hwnd),
                    AUTO_RECHECK_TIMER_ID,
                    AUTO_RECHECK_INTERVAL_MS,
                    None,
                );
            }
        }
    }

    fn stop_auto_recheck(&mut self) {
        if self.auto_recheck_remaining > 0 {
            self.auto_recheck_remaining = 0;
            unsafe {
                let _ = KillTimer(Some(self.control_hwnd), AUTO_RECHECK_TIMER_ID);
            }
        }
    }

    fn refresh_fullscreen_state(&mut self) {
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_invalid() {
            return;
        }
        if let Some(exe) = get_exe_name_for_hwnd(fg) {
            let exe_lower = exe.to_ascii_lowercase();
            if exe_lower == self.own_exe_lower {
                return;
            }
            let is_fs = is_fullscreen_game_window(fg, &exe_lower);
            if is_fs {
                self.stop_auto_recheck();
                if let Some(pid) = get_pid_for_hwnd(fg) {
                    if pid != 0 {
                        self.active_game_pid = pid;
                    }
                }
                if let Some((matched_id, _)) = self.config.resolve_profile_for_exe(&exe_lower) {
                    let matched_id = matched_id.to_string();
                    let changed = self.config.active_profile_id != matched_id;
                    self.config.active_profile_id = matched_id;
                    self.desktop_hidden = false;
                    if changed {
                        self.apply_active_profile();
                    }
                    self.sync_raw_input();
                } else if self.config.auto_detect_games {
                    let def_id = self.config.default_profile_id.clone();
                    let changed = self.config.active_profile_id != def_id;
                    self.config.active_profile_id = def_id;
                    self.desktop_hidden = false;
                    if changed {
                        self.apply_active_profile();
                    }
                    self.sync_raw_input();
                }
            }
            if is_fs != self.fg_is_fullscreen_game {
                self.fg_is_fullscreen_game = is_fs;
                self.sync_visibility();
            } else if self.config.overlay_backend == OverlayBackendKind::Auto {
                self.sync_visibility();
            }
        }
    }

    fn set_fps_timer(&mut self, enable: bool) {
        if self.fps_timer_active == enable {
            return;
        }
        if enable {
            let ok = unsafe {
                SetTimer(Some(self.control_hwnd), FPS_TIMER_ID, FPS_REFRESH_MS, None)
            };
            self.fps_timer_active = ok != 0;
        } else {
            unsafe {
                let _ = KillTimer(Some(self.control_hwnd), FPS_TIMER_ID);
            }
            self.fps_timer_active = false;
        }
    }

    fn sync_fps_subsystem(&mut self, force_redraw: bool) {
        if !self.config.fps.enabled {
            self.set_fps_timer(false);
            if let Some(ref mut ov) = self.fps_overlay {
                ov.set_visible(false);
            }
            self.fps_overlay = None;
            self.fps_etw = None;
            return;
        }

        let fps_was_none = self.fps_overlay.is_none();
        if fps_was_none {
            self.fps_overlay = FpsOverlayPresenter::create(self.config.overlay_backend).ok();
            if let Some(ref mut gb) = self.gamebar_backend {
                gb.pulse();
            }
        }
        if let Some(ref mut ov) = self.fps_overlay {
            ov.set_mode(self.config.overlay_backend, self.fg_is_fullscreen_game);
        }

        let should_show_fps = !self.desktop_hidden;
        if should_show_fps {
            if self.fps_etw.as_ref().is_some_and(|e| !e.is_alive()) {
                self.fps_etw = None;
            }
            if self.fps_etw.is_none() {
                self.fps_etw = FpsEtwMonitor::start(self.active_game_pid).ok();
            }
            if let Some(ref etw) = self.fps_etw {
                etw.set_target_pid(self.active_game_pid);
            }
            self.set_fps_timer(true);
            let fps_val = self.fps_etw.as_ref().and_then(|e| e.sample_fps());
            let mon_idx = self.config.active_profile().monitor_index;
            if let Some(ref mut ov) = self.fps_overlay {
                ov.update(fps_val, &self.config.fps, mon_idx, force_redraw);
                ov.set_visible(true);
            }
        } else {
            self.set_fps_timer(false);
            // Stop the on-demand ETW service cleanly whenever hidden on desktop (0% CPU/RAM),
            // so returning to a game always spins up a fresh active session (never a stale handle).
            self.fps_etw = None;
            if let Some(ref mut ov) = self.fps_overlay {
                ov.set_visible(false);
            }
        }
    }

    fn tick_fps_counter(&mut self) {
        if !self.config.fps.enabled || self.desktop_hidden {
            self.set_fps_timer(false);
            return;
        }
        if self.active_game_pid == 0 {
            let fg = unsafe { GetForegroundWindow() };
            if !fg.is_invalid() {
                let is_own = get_exe_name_for_hwnd(fg)
                    .map(|e| e.to_ascii_lowercase() == self.own_exe_lower)
                    .unwrap_or(false);
                if !is_own {
                    if let Some(pid) = get_pid_for_hwnd(fg) {
                        self.active_game_pid = pid;
                    }
                }
            }
        }
        if self.fps_etw.as_ref().is_some_and(|e| !e.is_alive()) {
            self.fps_etw = None;
        }
        if self.fps_etw.is_none()
            && FpsEtwMonitor::telemetry_mode() != crate::fps_etw::FpsTelemetryMode::NeedsSetup
        {
            self.fps_etw = FpsEtwMonitor::start(self.active_game_pid).ok();
        }
        if let Some(ref etw) = self.fps_etw {
            etw.set_target_pid(self.active_game_pid);
        }
        let fps_val = self.fps_etw.as_ref().and_then(|e| e.sample_fps());
        let mon_idx = self.config.active_profile().monitor_index;
        if let Some(ref mut ov) = self.fps_overlay {
            ov.update(fps_val, &self.config.fps, mon_idx, false);
        }
    }

    fn sync_raw_input(&mut self) {
        let wants_ads = self.config.active_profile().ocultar_al_apuntar && !self.desktop_hidden;
        self.raw_input.set_enabled(self.control_hwnd, wants_ads);
        if !wants_ads {
            self.ads_hidden = false;
        }
    }

    fn apply_active_profile(&mut self) {
        let profile = self.config.active_profile().clone();
        let surface = render_profile_bgra(&profile);
        let sw = surface.width as i32;
        let sh = surface.height as i32;
        self.last_surface_w = sw;
        self.last_surface_h = sh;

        let monitors = enumerate_monitors();
        let (x, y) = if let Some(mon) = select_monitor(&monitors, profile.monitor_index) {
            compute_centered_origin(mon, sw, sh, profile.offset_x, profile.offset_y)
        } else {
            (0, 0)
        };

        self.win32_backend.set_offsets(profile.offset_x, profile.offset_y);
        let _ = self.win32_backend.apply_surface(&surface, x, y);

        if let Some(ref mut gb) = self.gamebar_backend {
            gb.set_offsets(profile.offset_x, profile.offset_y);
            let _ = gb.apply_surface(&surface, x, y);
        }
    }

    fn switch_backend(&mut self, kind: OverlayBackendKind) {
        self.config.overlay_backend = kind;
        if kind == OverlayBackendKind::Win32 {
            if let Some(ref mut gb) = self.gamebar_backend {
                gb.set_visible(false);
            }
            self.gamebar_backend = None;
        } else if self.gamebar_backend.is_none() {
            self.gamebar_backend = GameBarBackend::create().ok();
        }
        self.apply_active_profile();
        self.sync_visibility();
        self.sync_fps_subsystem(true);
        trim_working_set();
    }

    fn reposition_overlay(&mut self) {
        let profile = self.config.active_profile();
        let mon_idx = profile.monitor_index;
        let monitors = enumerate_monitors();
        if let Some(mon) = select_monitor(&monitors, mon_idx) {
            let (x, y) = compute_centered_origin(
                mon,
                self.last_surface_w,
                self.last_surface_h,
                profile.offset_x,
                profile.offset_y,
            );
            let _ = self
                .win32_backend
                .set_position(x, y, self.last_surface_w, self.last_surface_h);
            if let Some(ref mut gb) = self.gamebar_backend {
                let _ = gb.set_position(x, y, self.last_surface_w, self.last_surface_h);
            }
        }
        if let Some(ref mut ov) = self.fps_overlay {
            ov.reposition(&self.config.fps, mon_idx);
        }
    }

    fn handle_foreground_hwnd(&mut self, fg_hwnd: HWND) {
        if fg_hwnd.is_invalid() {
            return;
        }
        let pid = get_pid_for_hwnd(fg_hwnd).unwrap_or(0);
        if let Some(exe) = get_exe_name_for_hwnd(fg_hwnd) {
            let exe_lower = exe.to_ascii_lowercase();
            if exe_lower == self.own_exe_lower {
                return;
            }
            self.ads_hidden = false;
            let is_fs = is_fullscreen_game_window(fg_hwnd, &exe_lower);

            // 1. Exact linked game profile match (O(1) HashMap lookup).
            if let Some((matched_id, _)) = self.config.resolve_profile_for_exe(&exe_lower) {
                let matched_id = matched_id.to_string();
                let changed = self.config.active_profile_id != matched_id;
                self.config.active_profile_id = matched_id;
                self.desktop_hidden = false;
                self.fg_is_fullscreen_game = is_fs;
                self.active_game_pid = pid;
                if changed {
                    self.apply_active_profile();
                }
                self.sync_raw_input();
                self.sync_visibility();
                if is_fs {
                    self.stop_auto_recheck();
                } else {
                    self.arm_auto_recheck();
                }
                trim_working_set();
                return;
            }

            // 2. Automatic fullscreen / borderless game detection (activates DEFAULT profile).
            if self.config.auto_detect_games && is_fs {
                let def_id = self.config.default_profile_id.clone();
                let changed = self.config.active_profile_id != def_id;
                self.config.active_profile_id = def_id;
                self.desktop_hidden = false;
                self.fg_is_fullscreen_game = true;
                self.active_game_pid = pid;
                if changed {
                    self.apply_active_profile();
                }
                self.sync_raw_input();
                self.sync_visibility();
                self.stop_auto_recheck();
                trim_working_set();
                return;
            }
        }

        self.ads_hidden = false;
        self.fg_is_fullscreen_game = false;
        if self.config.auto_detect_games && self.config.overlay_backend == OverlayBackendKind::Auto {
            // Brief settle window in case a freshly launched game is transitioning to fullscreen.
            self.arm_auto_recheck();
        } else {
            self.stop_auto_recheck();
        }
        if self.config.ocultar_en_escritorio {
            self.desktop_hidden = true;
            self.active_game_pid = 0;
            self.raw_input.set_enabled(self.control_hwnd, false);
            self.sync_visibility();
            trim_working_set();
        } else {
            self.desktop_hidden = false;
            self.active_game_pid = pid;
            self.sync_raw_input();
            self.sync_visibility();
        }
    }

    fn open_or_focus_editor(&mut self) {
        if let Some(child) = self.editor_child.as_mut() {
            match child.try_wait() {
                Ok(None) => {
                    if let Some(ehwnd) = self.editor_hwnd {
                        if unsafe { IsWindow(Some(ehwnd)) }.as_bool() {
                            unsafe {
                                let _ = ShowWindow(ehwnd, SW_RESTORE);
                                let _ = SetForegroundWindow(ehwnd);
                            }
                        }
                    }
                    return;
                }
                _ => {
                    self.editor_child = None;
                    self.editor_hwnd = None;
                }
            }
        }

        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let spawned = Command::new(exe)
            .arg("--editor")
            .arg("--overlay-hwnd")
            .arg((self.control_hwnd.0 as isize).to_string())
            .arg("--active-profile")
            .arg(&self.config.active_profile_id)
            .arg("--overlay-visible")
            .arg(if self.user_enabled { "1" } else { "0" })
            .spawn();

        if let Ok(child) = spawned {
            self.editor_child = Some(child);
            self.editor_hwnd = None;
        }
    }

    fn close_editor_child(&mut self) {
        if let Some(ehwnd) = self.editor_hwnd.take() {
            if unsafe { IsWindow(Some(ehwnd)) }.as_bool() {
                unsafe {
                    let _ = PostMessageW(Some(ehwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        if let Some(mut child) = self.editor_child.take() {
            for _ in 0..10 {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }

    fn handle_ipc(&mut self, msg: IpcMessage) {
        match msg {
            IpcMessage::PreviewProfile {
                profile_id,
                mut profile,
            } => {
                profile.clamp_fields();
                self.config.profiles.insert(profile_id.clone(), profile);
                self.config.active_profile_id = profile_id;
                self.desktop_hidden = false;
                self.ads_hidden = false;
                self.apply_active_profile();
                self.sync_raw_input();
                self.sync_visibility();
            }
            IpcMessage::ReloadConfig { active_profile_id } => {
                self.config = AppConfig::load_or_default();
                let key = active_profile_id.to_ascii_lowercase();
                if self.config.profiles.contains_key(&key) {
                    self.config.active_profile_id = key;
                }
                let desired_kind = self.config.overlay_backend;
                self.desktop_hidden = false;
                self.ads_hidden = false;
                self.switch_backend(desired_kind);
                self.sync_raw_input();
                trim_working_set();
            }
            IpcMessage::ToggleOverlay => {
                self.user_enabled = !self.user_enabled;
                self.sync_visibility();
            }
            IpcMessage::SetDesktopAutoHide(enabled) => {
                self.config.ocultar_en_escritorio = enabled;
                if !enabled {
                    self.desktop_hidden = false;
                    self.sync_visibility();
                }
            }
            IpcMessage::SetAutoDetectGames(enabled) => {
                self.config.auto_detect_games = enabled;
            }
            IpcMessage::SetOverlayBackend(kind) => {
                self.switch_backend(kind);
            }
            IpcMessage::SetFpsConfig(mut fps_cfg) => {
                fps_cfg.clamp_fields();
                self.config.fps = fps_cfg;
                if self.config.fps.enabled {
                    self.desktop_hidden = false;
                }
                self.sync_fps_subsystem(true);
                if let Some(ref mut gb) = self.gamebar_backend {
                    gb.pulse();
                }
            }
            IpcMessage::RegisterEditorHwnd(raw) => {
                if raw != 0 {
                    self.editor_hwnd = Some(HWND(raw as *mut c_void));
                }
            }
        }
    }
}

/// Runs the Layer 1 Win32 daemon (`GetMessageW` idle loop, 0% CPU, ~2–4 MB RAM).
pub fn run_daemon(start_in_tray: bool) -> Result<(), String> {
    let raw_mutex = unsafe { CreateMutexW(None, false, INSTANCE_MUTEX_NAME) }
        .map_err(|e| format!("CreateMutexW failed: {e}"))?;
    let _mutex_guard = OwnedHandle(raw_mutex);

    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if let Ok(existing) = unsafe { FindWindowW(CONTROL_CLASS_NAME, None) } {
            if !existing.is_invalid() {
                unsafe {
                    let _ = PostMessageW(Some(existing), WM_APP_OPEN_EDITOR, WPARAM(0), LPARAM(0));
                }
            }
        }
        return Ok(());
    }

    let hmodule = unsafe { GetModuleHandleW(None) }
        .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    let hinstance = hmodule.into();

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(control_wnd_proc),
        hInstance: hinstance,
        lpszClassName: CONTROL_CLASS_NAME,
        ..Default::default()
    };
    let _ = unsafe { RegisterClassExW(&wc) };

    let control_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            CONTROL_CLASS_NAME,
            w!("ZeroCrosshairControl"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            Some(HMENU::default()),
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW(control) failed: {e}"))?;

    struct ControlHwndGuard(HWND);
    impl Drop for ControlHwndGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() && unsafe { IsWindow(Some(self.0)) }.as_bool() {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }
    let _control_guard = ControlHwndGuard(control_hwnd);

    let config = AppConfig::load_or_default();
    let own_exe_lower = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_ascii_lowercase()))
        .unwrap_or_else(|| "zero_crosshair.exe".to_string());

    let win32_backend = Win32LayeredBackend::create(Some(control_hwnd))?;
    let gamebar_backend = if config.overlay_backend != OverlayBackendKind::Win32 {
        GameBarBackend::create().ok()
    } else {
        None
    };
    let tray = TrayIcon::create(control_hwnd)?;
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let hotkeys = HotkeysGuard::register(control_hwnd);
    let hook = ForegroundHook::install(control_hwnd).ok();

    let state_box = Box::new(RefCell::new(DaemonState {
        control_hwnd,
        own_exe_lower,
        config,
        win32_backend,
        gamebar_backend,
        active_is_gamebar: false,
        fg_is_fullscreen_game: false,
        auto_recheck_remaining: 0,
        fps_overlay: None,
        fps_etw: None,
        fps_timer_active: false,
        active_game_pid: 0,
        raw_input: AdsRawInput::new(),
        tray,
        taskbar_created_msg,
        _hotkeys: hotkeys,
        _hook: hook,
        user_enabled: true,
        desktop_hidden: false,
        ads_hidden: false,
        last_surface_w: 64,
        last_surface_h: 64,
        editor_child: None,
        editor_hwnd: None,
    }));

    let state_ptr = Box::into_raw(state_box);
    unsafe {
        SetWindowLongPtrW(control_hwnd, GWLP_USERDATA, state_ptr as isize);
    }

    {
        let mut st = unsafe { &*state_ptr }.borrow_mut();
        st.apply_active_profile();
        let fg = unsafe { GetForegroundWindow() };
        st.handle_foreground_hwnd(fg);
        trim_working_set();
        if !start_in_tray {
            st.open_or_focus_editor();
        }
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Reclaim DaemonState cleanly after WM_DESTROY cleared GWLP_USERDATA.
    let mut state = unsafe { Box::from_raw(state_ptr) };
    state.get_mut().close_editor_child();
    drop(state);

    Ok(())
}

unsafe extern "system" fn control_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr_raw == 0 {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let cell = unsafe { &*(ptr_raw as *const RefCell<DaemonState>) };

    match msg {
        WM_APP_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONDBLCLK {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.open_or_focus_editor();
                }
            } else if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                let enabled = cell.try_borrow().map(|s| s.user_enabled).unwrap_or(true);
                TrayIcon::show_context_menu_for(hwnd, enabled);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            if cmd == IDM_OPEN_EDITOR {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.open_or_focus_editor();
                }
            } else if cmd == IDM_TOGGLE_OVERLAY {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.user_enabled = !st.user_enabled;
                    st.sync_visibility();
                }
            } else if cmd == IDM_EXIT {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.close_editor_child();
                }
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            let id = wparam.0 as i32;
            if id == HOTKEY_TOGGLE_OVERLAY {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.user_enabled = !st.user_enabled;
                    st.sync_visibility();
                }
            } else if id == HOTKEY_OPEN_EDITOR {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.open_or_focus_editor();
                }
            } else if id == HOTKEY_EXIT {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.close_editor_child();
                }
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_INPUT => {
            if let Some(ads_down) = AdsRawInput::process_wm_input(lparam) {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.ads_hidden = ads_down;
                    st.sync_visibility();
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_APP_FOREGROUND_CHANGED => {
            let fg_hwnd = HWND(wparam.0 as *mut c_void);
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.handle_foreground_hwnd(fg_hwnd);
            }
            LRESULT(0)
        }
        WM_APP_DISPLAY_CHANGED | WM_DISPLAYCHANGE | WM_DPICHANGED => {
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.reposition_overlay();
                st.refresh_fullscreen_state();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == FPS_TIMER_ID {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.tick_fps_counter();
                }
            } else if wparam.0 == AUTO_RECHECK_TIMER_ID {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    if st.auto_recheck_remaining <= 1 {
                        st.stop_auto_recheck();
                    } else {
                        st.auto_recheck_remaining -= 1;
                    }
                    st.refresh_fullscreen_state();
                }
            }
            LRESULT(0)
        }
        WM_APP_OPEN_EDITOR => {
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.open_or_focus_editor();
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            if let Some(ipc_msg) = parse_ipc(lparam) {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.handle_ipc(ipc_msg);
                }
                return LRESULT(1);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.close_editor_child();
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => {
            if msg >= 0xC000 {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    if msg == st.taskbar_created_msg {
                        st.tray.re_register();
                        return LRESULT(0);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer1_subsystems_initialize_and_clean_up() {
        let hmodule = unsafe { GetModuleHandleW(None) }.expect("GetModuleHandleW");
        let hinstance = hmodule.into();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(control_wnd_proc),
            hInstance: hinstance,
            lpszClassName: CONTROL_CLASS_NAME,
            ..Default::default()
        };
        let _ = unsafe { RegisterClassExW(&wc) };

        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                CONTROL_CLASS_NAME,
                w!("ZeroCrosshairTestControl"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                Some(HMENU::default()),
                Some(hinstance),
                None,
            )
        }
        .expect("CreateWindowExW(control)");

        let mut backend = Win32LayeredBackend::create(Some(hwnd)).expect("Win32LayeredBackend::create");
        let surface = render_profile_bgra(&AppConfig::default().active_profile().clone());
        backend.apply_surface(&surface, 0, 0).expect("apply_surface");
        let _tray = TrayIcon::create(hwnd).expect("TrayIcon::create");
        let _hotkeys = HotkeysGuard::register(hwnd);
        let _hook = ForegroundHook::install(hwnd).expect("ForegroundHook::install");

        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
