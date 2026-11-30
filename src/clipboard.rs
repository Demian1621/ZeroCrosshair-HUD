//! Pure Win32 Unicode clipboard read/write helpers with deterministic RAII cleanup.

use std::ptr::copy_nonoverlapping;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Result<Self, String> {
        unsafe { OpenClipboard(None) }.map_err(|e| format!("OpenClipboard failed: {e}"))?;
        Ok(Self)
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Writes UTF-16 text into the Windows clipboard (`CF_UNICODETEXT`).
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let _guard = ClipboardGuard::open()?;
    unsafe { EmptyClipboard() }.map_err(|e| format!("EmptyClipboard failed: {e}"))?;

    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = utf16.len() * std::mem::size_of::<u16>();

    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) }
        .map_err(|e| format!("GlobalAlloc failed: {e}"))?;

    let locked = unsafe { GlobalLock(hmem) };
    if locked.is_null() {
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
        return Err("GlobalLock failed".to_string());
    }

    unsafe {
        copy_nonoverlapping(utf16.as_ptr(), locked.cast::<u16>(), utf16.len());
        let _ = GlobalUnlock(hmem);
    }

    if let Err(e) = unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))) } {
        // Windows only takes ownership of hmem if SetClipboardData succeeds.
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
        return Err(format!("SetClipboardData failed: {e}"));
    }

    Ok(())
}

/// Reads UTF-16 text from the Windows clipboard (`CF_UNICODETEXT`).
pub fn get_clipboard_text() -> Result<String, String> {
    let _guard = ClipboardGuard::open()?;
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT.0 as u32) }
        .map_err(|e| format!("GetClipboardData failed: {e}"))?;

    let hmem = HGLOBAL(handle.0);
    let ptr = unsafe { GlobalLock(hmem) } as *const u16;
    if ptr.is_null() {
        return Err("Clipboard data could not be locked".to_string());
    }

    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 && len < 4096 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice);
        let _ = GlobalUnlock(hmem);
        Ok(text)
    }
}
