//! Synchronous Win32 `WM_COPYDATA` IPC between Layer 2 (Slint editor) and Layer 1 (overlay daemon),
//! plus dynamically loaded Win32 PNG file dialog (`comdlg32.dll` mapped only while picking a file).

use crate::profiles::{CrosshairProfile, FpsConfig, OverlayBackendKind};
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::mem::size_of;
use windows::core::{s, w, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::Dialogs::{
    OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_COPYDATA};

pub const IPC_MAGIC: usize = 0x5A43_4831;

/// Control messages sent from the on-demand Slint editor to the Layer 1 overlay daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcMessage {
    PreviewProfile {
        profile_id: String,
        profile: CrosshairProfile,
    },
    ReloadConfig {
        active_profile_id: String,
    },
    ToggleOverlay,
    SetDesktopAutoHide(bool),
    SetAutoDetectGames(bool),
    SetOverlayBackend(OverlayBackendKind),
    SetFpsConfig(FpsConfig),
    RegisterEditorHwnd(isize),
}

/// Sends an `IpcMessage` synchronously to `target_hwnd` via `WM_COPYDATA`.
pub fn send_ipc(target_hwnd: HWND, msg: &IpcMessage) -> bool {
    if target_hwnd.is_invalid() {
        return false;
    }
    let Ok(bytes) = serde_json::to_vec(msg) else {
        return false;
    };
    let cds = COPYDATASTRUCT {
        dwData: IPC_MAGIC,
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr() as *mut c_void,
    };
    let res = unsafe {
        SendMessageW(
            target_hwnd,
            WM_COPYDATA,
            Some(WPARAM(0)),
            Some(LPARAM((&cds as *const COPYDATASTRUCT) as isize)),
        )
    };
    res.0 != 0
}

/// Parses a `WM_COPYDATA` `LPARAM` into an `IpcMessage` if its magic signature matches.
pub fn parse_ipc(lparam: LPARAM) -> Option<IpcMessage> {
    if lparam.0 == 0 {
        return None;
    }
    let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
    if cds.dwData != IPC_MAGIC || cds.cbData == 0 || cds.lpData.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(cds.lpData.cast::<u8>(), cds.cbData as usize) };
    serde_json::from_slice::<IpcMessage>(slice).ok()
}

struct DynamicLib(HMODULE);

impl Drop for DynamicLib {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
}

/// Dynamically loads `comdlg32.dll`, opens the native `.png` file picker, and immediately
/// unloads `comdlg32.dll` on return so Layer 1 never maps it at startup.
pub fn pick_png_file_dialog(owner: Option<HWND>) -> Option<String> {
    type GetOpenFileNameWFn = unsafe extern "system" fn(*mut OPENFILENAMEW) -> BOOL;

    let hmod = unsafe { LoadLibraryW(w!("comdlg32.dll")) }.ok()?;
    let _lib_guard = DynamicLib(hmod);
    let proc = unsafe { GetProcAddress(hmod, s!("GetOpenFileNameW")) }?;
    let get_open_file_name: GetOpenFileNameWFn = unsafe { std::mem::transmute(proc) };

    let filter: Vec<u16> = "Imágenes PNG (*.png)\0*.png\0Todos los archivos (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "Seleccionar mira PNG\0".encode_utf16().collect();
    let mut file_buf = [0u16; 1024];

    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    if unsafe { get_open_file_name(&mut ofn) }.as_bool() {
        let nul_pos = file_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(file_buf.len());
        let selected = String::from_utf16_lossy(&file_buf[..nul_pos]);
        if !selected.is_empty() {
            return Some(selected);
        }
    }
    None
}
