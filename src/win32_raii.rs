//! Safe RAII wrappers for Win32 GDI handles and objects.
//! Ensures deterministic cleanup (`ReleaseDC`, `DeleteDC`, `DeleteObject`, `SelectObject` restore)
//! on every normal and early-return path.

use std::marker::PhantomData;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, HBITMAP, HDC,
    HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, DestroyMenu, HICON, HMENU};

/// Owns a generic Win32 `HANDLE` and closes it via `CloseHandle` on drop.
pub struct OwnedHandle(pub HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Owns an `HICON` and frees it via `DestroyIcon` on drop.
pub struct OwnedIcon(pub HICON);

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

/// Owns an `HMENU` and frees it via `DestroyMenu` on drop.
pub struct OwnedMenu(pub HMENU);

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }
}

/// Owns a screen `HDC` obtained via `GetDC(None)` and releases it via `ReleaseDC`.
pub struct ScreenDc(pub HDC);

impl ScreenDc {
    /// Acquires the primary screen device context.
    pub fn acquire() -> Result<Self, String> {
        let hdc = unsafe { GetDC(None) };
        if hdc.is_invalid() {
            return Err("GetDC(None) returned an invalid HDC".to_string());
        }
        Ok(Self(hdc))
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                ReleaseDC(None, self.0);
            }
        }
    }
}

/// Owns a memory `HDC` created via `CreateCompatibleDC` and deletes it via `DeleteDC`.
pub struct MemDc(pub HDC);

impl MemDc {
    /// Creates a compatible memory DC for the supplied reference DC.
    pub fn create_compatible(reference: HDC) -> Result<Self, String> {
        let hdc = unsafe { CreateCompatibleDC(Some(reference)) };
        if hdc.is_invalid() {
            return Err("CreateCompatibleDC returned an invalid HDC".to_string());
        }
        Ok(Self(hdc))
    }
}

impl Drop for MemDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

/// Owns an `HBITMAP` and frees it via `DeleteObject`.
pub struct OwnedBitmap(pub HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 .0));
            }
        }
    }
}

/// Temporarily selects a GDI object into an `HDC` and restores the previous object on drop.
/// Must be declared *after* both `MemDc` and the owned GDI object so LIFO drop restores
/// the original selection before either the object or the DC is deleted.
pub struct SelectedObject<'a> {
    hdc: HDC,
    prev: HGDIOBJ,
    _marker: PhantomData<&'a ()>,
}

impl<'a> SelectedObject<'a> {
    /// Selects `obj` into `hdc` and returns a guard that restores the prior GDI object.
    pub fn select(hdc: HDC, obj: HGDIOBJ) -> Result<Self, String> {
        let prev = unsafe { SelectObject(hdc, obj) };
        if prev.is_invalid() {
            return Err("SelectObject failed".to_string());
        }
        Ok(Self {
            hdc,
            prev,
            _marker: PhantomData,
        })
    }
}

impl Drop for SelectedObject<'_> {
    fn drop(&mut self) {
        if !self.hdc.is_invalid() && !self.prev.is_invalid() {
            unsafe {
                SelectObject(self.hdc, self.prev);
            }
        }
    }
}
