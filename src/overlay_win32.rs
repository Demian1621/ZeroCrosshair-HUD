//! Pure Win32 layered overlay window implementing `OverlayBackend`.
//! Zero polling, zero render loop: pushes premultiplied BGRA bitmaps via `UpdateLayeredWindow`
//! only on start or parameter/profile changes, and re-centers on `WM_DISPLAYCHANGE`/`WM_DPICHANGED`.

use crate::backend::{BgraSurface, OverlayBackend};
use crate::win32_raii::{MemDc, OwnedBitmap, ScreenDc, SelectedObject};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::copy_nonoverlapping;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateDIBSection, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW, PostMessageW,
    RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    CREATESTRUCTW, GWLP_USERDATA, HMENU, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_MOUSEACTIVATE, WM_NCCREATE, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

/// Custom message posted to the daemon's control window when display geometry or DPI changes.
pub const WM_APP_DISPLAY_CHANGED: u32 = WM_APP + 3;

const OVERLAY_CLASS_NAME: PCWSTR = w!("ZeroCrosshairOverlayClass");

/// Win32 `WS_EX_LAYERED` + `UpdateLayeredWindow` implementation of `OverlayBackend`.
pub struct Win32LayeredBackend {
    hwnd: HWND,
    visible: bool,
    width: i32,
    height: i32,
}

impl Win32LayeredBackend {
    /// Creates the tiny click-through, non-activating topmost Win32 overlay window.
    /// `control_hwnd` receives `WM_APP_DISPLAY_CHANGED` notifications on display/DPI changes.
    pub fn create(control_hwnd: Option<HWND>) -> Result<Self, String> {
        let hmodule = unsafe { GetModuleHandleW(None) }
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        let hinstance = hmodule.into();

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: OVERLAY_CLASS_NAME,
            ..Default::default()
        };

        // Class may already be registered if re-created in tests; ignore duplicate registration.
        let _ = unsafe { RegisterClassExW(&wc) };

        let ex_style = WS_EX_TOPMOST
            | WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let param_ptr = control_hwnd
            .map(|h| h.0 as isize as *const c_void)
            .unwrap_or(std::ptr::null());

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                OVERLAY_CLASS_NAME,
                w!("ZeroCrosshairOverlay"),
                WS_POPUP,
                0,
                0,
                64,
                64,
                None,
                Some(HMENU::default()),
                Some(hinstance),
                Some(param_ptr),
            )
        }
        .map_err(|e| format!("CreateWindowExW(overlay) failed: {e}"))?;

        Ok(Self {
            hwnd,
            visible: false,
            width: 64,
            height: 64,
        })
    }

    #[cfg(test)]
    pub(crate) fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl OverlayBackend for Win32LayeredBackend {
    fn apply_surface(&mut self, surface: &BgraSurface, x: i32, y: i32) -> Result<(), String> {
        let w = surface.width.max(2) as i32;
        let h = surface.height.max(2) as i32;
        let expected_bytes = (w as usize) * (h as usize) * 4;
        if surface.pixels.len() != expected_bytes {
            return Err(format!(
                "Surface size mismatch: got {} bytes, expected {}",
                surface.pixels.len(),
                expected_bytes
            ));
        }

        let screen_dc = ScreenDc::acquire()?;
        let mem_dc = MemDc::create_compatible(screen_dc.0)?;

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                // Negative height defines a top-down DIB matching row-major surface pixels.
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbmp = unsafe {
            CreateDIBSection(
                Some(screen_dc.0),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_ptr,
                None,
                0,
            )
        }
        .map_err(|e| format!("CreateDIBSection failed: {e}"))?;

        let owned_bmp = OwnedBitmap(hbmp);
        if bits_ptr.is_null() {
            return Err("CreateDIBSection returned null pixel pointer".to_string());
        }

        unsafe {
            copy_nonoverlapping(surface.pixels.as_ptr(), bits_ptr.cast::<u8>(), expected_bytes);
        }

        let _selected = SelectedObject::select(mem_dc.0, HGDIOBJ(owned_bmp.0 .0))?;

        let pt_dst = POINT { x, y };
        let pt_src = POINT { x: 0, y: 0 };
        let size_val = SIZE { cx: w, cy: h };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                Some(screen_dc.0),
                Some(&pt_dst),
                Some(&size_val),
                Some(mem_dc.0),
                Some(&pt_src),
                Default::default(),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .map_err(|e| format!("UpdateLayeredWindow failed: {e}"))?;

        self.width = w;
        self.height = h;

        // Re-assert HWND_TOPMOST without activating or altering visibility.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }

        Ok(())
    }

    fn set_position(&mut self, x: i32, y: i32, width: i32, height: i32) -> Result<(), String> {
        self.width = width.max(2);
        self.height = height.max(2);
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                self.width,
                self.height,
                SWP_NOACTIVATE,
            )
        }
        .map_err(|e| format!("SetWindowPos failed: {e}"))
    }

    fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        unsafe {
            let _ = ShowWindow(
                self.hwnd,
                if visible {
                    SW_SHOWNOACTIVATE
                } else {
                    SW_HIDE
                },
            );
        }
    }

    fn is_visible(&self) -> bool {
        self.visible
    }
}

impl Drop for Win32LayeredBackend {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            let target_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if target_raw != 0 {
                let target = HWND(target_raw as *mut c_void);
                unsafe {
                    let _ = PostMessageW(
                        Some(target),
                        WM_APP_DISPLAY_CHANGED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
