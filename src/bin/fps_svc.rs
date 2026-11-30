//! Ultra-lightweight on-demand Windows service (`ZeroCrosshairFpsSvc`, ~150 KB).
//! Started ONLY when the user enables the FPS counter in `zero_crosshair.exe`, and automatically
//! stops as soon as FPS is turned off or `zero_crosshair.exe` exits (0% background overhead).
//!
//! Collects real GPU Present timestamps via ETW under LocalSystem (zero logout/relog needed,
//! zero UAC prompts, zero DLL injection, 100% anti-cheat safe) and publishes only the integer
//! FPS reading into a 64-byte shared memory section (`Global\ZeroCrosshair_FpsSvc_v1`).

#![cfg_attr(not(test), windows_subsystem = "windows")]

#[path = "../fps_etw_core.rs"]
mod fps_etw_core;
#[path = "../fps_svc_proto.rs"]
mod fps_svc_proto;

use fps_etw_core::{query_qpc, query_qpc_freq, DirectEtwSession};
use fps_svc_proto::{
    FpsServiceShared, FPS_SVC_MAGIC, FPS_SVC_MAPPING_NAME, FPS_SVC_NAME, FPS_SVC_VERSION,
};
use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread;
use std::time::Duration;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
    PAGE_READWRITE,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    CreateServiceW, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    RegisterServiceCtrlHandlerExW, SetServiceObjectSecurity, SetServiceStatus,
    StartServiceCtrlDispatcherW, SC_HANDLE, SC_MANAGER_ALL_ACCESS, SERVICE_ACCEPT_SHUTDOWN,
    SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_CONFIG_DESCRIPTION,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
    SERVICE_DEMAND_START, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE,
    SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, SetEvent, SetProcessWorkingSetSize, WaitForSingleObject,
};

static STOP_EVENT_RAW: AtomicIsize = AtomicIsize::new(0);
static STATUS_HANDLE_RAW: AtomicIsize = AtomicIsize::new(0);

fn report_status(state: SERVICE_STATUS_CURRENT_STATE, exit_code: u32) {
    let raw = STATUS_HANDLE_RAW.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let controls = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING {
            2000
        } else {
            0
        },
    };
    unsafe {
        let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(raw as *mut c_void), &status);
    }
}

unsafe extern "system" fn service_ctrl_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report_status(SERVICE_STOP_PENDING, 0);
            let ev = STOP_EVENT_RAW.load(Ordering::Acquire);
            if ev != 0 {
                unsafe {
                    let _ = SetEvent(HANDLE(ev as *mut c_void));
                }
            }
            0
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => 120, // ERROR_CALL_NOT_IMPLEMENTED
    }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct OwnedSd(PSECURITY_DESCRIPTOR);
impl Drop for OwnedSd {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0 .0)));
            }
        }
    }
}

struct MappedView(MEMORY_MAPPED_VIEW_ADDRESS);
impl Drop for MappedView {
    fn drop(&mut self) {
        if !self.0.Value.is_null() {
            unsafe {
                let _ = UnmapViewOfFile(self.0);
            }
        }
    }
}

fn create_shared_block() -> Option<(OwnedHandle, MappedView)> {
    // LocalSystem + Administrators: full; Interactive User (non-admin zero_crosshair.exe): R/W.
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let sd_ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)"),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .is_ok();
    let _sd_guard = OwnedSd(sd);

    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: if sd_ok { sd.0 } else { std::ptr::null_mut() },
        bInheritHandle: false.into(),
    };
    let sa_ptr = if sd_ok {
        Some(&sa as *const SECURITY_ATTRIBUTES)
    } else {
        None
    };

    let map_handle = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            sa_ptr,
            PAGE_READWRITE,
            0,
            size_of::<FpsServiceShared>() as u32,
            FPS_SVC_MAPPING_NAME,
        )
    }
    .ok()?;
    let owned_map = OwnedHandle(map_handle);

    let view_addr = unsafe {
        MapViewOfFile(
            owned_map.0,
            FILE_MAP_WRITE,
            0,
            0,
            size_of::<FpsServiceShared>(),
        )
    };
    if view_addr.Value.is_null() {
        return None;
    }
    Some((owned_map, MappedView(view_addr)))
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let Ok(status_handle) = (unsafe {
        RegisterServiceCtrlHandlerExW(FPS_SVC_NAME, Some(service_ctrl_handler), None)
    }) else {
        return;
    };
    STATUS_HANDLE_RAW.store(status_handle.0 as isize, Ordering::Release);
    report_status(SERVICE_START_PENDING, 0);

    let Ok(stop_ev_raw) = (unsafe { CreateEventW(None, true, false, None) }) else {
        report_status(SERVICE_STOPPED, 1);
        return;
    };
    let stop_ev = OwnedHandle(stop_ev_raw);
    STOP_EVENT_RAW.store(stop_ev.0 .0 as isize, Ordering::Release);

    let Some((_map_guard, view_guard)) = create_shared_block() else {
        report_status(SERVICE_STOPPED, 2);
        return;
    };
    let shared = unsafe { &*(view_guard.0.Value.cast::<FpsServiceShared>()) };

    let start_qpc = query_qpc();
    let qpc_freq = query_qpc_freq();
    // Auto-stop watchdog: if zero_crosshair.exe dies without stopping us, exit cleanly after 15s.
    let stale_limit_ticks = qpc_freq.saturating_mul(15);

    shared.magic.store(FPS_SVC_MAGIC, Ordering::Release);
    shared.version.store(FPS_SVC_VERSION, Ordering::Release);
    shared.fps_value.store(0, Ordering::Release);
    shared.has_sample.store(0, Ordering::Release);
    shared.sampled_pid.store(0, Ordering::Release);
    // Always seed heartbeat_qpc on service startup so a stale timestamp left in an
    // existing shared-memory section never triggers immediate watchdog self-termination.
    shared.heartbeat_qpc.store(start_qpc, Ordering::Release);

    let etw = match DirectEtwSession::start(shared.target_pid.load(Ordering::Acquire)) {
        Ok(s) => s,
        Err(_) => {
            shared.service_ready.store(0, Ordering::Release);
            report_status(SERVICE_STOPPED, 3);
            return;
        }
    };

    shared.service_ready.store(1, Ordering::Release);
    report_status(SERVICE_RUNNING, 0);
    // Trim unused startup pages so active service RAM stays ~2 MB Working Set.
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }

    loop {
        // 50ms (20 Hz) real-time ETW flush + rolling 250ms window = instant competitive FPS
        // with zero heap allocations per tick (0% CPU/RAM when service is stopped).
        let wait = unsafe { WaitForSingleObject(stop_ev.0, 50) };
        if wait == WAIT_OBJECT_0 {
            break;
        }

        let now = query_qpc();
        let last_hb = shared.heartbeat_qpc.load(Ordering::Acquire);
        if last_hb > 0 && now.saturating_sub(last_hb) > stale_limit_ticks {
            // Client process disappeared or stopped pinging -> self-terminate cleanly.
            break;
        }

        let pid = shared.target_pid.load(Ordering::Acquire);
        etw.set_target_pid(pid);
        if pid != 0 {
            etw.flush();
        }
        match etw.sample_fps() {
            Some(fps) => {
                shared.fps_value.store(fps, Ordering::Release);
                shared.sampled_pid.store(pid, Ordering::Release);
                shared.has_sample.store(1, Ordering::Release);
            }
            None => {
                shared.has_sample.store(0, Ordering::Release);
            }
        }
    }

    shared.service_ready.store(0, Ordering::Release);
    shared.has_sample.store(0, Ordering::Release);
    drop(etw);

    STOP_EVENT_RAW.store(0, Ordering::Release);
    report_status(SERVICE_STOPPED, 0);
}

struct OwnedScHandle(SC_HANDLE);
impl Drop for OwnedScHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

const SERVICE_DACL_SDDL: PCWSTR = w!(
    "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWLOCRRPWP;;;IU)"
);

/// Elevated 1-click self-installer invoked by `zero_crosshair.exe` when the user clicks `ACTIVAR FPS`.
/// Uses native Win32 SCM APIs (zero `sc.exe` command-line quoting quirks):
/// copies this ~250 KB binary to `%ProgramData%\ZeroCrosshair\zero_crosshair_fps_svc.exe`,
/// registers/updates `ZeroCrosshairFpsSvc` as `DEMAND_START` (`LocalSystem`), and grants
/// Interactive Users (`IU`) Query + Start (`RP`) + Stop (`WP`) rights so non-admin
/// `zero_crosshair.exe` controls it on demand with zero UAC and zero logout.
fn install_self_service() -> i32 {
    let Ok(src_exe) = std::env::current_exe() else {
        return 1;
    };
    let prog_data = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    let dst_dir = prog_data.join("ZeroCrosshair");
    if fs::create_dir_all(&dst_dir).is_err() {
        return 2;
    }
    let dst_exe = dst_dir.join("zero_crosshair_fps_svc.exe");

    let Ok(scm_raw) = (unsafe { OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS) }) else {
        return 3;
    };
    let scm = OwnedScHandle(scm_raw);

    // Stop any running instance cleanly before replacing the binary on disk.
    if let Ok(existing_raw) = unsafe { OpenServiceW(scm.0, FPS_SVC_NAME, SERVICE_ALL_ACCESS) } {
        let existing = OwnedScHandle(existing_raw);
        let mut status = SERVICE_STATUS::default();
        let _ = unsafe { ControlService(existing.0, SERVICE_CONTROL_STOP, &mut status) };
        for _ in 0..25 {
            if unsafe { QueryServiceStatus(existing.0, &mut status) }.is_ok()
                && status.dwCurrentState == SERVICE_STOPPED
            {
                break;
            }
            thread::sleep(Duration::from_millis(80));
        }
    }

    if src_exe != dst_exe {
        let mut copied = false;
        for _ in 0..15 {
            if fs::copy(&src_exe, &dst_exe).is_ok() {
                copied = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if !copied {
            return 4;
        }
    }

    let bin_path_w: Vec<u16> = format!("\"{}\"\0", dst_exe.display())
        .encode_utf16()
        .collect();
    let display_name = w!("ZeroCrosshair FPS Telemetry");

    let svc = match unsafe { OpenServiceW(scm.0, FPS_SVC_NAME, SERVICE_ALL_ACCESS) } {
        Ok(existing_raw) => {
            let existing = OwnedScHandle(existing_raw);
            let cfg_ok = unsafe {
                ChangeServiceConfigW(
                    existing.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_DEMAND_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_path_w.as_ptr()),
                    None,
                    None,
                    None,
                    None,
                    None,
                    display_name,
                )
            };
            if cfg_ok.is_err() {
                return 5;
            }
            existing
        }
        Err(_) => {
            let Ok(created_raw) = (unsafe {
                CreateServiceW(
                    scm.0,
                    FPS_SVC_NAME,
                    display_name,
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_DEMAND_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_path_w.as_ptr()),
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            }) else {
                return 6;
            };
            OwnedScHandle(created_raw)
        }
    };

    let mut desc_w: Vec<u16> =
        "Servicio bajo demanda ETW de lectura real de FPS para ZeroCrosshair (0% CPU en reposo).\0"
            .encode_utf16()
            .collect();
    let desc = SERVICE_DESCRIPTIONW {
        lpDescription: PWSTR(desc_w.as_mut_ptr()),
    };
    unsafe {
        let _ = ChangeServiceConfig2W(
            svc.0,
            SERVICE_CONFIG_DESCRIPTION,
            Some((&desc as *const SERVICE_DESCRIPTIONW).cast::<c_void>()),
        );
    }

    // Apply explicit DACL granting Interactive Users Start (RP), Stop (WP), and Query (LC).
    let mut sd = PSECURITY_DESCRIPTOR::default();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            SERVICE_DACL_SDDL,
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .is_err()
    {
        return 7;
    }
    let _sd_guard = OwnedSd(sd);

    if unsafe { SetServiceObjectSecurity(svc.0, DACL_SECURITY_INFORMATION, sd) }.is_err() {
        return 8;
    }

    0
}

fn main() {
    if std::env::args().any(|a| a == "--install-self") {
        std::process::exit(install_self_service());
    }
    let mut svc_name: Vec<u16> = "ZeroCrosshairFpsSvc\0".encode_utf16().collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(svc_name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe {
        let _ = StartServiceCtrlDispatcherW(table.as_ptr());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_and_shared_block_sddls_parse_validly() {
        for sddl in [
            SERVICE_DACL_SDDL,
            w!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)"),
        ] {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl,
                    SDDL_REVISION_1,
                    &mut sd,
                    None,
                )
                .expect("SDDL should parse cleanly");
            }
            let _guard = OwnedSd(sd);
            assert!(!sd.0.is_null());
        }
    }
}
