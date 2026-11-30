//! Anti-cheat-safe foreground process detection (`SetWinEventHook` + `PROCESS_QUERY_LIMITED_INFORMATION`)
//! and open window enumeration for linking games in the UI.

use crate::win32_raii::OwnedHandle;
use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::{w, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_G,
    VK_LWIN,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, ShellExecuteW, QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, PostMessageW, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, GWL_STYLE,
    SW_SHOWNORMAL, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WS_CAPTION,
    WS_EX_TOOLWINDOW, WS_THICKFRAME,
};

/// Custom message posted when a foreign foreground window becomes active.
pub const WM_APP_FOREGROUND_CHANGED: u32 = WM_APP + 1;

static HOOK_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);

/// Returns the owning Win32 process ID for `hwnd` (zero memory access, anti-cheat safe).
pub fn get_pid_for_hwnd(hwnd: HWND) -> Option<u32> {
    if hwnd.is_invalid() {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        None
    } else {
        Some(pid)
    }
}

/// Returns the executable basename (preserving case, e.g. `cs2.exe`) for `hwnd` using strictly
/// `PROCESS_QUERY_LIMITED_INFORMATION` — zero memory reads, zero DLL injection.
pub fn get_exe_name_for_hwnd(hwnd: HWND) -> Option<String> {
    let pid = get_pid_for_hwnd(hwnd)?;

    let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let handle = OwnedHandle(raw_handle);

    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle.0,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    if ok.is_err() || len == 0 {
        return None;
    }

    let full_path = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&full_path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
}

fn is_non_game_app(exe_lower: &str) -> bool {
    is_shell_noise(exe_lower)
        || matches!(
            exe_lower,
            "chrome.exe"
                | "msedge.exe"
                | "firefox.exe"
                | "brave.exe"
                | "opera.exe"
                | "vivaldi.exe"
                | "discord.exe"
                | "steam.exe"
                | "steamwebhelper.exe"
                | "epicgameslauncher.exe"
                | "riotclientux.exe"
                | "riotclientservices.exe"
                | "code.exe"
                | "antigravity.exe"
                | "devenv.exe"
                | "cmd.exe"
                | "powershell.exe"
                | "pwsh.exe"
                | "windowsterminal.exe"
                | "notepad.exe"
                | "taskmgr.exe"
                | "spotify.exe"
                | "whatsapp.root.exe"
                | "telegram.exe"
                | "gamebar.exe"
                | "gamebarftserver.exe"
                | "wallpaper32.exe"
                | "wallpaper64.exe"
                | "vlc.exe"
                | "mpv.exe"
                | "obs64.exe"
                | "nvidia share.exe"
        )
}

/// Detects whether a foreground window is a fullscreen or borderless-fullscreen game
/// using pure Win32 window geometry + `SHQueryUserNotificationState` (0% polling, anti-cheat safe).
pub fn is_fullscreen_game_window(hwnd: HWND, exe_lower: &str) -> bool {
    if hwnd.is_invalid() || is_non_game_app(exe_lower) {
        return false;
    }
    if unsafe { IsIconic(hwnd) }.as_bool() || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return false;
    }

    // D3D exclusive fullscreen is immediately reported by Windows Shell even while a 4:3
    // display-mode switch is still settling (`GetWindowRect` may briefly lag behind).
    if let Ok(state) = unsafe { SHQueryUserNotificationState() } {
        if state == QUNS_RUNNING_D3D_FULL_SCREEN {
            return true;
        }
    }

    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return false;
    }
    let win_w = rc.right - rc.left;
    let win_h = rc.bottom - rc.top;
    if win_w < 640 || win_h < 480 {
        return false;
    }

    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
        return false;
    }
    let mon = mi.rcMonitor;
    let mon_w = (mon.right - mon.left).max(1);
    let mon_h = (mon.bottom - mon.top).max(1);

    let covers_monitor = rc.left <= mon.left + 2
        && rc.top <= mon.top + 2
        && rc.right >= mon.right - 2
        && rc.bottom >= mon.bottom - 2;
    if !covers_monitor {
        return false;
    }

    if let Ok(state) = unsafe { SHQueryUserNotificationState() } {
        if state == QUNS_BUSY {
            return true;
        }
    }

    // Borderless fullscreen game windows cover rcMonitor without standard caption + sizing frame.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    let has_standard_frame = (style & WS_CAPTION.0) != 0 && (style & WS_THICKFRAME.0) != 0;
    !has_standard_frame && win_w >= mon_w - 4 && win_h >= mon_h - 4
}

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE_NAME: PCWSTR = w!("ZeroCrosshair");

/// Checks whether `ZeroCrosshair` is configured to start automatically in tray at Windows logon.
pub fn is_autostart_enabled() -> bool {
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), KEY_QUERY_VALUE, &mut hkey) }
        .is_err()
    {
        return false;
    }
    let mut size: u32 = 0;
    let exists = unsafe {
        RegQueryValueExW(hkey, RUN_VALUE_NAME, None, None, None, Some(&mut size))
    }
    .is_ok()
        && size > 2;
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    exists
}

/// Enables or disables automatic startup in tray (`--tray`) via `HKCU\...\Run` (no admin required).
pub fn set_autostart_enabled(enabled: bool) -> bool {
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), KEY_SET_VALUE, &mut hkey) }
        .is_err()
    {
        return false;
    }
    let ok = if enabled {
        if let Ok(exe) = std::env::current_exe() {
            let cmd = format!("\"{}\" --tray", exe.display());
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    wide.as_ptr().cast::<u8>(),
                    wide.len() * size_of::<u16>(),
                )
            };
            unsafe { RegSetValueExW(hkey, RUN_VALUE_NAME, Some(0), REG_SZ, Some(bytes)) }.is_ok()
        } else {
            false
        }
    } else {
        unsafe { RegDeleteValueW(hkey, RUN_VALUE_NAME) }.is_ok()
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    ok
}

fn reg_set_hkcu_dword(subkey: PCWSTR, value_name: PCWSTR, value: u32) -> bool {
    let mut hkey = HKEY::default();
    if unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    }
    .is_err()
    {
        return false;
    }
    let bytes = value.to_le_bytes();
    let ok = unsafe { RegSetValueExW(hkey, value_name, Some(0), REG_DWORD, Some(&bytes)) }.is_ok();
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    ok
}

/// Returns true if Xbox Game Bar (`ms-gamebar:` protocol) is installed on this PC.
pub fn is_gamebar_installed() -> bool {
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CLASSES_ROOT,
            w!("ms-gamebar"),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    }
    .is_ok()
    {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        true
    } else {
        false
    }
}

/// Enables Xbox Game Bar (`Win + G`) on optimized/LTSC Windows while strictly keeping
/// all background clip/audio/microphone recording OFF (0 performance impact, no Admin needed).
pub fn enable_gamebar_no_recording() -> bool {
    let dvr = w!("Software\\Microsoft\\Windows\\CurrentVersion\\GameDVR");
    let gcs = w!("System\\GameConfigStore");
    let ok1 = reg_set_hkcu_dword(dvr, w!("AppCaptureEnabled"), 1);
    let ok2 = reg_set_hkcu_dword(gcs, w!("GameDVR_Enabled"), 1);
    let _ = reg_set_hkcu_dword(dvr, w!("HistoricalCaptureEnabled"), 0);
    let _ = reg_set_hkcu_dword(dvr, w!("AudioCaptureEnabled"), 0);
    let _ = reg_set_hkcu_dword(dvr, w!("MicrophoneCaptureEnabled"), 0);
    let _ = reg_set_hkcu_dword(dvr, w!("CursorCaptureEnabled"), 0);
    ok1 && ok2
}

/// Opens a Windows shell URI such as `ms-gamingoverlay:` or the Microsoft Store Game Bar page.
pub fn open_shell_uri(uri: &str) {
    let wide: Vec<u16> = uri.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

/// Triggers the native Windows `Win + G` overlay directly via `SendInput`,
/// falling back to the `ms-gamingoverlay:` protocol if synthetic input is blocked.
pub fn open_gamebar_native() -> bool {
    let key_input = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                ..Default::default()
            },
        },
    };
    let inputs = [
        key_input(VK_LWIN, false),
        key_input(VK_G, false),
        key_input(VK_G, true),
        key_input(VK_LWIN, true),
    ];
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent == inputs.len() as u32 {
        true
    } else {
        open_shell_uri("ms-gamingoverlay:");
        false
    }
}

/// Out-of-context WinEvent hook listening exclusively to `EVENT_SYSTEM_FOREGROUND` (0% polling).
pub struct ForegroundHook {
    hook: HWINEVENTHOOK,
}

impl ForegroundHook {
    /// Installs `EVENT_SYSTEM_FOREGROUND` hook posting `WM_APP_FOREGROUND_CHANGED` to `control_hwnd`.
    pub fn install(control_hwnd: HWND) -> Result<Self, String> {
        HOOK_TARGET_HWND.store(control_hwnd.0 as isize, Ordering::Release);
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if hook.is_invalid() {
            HOOK_TARGET_HWND.store(0, Ordering::Release);
            return Err("SetWinEventHook(EVENT_SYSTEM_FOREGROUND) failed".to_string());
        }
        Ok(Self { hook })
    }
}

impl Drop for ForegroundHook {
    fn drop(&mut self) {
        HOOK_TARGET_HWND.store(0, Ordering::Release);
        if !self.hook.is_invalid() {
            unsafe {
                let _ = UnhookWinEvent(self.hook);
            }
        }
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND || hwnd.is_invalid() {
        return;
    }
    let target_raw = HOOK_TARGET_HWND.load(Ordering::Acquire);
    if target_raw != 0 {
        let target = HWND(target_raw as *mut c_void);
        unsafe {
            let _ = PostMessageW(
                Some(target),
                WM_APP_FOREGROUND_CHANGED,
                WPARAM(hwnd.0 as usize),
                LPARAM(0),
            );
        }
    }
}

/// Visible open application window candidate for binding a game profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindowEntry {
    pub title: String,
    pub executable: String,
    pub exe_lower: String,
}

struct EnumWindowsCtx {
    own_exe_lower: String,
    seen_exes: HashSet<String>,
    entries: Vec<OpenWindowEntry>,
}

fn is_shell_noise(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "explorer.exe"
            | "textinputhost.exe"
            | "applicationframehost.exe"
            | "searchhost.exe"
            | "shellexperiencehost.exe"
            | "startmenuexperiencehost.exe"
            | "lockapp.exe"
            | "systemsettings.exe"
    )
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumWindowsCtx) };

    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }

    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }

    let mut title_buf = [0u16; 256];
    let title_len = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
    if title_len <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&title_buf[..title_len as usize])
        .trim()
        .to_string();
    if title.is_empty() {
        return BOOL(1);
    }

    if let Some(exe) = get_exe_name_for_hwnd(hwnd) {
        let exe_lower = exe.to_ascii_lowercase();
        if exe_lower == ctx.own_exe_lower || is_shell_noise(&exe_lower) {
            return BOOL(1);
        }
        if ctx.seen_exes.insert(exe_lower.clone()) {
            ctx.entries.push(OpenWindowEntry {
                title,
                executable: exe,
                exe_lower,
            });
        }
    }

    BOOL(1)
}

/// Safely enumerates currently visible application windows and their executable names.
pub fn enumerate_open_game_windows() -> Vec<OpenWindowEntry> {
    let own_exe_lower = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_ascii_lowercase()))
        .unwrap_or_else(|| "zero_crosshair.exe".to_string());

    let mut ctx = EnumWindowsCtx {
        own_exe_lower,
        seen_exes: HashSet::new(),
        entries: Vec::new(),
    };

    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_proc),
            LPARAM((&mut ctx as *mut EnumWindowsCtx) as isize),
        );
    }

    ctx.entries
        .sort_by_key(|a| a.title.to_ascii_lowercase());
    ctx.entries
}
