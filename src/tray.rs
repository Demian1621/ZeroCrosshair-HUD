//! Native Win32 System Tray icon (`Shell_NotifyIconW`) with programmatically generated
//! tactical reticle `HICON` and zero-dependency context menu.

use crate::win32_raii::{OwnedBitmap, OwnedIcon, OwnedMenu, ScreenDc};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::copy_nonoverlapping;
use windows::core::{w, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, GetCursorPos, PostMessageW,
    SetForegroundWindow, TrackPopupMenu, ICONINFO, MF_CHECKED, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_NULL,
};

/// Callback message sent to the hidden control window for tray mouse events.
pub const WM_APP_TRAY: u32 = WM_APP + 2;

pub const IDM_OPEN_EDITOR: usize = 1001;
pub const IDM_TOGGLE_OVERLAY: usize = 1002;
pub const IDM_EXIT: usize = 1003;

const TRAY_UID: u32 = 1;

/// Owns the Win32 `NOTIFYICONDATAW` registration and its `HICON`.
pub struct TrayIcon {
    hwnd: HWND,
    icon: OwnedIcon,
    registered: bool,
}

impl TrayIcon {
    /// Creates a tactical reticle icon and registers it in the Windows notification area if a
    /// taskbar shell is available; if not, `re_register()` handles late `TaskbarCreated` arrival.
    pub fn create(control_hwnd: HWND) -> Result<Self, String> {
        let icon = build_reticle_icon()?;
        let mut tray = Self {
            hwnd: control_hwnd,
            icon,
            registered: false,
        };
        let _ = tray.add_icon();
        Ok(tray)
    }

    fn add_icon(&mut self) -> bool {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: self.icon.0,
            ..Default::default()
        };

        let tip: Vec<u16> = "ZeroCrosshair — HUD de Óptica Táctica"
            .encode_utf16()
            .collect();
        let copy_len = tip.len().min(nid.szTip.len().saturating_sub(1));
        nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
        self.registered = ok;
        ok
    }

    /// Re-registers the tray icon (for example when `explorer.exe` broadcasts `TaskbarCreated`).
    pub fn re_register(&mut self) {
        let _ = self.add_icon();
    }

    /// Displays the native Win32 context menu at the cursor position without holding a `&TrayIcon` borrow.
    pub fn show_context_menu_for(control_hwnd: HWND, overlay_enabled: bool) {
        let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };
        let menu = OwnedMenu(hmenu);

        let toggle_flags = MF_STRING
            | if overlay_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };

        unsafe {
            let _ = AppendMenuW(
                menu.0,
                MF_STRING,
                IDM_OPEN_EDITOR,
                w!("Abrir editor\tCtrl+Alt+E"),
            );
            let _ = AppendMenuW(menu.0, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(
                menu.0,
                toggle_flags,
                IDM_TOGGLE_OVERLAY,
                w!("Activar/Desactivar mira\tCtrl+Alt+X"),
            );
            let _ = AppendMenuW(menu.0, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu.0, MF_STRING, IDM_EXIT, w!("Salir\tCtrl+Alt+Q"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(control_hwnd);
            let _ = TrackPopupMenu(
                menu.0,
                TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                Some(0),
                control_hwnd,
                None,
            );
            let _ = PostMessageW(Some(control_hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }
}

fn build_reticle_icon() -> Result<OwnedIcon, String> {
    const SIZE: i32 = 32;
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = ((y * SIZE + x) * 4) as usize;

            let in_box = (2..30).contains(&x) && (2..30).contains(&y);
            let is_border = in_box && (x == 2 || x == 29 || y == 2 || y == 29);

            let is_center_dot = (15..=16).contains(&x) && (15..=16).contains(&y);
            let is_h_arm = (15..=16).contains(&y) && ((5..=11).contains(&x) || (20..=26).contains(&x));
            let is_v_arm = (15..=16).contains(&x) && ((5..=11).contains(&y) || (20..=26).contains(&y));

            let [b, g, r, a] = if is_center_dot || is_h_arm || is_v_arm {
                [0x88, 0xFF, 0x2B, 0xFF] // #2BFF88
            } else if is_border {
                [0x30, 0x2B, 0x26, 0xFF] // #262B30
            } else if in_box {
                [0x12, 0x10, 0x0E, 0xFF] // #0E1012
            } else {
                [0, 0, 0, 0]
            };

            pixels[idx] = b;
            pixels[idx + 1] = g;
            pixels[idx + 2] = r;
            pixels[idx + 3] = a;
        }
    }

    let screen_dc = ScreenDc::acquire()?;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let hbm_color = unsafe {
        CreateDIBSection(
            Some(screen_dc.0),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        )
    }
    .map_err(|e| format!("CreateDIBSection(tray icon) failed: {e}"))?;
    let color_bmp = OwnedBitmap(hbm_color);

    if bits_ptr.is_null() {
        return Err("CreateDIBSection(tray icon) returned null pointer".to_string());
    }
    unsafe {
        copy_nonoverlapping(pixels.as_ptr(), bits_ptr.cast::<u8>(), pixels.len());
    }

    let hbm_mask = unsafe { CreateBitmap(SIZE, SIZE, 1, 1, None) };
    if hbm_mask.is_invalid() {
        return Err("CreateBitmap(tray mask) failed".to_string());
    }
    let mask_bmp = OwnedBitmap(hbm_mask);

    let icon_info = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp.0,
        hbmColor: color_bmp.0,
    };

    let hicon = unsafe { CreateIconIndirect(&icon_info) }
        .map_err(|e| format!("CreateIconIndirect failed: {e}"))?;
    Ok(OwnedIcon(hicon))
}
