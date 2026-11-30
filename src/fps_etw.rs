//! Smart ETW FPS monitor facade for `zero_crosshair.exe`:
//! 1. Prefers the tiny on-demand Windows service `ZeroCrosshairFpsSvc` (instant, zero relog,
//!    zero UAC, stops immediately when FPS HUD is disabled).
//! 2. Falls back cleanly to in-process ETW (`DirectEtwSession`) when running portable on a PC
//!    where the user already belongs to `Performance Log Users` (`S-1-5-32-559`) or is Admin.

use crate::fps_etw_core::{query_qpc, DirectEtwSession, EtwStartError};
use crate::fps_svc_proto::{
    FpsServiceShared, FPS_SVC_MAGIC, FPS_SVC_MAPPING_NAME, FPS_SVC_NAME, FPS_SVC_VERSION,
};
use crate::win32_raii::OwnedHandle;
use std::fs;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows::Win32::Security::{CheckTokenMembership, PSID};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, StartServiceW,
    SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_CONTROL_STOP, SERVICE_QUERY_STATUS, SERVICE_START,
    SERVICE_STATUS, SERVICE_STOP,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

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

/// Active telemetry mode reported to the Slint UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FpsTelemetryMode {
    ServiceInstalled,
    ServiceOutdated,
    DirectEtw,
    NeedsSetup,
}

fn check_token_sid(sid_str: PCWSTR) -> bool {
    let mut sid = PSID::default();
    if unsafe { ConvertStringSidToSidW(sid_str, &mut sid) }.is_err() || sid.0.is_null() {
        return false;
    }
    let mut is_member = windows::core::BOOL(0);
    let ok = unsafe { CheckTokenMembership(None, sid, &mut is_member) }.is_ok();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sid.0)));
    }
    ok && is_member.as_bool()
}

fn is_fps_service_installed() -> bool {
    let Ok(scm_raw) = (unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }) else {
        return false;
    };
    let scm = OwnedScHandle(scm_raw);
    let Ok(svc_raw) = (unsafe { OpenServiceW(scm.0, FPS_SVC_NAME, SERVICE_QUERY_STATUS) }) else {
        return false;
    };
    let _svc = OwnedScHandle(svc_raw);
    true
}

struct ServiceFpsClient {
    view: MappedView,
    _mapping: OwnedHandle,
}

impl ServiceFpsClient {
    fn connect_and_start(initial_pid: u32) -> Option<Self> {
        let scm_raw = unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }.ok()?;
        let scm = OwnedScHandle(scm_raw);
        let svc_raw = unsafe {
            OpenServiceW(
                scm.0,
                FPS_SVC_NAME,
                SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS,
            )
        }
        .ok()?;
        let svc = OwnedScHandle(svc_raw);

        // If an older shared-memory block still exists in the kernel namespace, refresh its
        // heartbeat_qpc BEFORE calling StartServiceW so even a previously deployed service
        // binary never sees a stale watchdog timestamp on startup.
        let access = (FILE_MAP_READ | FILE_MAP_WRITE).0;
        let mut mapping: Option<OwnedHandle> = None;
        let mut view: Option<MappedView> = None;

        if let Ok(h) = unsafe { OpenFileMappingW(access, false, FPS_SVC_MAPPING_NAME) } {
            let owned = OwnedHandle(h);
            let addr = unsafe {
                MapViewOfFile(
                    owned.0,
                    FILE_MAP_READ | FILE_MAP_WRITE,
                    0,
                    0,
                    size_of::<FpsServiceShared>(),
                )
            };
            if !addr.Value.is_null() {
                let v = MappedView(addr);
                let shared = unsafe { &*(v.0.Value.cast::<FpsServiceShared>()) };
                shared.heartbeat_qpc.store(query_qpc(), Ordering::Release);
                shared.target_pid.store(initial_pid, Ordering::Release);
                mapping = Some(owned);
                view = Some(v);
            }
        }

        // Start the on-demand service (retry briefly if a previous instance is still winding down)
        // and wait until the shared telemetry block is initialized and ETW is ready.
        for attempt in 0..75 {
            if attempt == 0 || attempt % 8 == 0 {
                let _ = unsafe { StartServiceW(svc.0, None) };
            }
            if mapping.is_none() {
                if let Ok(h) = unsafe { OpenFileMappingW(access, false, FPS_SVC_MAPPING_NAME) } {
                    let owned = OwnedHandle(h);
                    let addr = unsafe {
                        MapViewOfFile(
                            owned.0,
                            FILE_MAP_READ | FILE_MAP_WRITE,
                            0,
                            0,
                            size_of::<FpsServiceShared>(),
                        )
                    };
                    if !addr.Value.is_null() {
                        mapping = Some(owned);
                        view = Some(MappedView(addr));
                    }
                }
            }
            if let Some(ref v) = view {
                let shared = unsafe { &*(v.0.Value.cast::<FpsServiceShared>()) };
                shared.heartbeat_qpc.store(query_qpc(), Ordering::Release);
                if shared.magic.load(Ordering::Acquire) == FPS_SVC_MAGIC
                    && shared.version.load(Ordering::Acquire) == FPS_SVC_VERSION
                    && shared.service_ready.load(Ordering::Acquire) == 1
                {
                    shared.target_pid.store(initial_pid, Ordering::Release);
                    shared.heartbeat_qpc.store(query_qpc(), Ordering::Release);
                    return Some(Self {
                        view: view.unwrap(),
                        _mapping: mapping.unwrap(),
                    });
                }
            }
            thread::sleep(Duration::from_millis(20));
        }

        None
    }

    fn shared(&self) -> &FpsServiceShared {
        unsafe { &*(self.view.0.Value.cast::<FpsServiceShared>()) }
    }

    fn set_target_pid(&self, pid: u32) {
        let s = self.shared();
        s.target_pid.store(pid, Ordering::Release);
        s.heartbeat_qpc.store(query_qpc(), Ordering::Release);
    }

    fn sample_fps(&self) -> Option<u32> {
        let s = self.shared();
        s.heartbeat_qpc.store(query_qpc(), Ordering::Release);
        if s.service_ready.load(Ordering::Acquire) == 0 {
            return None;
        }
        if s.has_sample.load(Ordering::Acquire) == 0 {
            return None;
        }
        let cur_pid = s.target_pid.load(Ordering::Acquire);
        if cur_pid == 0 || s.sampled_pid.load(Ordering::Acquire) != cur_pid {
            return None;
        }
        Some(s.fps_value.load(Ordering::Acquire))
    }
}

impl Drop for ServiceFpsClient {
    fn drop(&mut self) {
        self.shared().target_pid.store(0, Ordering::Release);
        if let Ok(scm_raw) = unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) } {
            let scm = OwnedScHandle(scm_raw);
            if let Ok(svc_raw) = unsafe { OpenServiceW(scm.0, FPS_SVC_NAME, SERVICE_STOP) } {
                let svc = OwnedScHandle(svc_raw);
                let mut status = SERVICE_STATUS::default();
                let _ = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };
            }
        }
    }
}

enum FpsMonitorInner {
    Service(ServiceFpsClient),
    Direct(DirectEtwSession),
}

/// Real-time Windows ETW GPU presentation monitor (0% CPU when dropped/disabled).
pub struct FpsEtwMonitor {
    inner: FpsMonitorInner,
}

fn is_fps_service_binary_up_to_date() -> bool {
    let Ok(cur_exe) = std::env::current_exe() else {
        return true;
    };
    let Some(exe_dir) = cur_exe.parent() else {
        return true;
    };
    let bundled = exe_dir.join("zero_crosshair_fps_svc.exe");
    if !bundled.is_file() {
        return true;
    }
    let deployed = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("ZeroCrosshair")
        .join("zero_crosshair_fps_svc.exe");
    if !deployed.is_file() {
        return false;
    }
    match (fs::read(&bundled), fs::read(&deployed)) {
        (Ok(a), Ok(b)) => a == b,
        _ => true,
    }
}

impl FpsEtwMonitor {
    /// Detects how ETW FPS telemetry is currently available on this machine.
    pub fn telemetry_mode() -> FpsTelemetryMode {
        if is_fps_service_installed() {
            if is_fps_service_binary_up_to_date() {
                FpsTelemetryMode::ServiceInstalled
            } else {
                FpsTelemetryMode::ServiceOutdated
            }
        } else if check_token_sid(w!("S-1-5-32-559")) || check_token_sid(w!("S-1-5-32-544")) {
            FpsTelemetryMode::DirectEtw
        } else {
            FpsTelemetryMode::NeedsSetup
        }
    }

    /// Launches a 1-click elevated UAC helper (`zero_crosshair_fps_svc.exe --install-self`)
    /// from `%TEMP%` (works seamlessly even when `zero_crosshair.exe` runs inside `WindowsApps` MSIX),
    /// registers `ZeroCrosshairFpsSvc` on-demand, and waits for completion so FPS works immediately
    /// without logout or reboot.
    pub fn install_service_via_uac() -> Result<(), String> {
        let cur_exe = std::env::current_exe()
            .map_err(|e| format!("No se pudo ubicar el ejecutable actual: {e}"))?;
        let exe_dir = cur_exe
            .parent()
            .ok_or_else(|| "Carpeta de ejecutable inválida".to_string())?;

        // Check sibling binary first (MSIX WindowsApps / installed app / target\release),
        // then ProgramData if previously deployed.
        let candidates = [
            exe_dir.join("zero_crosshair_fps_svc.exe"),
            std::env::var_os("ProgramData")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
                .join("ZeroCrosshair")
                .join("zero_crosshair_fps_svc.exe"),
        ];
        let src = candidates
            .into_iter()
            .find(|p| p.is_file())
            .ok_or_else(|| "No se encontró zero_crosshair_fps_svc.exe en el paquete".to_string())?;

        // Copy to %TEMP% so ShellExecuteExW("runas") never hits WindowsApps ACL restrictions.
        let staged = std::env::temp_dir().join("ZeroCrosshairFpsSetup.exe");
        fs::copy(&src, &staged)
            .map_err(|e| format!("No se pudo preparar instalador de servicio: {e}"))?;

        let file_w: Vec<u16> = staged
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let params_w: Vec<u16> = "--install-self\0".encode_utf16().collect();

        let mut sei = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file_w.as_ptr()),
            lpParameters: PCWSTR(params_w.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };

        let ok = unsafe { ShellExecuteExW(&mut sei) };
        if ok.is_err() {
            let _ = fs::remove_file(&staged);
            return Err("Permiso UAC cancelado o denegado".to_string());
        }

        let mut exit_code: u32 = 0;
        if !sei.hProcess.is_invalid() {
            unsafe {
                let _ = WaitForSingleObject(sei.hProcess, 30_000);
                let _ = GetExitCodeProcess(sei.hProcess, &mut exit_code);
                let _ = CloseHandle(sei.hProcess);
            }
        }
        let _ = fs::remove_file(&staged);

        if exit_code == 0 && is_fps_service_installed() {
            Ok(())
        } else {
            Err(format!(
                "El servicio FPS no quedó registrado (código {exit_code})"
            ))
        }
    }

    /// Starts real-time ETW monitoring, preferring the on-demand `ZeroCrosshairFpsSvc` service.
    pub fn start(initial_pid: u32) -> Result<Self, EtwStartError> {
        if let Some(client) = ServiceFpsClient::connect_and_start(initial_pid) {
            return Ok(Self {
                inner: FpsMonitorInner::Service(client),
            });
        }
        let direct = DirectEtwSession::start(initial_pid)?;
        Ok(Self {
            inner: FpsMonitorInner::Direct(direct),
        })
    }

    pub fn is_alive(&self) -> bool {
        match &self.inner {
            FpsMonitorInner::Service(c) => {
                c.shared().service_ready.load(Ordering::Acquire) == 1
            }
            FpsMonitorInner::Direct(_) => true,
        }
    }

    pub fn set_target_pid(&self, pid: u32) {
        match &self.inner {
            FpsMonitorInner::Service(c) => c.set_target_pid(pid),
            FpsMonitorInner::Direct(d) => d.set_target_pid(pid),
        }
    }

    pub fn sample_fps(&self) -> Option<u32> {
        match &self.inner {
            FpsMonitorInner::Service(c) => c.sample_fps(),
            FpsMonitorInner::Direct(d) => {
                d.flush();
                d.sample_fps()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::fps_etw_core::compute_fps_from_timestamps;
    use std::collections::VecDeque;

    #[test]
    fn rolling_qpc_window_computes_exact_fps_and_expires_stale_frames() {
        let freq = 10_000_000i64;
        let mut ring = VecDeque::new();
        let frame_dt = freq / 240;
        for i in 0..120i64 {
            ring.push_back(1_000_000_000 + i * frame_dt);
        }
        let latest = *ring.back().unwrap();
        let fps = compute_fps_from_timestamps(&mut ring, latest + 1000, freq, 0.5, 1.5);
        assert_eq!(fps, Some(240));

        let expired = compute_fps_from_timestamps(&mut ring, latest + freq * 2, freq, 0.5, 1.5);
        assert_eq!(expired, None);
    }
}
