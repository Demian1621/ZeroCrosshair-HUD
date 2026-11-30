//! Global Win32 hotkeys (`RegisterHotKey`) and conditional zero-allocation Raw Input
//! (`RIDEV_INPUTSINK`) for hiding the crosshair while aiming down sights (right mouse button).

use std::ffi::c_void;
use std::mem::size_of;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    RI_MOUSE_RIGHT_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_UP,
};

pub const HOTKEY_TOGGLE_OVERLAY: i32 = 1;
pub const HOTKEY_OPEN_EDITOR: i32 = 2;
pub const HOTKEY_EXIT: i32 = 3;

/// RAII guard for global hotkeys (`Ctrl+Alt+X`, `Ctrl+Alt+E`, `Ctrl+Alt+Q`).
pub struct HotkeysGuard {
    hwnd: HWND,
    registered_ids: Vec<i32>,
}

impl HotkeysGuard {
    /// Registers global hotkeys targeting `control_hwnd`.
    pub fn register(control_hwnd: HWND) -> Self {
        let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        let specs = [
            (HOTKEY_TOGGLE_OVERLAY, b'X' as u32),
            (HOTKEY_OPEN_EDITOR, b'E' as u32),
            (HOTKEY_EXIT, b'Q' as u32),
        ];

        let mut registered_ids = Vec::with_capacity(specs.len());
        for (id, vk) in specs {
            if unsafe { RegisterHotKey(Some(control_hwnd), id, mods, vk) }.is_ok() {
                registered_ids.push(id);
            }
        }

        Self {
            hwnd: control_hwnd,
            registered_ids,
        }
    }
}

impl Drop for HotkeysGuard {
    fn drop(&mut self) {
        for &id in &self.registered_ids {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
            }
        }
    }
}

/// Conditional Raw Input mouse listener registered ONLY when the active profile
/// has `ocultar_al_apuntar` enabled.
pub struct AdsRawInput {
    enabled: bool,
}

impl AdsRawInput {
    pub fn new() -> Self {
        Self { enabled: false }
    }

    /// Registers (`RIDEV_INPUTSINK`) or unregisters (`RIDEV_REMOVE`) Raw Input for mouse events.
    pub fn set_enabled(&mut self, control_hwnd: HWND, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        let rid = if enabled {
            RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x02,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: control_hwnd,
            }
        } else {
            RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x02,
                dwFlags: RIDEV_REMOVE,
                hwndTarget: HWND::default(),
            }
        };

        if unsafe { RegisterRawInputDevices(&[rid], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok() {
            self.enabled = enabled;
        } else if !enabled {
            self.enabled = false;
        }
    }

    /// Parses a `WM_INPUT` message without heap allocation.
    /// Returns `Some(true)` on right-button press (ADS engaged), `Some(false)` on release.
    pub fn process_wm_input(lparam: LPARAM) -> Option<bool> {
        let mut raw = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let copied = unsafe {
            GetRawInputData(
                HRAWINPUT(lparam.0 as *mut c_void),
                RID_INPUT,
                Some((&mut raw as *mut RAWINPUT).cast()),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if copied == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
            return None;
        }

        let flags = unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags };
        if (flags & RI_MOUSE_RIGHT_BUTTON_DOWN as u16) != 0 {
            Some(true)
        } else if (flags & RI_MOUSE_RIGHT_BUTTON_UP as u16) != 0 {
            Some(false)
        } else {
            None
        }
    }
}

impl Drop for AdsRawInput {
    fn drop(&mut self) {
        if self.enabled {
            self.set_enabled(HWND::default(), false);
        }
    }
}
