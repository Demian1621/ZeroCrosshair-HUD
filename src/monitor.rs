//! Physical monitor enumeration (`rcMonitor` only) and pixel-exact overlay centering.

use std::mem::size_of;
use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

/// Physical monitor geometry derived strictly from `MONITORINFO::rcMonitor`
/// so taskbars (`rcWork`) never shift the crosshair center.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorRect {
    pub index: usize,
    pub device_name: String,
    pub is_primary: bool,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl MonitorRect {
    /// Physical width in pixels.
    pub fn width(&self) -> i32 {
        (self.right - self.left).max(1)
    }

    /// Physical height in pixels.
    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(1)
    }

    /// Compact HUD label such as `MON 1 · 1920×1080`.
    pub fn label(&self) -> String {
        format!("MON {} · {}×{}", self.index + 1, self.width(), self.height())
    }
}

unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _lprect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = unsafe { &mut *(lparam.0 as *mut Vec<MonitorRect>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;

    if unsafe { GetMonitorInfoW(hmonitor, (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>()) }
        .as_bool()
    {
        let rc = info.monitorInfo.rcMonitor;
        let nul_pos = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let device_name = String::from_utf16_lossy(&info.szDevice[..nul_pos]);
        let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

        list.push(MonitorRect {
            index: 0,
            device_name,
            is_primary,
            left: rc.left,
            top: rc.top,
            right: rc.right,
            bottom: rc.bottom,
        });
    }

    BOOL(1)
}

/// Enumerates all active physical monitors using `rcMonitor` (primary first, then left-to-right).
pub fn enumerate_monitors() -> Vec<MonitorRect> {
    let mut monitors: Vec<MonitorRect> = Vec::new();
    let ptr = (&mut monitors as *mut Vec<MonitorRect>) as isize;
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(monitor_enum_proc), LPARAM(ptr));
    }

    monitors.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.left.cmp(&b.left))
            .then_with(|| a.top.cmp(&b.top))
    });

    for (idx, m) in monitors.iter_mut().enumerate() {
        m.index = idx;
    }

    monitors
}

/// Selects the requested monitor or falls back safely to the primary monitor.
pub fn select_monitor(monitors: &[MonitorRect], requested_index: usize) -> Option<&MonitorRect> {
    monitors.get(requested_index).or_else(|| monitors.first())
}

/// Computes the physical top-left window coordinates that place the `(win_w, win_h)` bounding
/// box dead-center on `monitor`, shifted by fine pixel adjustments `(offset_x, offset_y)`.
pub fn compute_centered_origin(
    monitor: &MonitorRect,
    win_w: i32,
    win_h: i32,
    offset_x: i32,
    offset_y: i32,
) -> (i32, i32) {
    let x = monitor.left + (monitor.width() - win_w) / 2 + offset_x;
    let y = monitor.top + (monitor.height() - win_h) / 2 + offset_y;
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_monitor(left: i32, top: i32, w: i32, h: i32, primary: bool) -> MonitorRect {
        MonitorRect {
            index: 0,
            device_name: "\\\\.\\DISPLAY1".to_string(),
            is_primary: primary,
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }

    #[test]
    fn centers_on_primary_1080p_and_applies_offsets() {
        let m = sample_monitor(0, 0, 1920, 1080, true);
        assert_eq!(compute_centered_origin(&m, 64, 64, 0, 0), (928, 508));
        assert_eq!(compute_centered_origin(&m, 64, 64, 1, -2), (929, 506));
    }

    #[test]
    fn centers_on_secondary_negative_coord_monitor() {
        let m = sample_monitor(-1920, 0, 1920, 1080, false);
        assert_eq!(compute_centered_origin(&m, 64, 64, 0, 0), (-992, 508));
    }

    #[test]
    fn centers_stretched_4_3_resolution() {
        let m = sample_monitor(0, 0, 1280, 960, true);
        assert_eq!(compute_centered_origin(&m, 64, 64, 0, 0), (608, 448));
        assert_eq!(m.label(), "MON 1 · 1280×960");
    }

    #[test]
    fn enumerate_monitors_returns_at_least_one_on_windows() {
        let mons = enumerate_monitors();
        assert!(!mons.is_empty());
        assert!(mons[0].width() > 0 && mons[0].height() > 0);
    }
}
