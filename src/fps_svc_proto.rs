//! Shared memory contract between `zero_crosshair.exe` (Interactive User) and
//! the tiny on-demand Windows service `zero_crosshair_fps_svc.exe` (`ZeroCrosshairFpsSvc`).

use std::sync::atomic::{AtomicI64, AtomicU32};
use windows::core::{w, PCWSTR};

pub const FPS_SVC_NAME: PCWSTR = w!("ZeroCrosshairFpsSvc");
pub const FPS_SVC_MAPPING_NAME: PCWSTR = w!("Global\\ZeroCrosshair_FpsSvc_v1");
pub const FPS_SVC_MAGIC: u32 = 0x5A43_4653; // "ZCFS"
pub const FPS_SVC_VERSION: u32 = 1;

/// Fixed 64-byte atomic shared memory block published by `ZeroCrosshairFpsSvc`.
#[repr(C)]
pub struct FpsServiceShared {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    /// Target foreground game PID written by `zero_crosshair.exe` (0 = idle/desktop).
    pub target_pid: AtomicU32,
    /// 1 while `ZeroCrosshairFpsSvc` ETW loop is active, 0 when shutting down.
    pub service_ready: AtomicU32,
    /// Last QPC heartbeat written by `zero_crosshair.exe`; service auto-stops if stale > 12s.
    pub heartbeat_qpc: AtomicI64,
    /// Latest exact rolling FPS value (`0..=9999`) written by the service.
    pub fps_value: AtomicU32,
    /// 1 if `fps_value` is a fresh reading for `sampled_pid`, 0 otherwise.
    pub has_sample: AtomicU32,
    /// PID corresponding to `fps_value`.
    pub sampled_pid: AtomicU32,
    pub _reserved: AtomicU32,
}
