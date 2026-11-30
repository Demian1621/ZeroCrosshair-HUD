//! Core Windows ETW GPU presentation telemetry engine (`Microsoft-Windows-DXGI`,
//! `Microsoft-Windows-D3D9`, fallback `Microsoft-Windows-DxgKrnl`).
//! Shared by both `zero_crosshair_fps_svc.exe` (LocalSystem on-demand service) and
//! `zero_crosshair.exe` (direct fallback when running portable).
//!
//! Zero DLL injection, zero DirectX/Vulkan/OpenGL hooks, zero game memory reads.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_SUCCESS};
use windows::Win32::System::Diagnostics::Etw::{
    CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, StartTraceW,
    CONTROLTRACE_HANDLE, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD,
    EVENT_TRACE_CONTROL_FLUSH, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW,
    EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE, PROCESSTRACE_HANDLE,
    PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_RAW_TIMESTAMP,
    PROCESS_TRACE_MODE_REAL_TIME, WNODE_FLAG_TRACED_GUID,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

const SESSION_NAME: &str = "ZeroCrosshair_FpsEtw_Session_v1";

// Microsoft-Windows-DXGI {CA11C036-0102-4A2D-A6AD-F03CFED5D3C9}
const DXGI_PROVIDER: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
// Microsoft-Windows-D3D9 {783ACA0A-790E-4D7F-8451-AA850511C6B9}
const D3D9_PROVIDER: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA850511C6B9);
// Microsoft-Windows-DxgKrnl {802EC45A-1E99-4B83-9920-87C98277BA9D}
const DXGKRNL_PROVIDER: GUID = GUID::from_u128(0x802EC45A_1E99_4B83_9920_87C98277BA9D);

const DXGI_EVENT_PRESENT_START: u16 = 42;
const DXGI_EVENT_PRESENT_MPO_START: u16 = 55;
const D3D9_EVENT_PRESENT_START: u16 = 1;
const DXGKRNL_EVENT_PRESENT: u16 = 184;
// Verified via `wevtutil gp Microsoft-Windows-DxgKrnl /ge:true`:
// Event 184 (Present_Info) uses keyword 0x4000000000000001 (Base = 0x01).
// Do NOT include 0x40 (Resource), which floods ETW with GPU memory allocation events.
const DXGKRNL_KEYWORD_PRESENT: u64 = 0x01;

const TRACE_LEVEL_INFORMATION: u8 = 4;
const INVALID_TRACE_HANDLE: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EtwStartError {
    AccessDenied,
    Other(u32),
}

struct FrameRing {
    primary_qpc: VecDeque<i64>,
    fallback_qpc: VecDeque<i64>,
}

impl FrameRing {
    fn new() -> Self {
        Self {
            primary_qpc: VecDeque::with_capacity(512),
            fallback_qpc: VecDeque::with_capacity(512),
        }
    }

    fn clear(&mut self) {
        self.primary_qpc.clear();
        self.fallback_qpc.clear();
    }

    fn push_primary(&mut self, ts: i64) {
        if self.primary_qpc.len() >= 2048 {
            self.primary_qpc.pop_front();
        }
        self.primary_qpc.push_back(ts);
    }

    fn push_fallback(&mut self, ts: i64) {
        if self.fallback_qpc.len() >= 2048 {
            self.fallback_qpc.pop_front();
        }
        self.fallback_qpc.push_back(ts);
    }
}

struct SharedEtwState {
    target_pid: AtomicU32,
    stop_flag: AtomicBool,
    qpc_freq: i64,
    ring: Mutex<FrameRing>,
}

pub fn compute_fps_from_timestamps(
    ring: &mut VecDeque<i64>,
    now_qpc: i64,
    qpc_freq: i64,
    window_secs: f64,
    stale_secs: f64,
) -> Option<u32> {
    if qpc_freq <= 0 {
        return None;
    }
    let keep_ticks = (qpc_freq as f64 * stale_secs) as i64;
    let min_keep = now_qpc.saturating_sub(keep_ticks);
    while let Some(&front) = ring.front() {
        if front < min_keep {
            ring.pop_front();
        } else {
            break;
        }
    }

    let &newest = ring.back()?;
    if now_qpc.saturating_sub(newest) > keep_ticks {
        return None;
    }

    let win_ticks = (qpc_freq as f64 * window_secs) as i64;
    let cutoff = newest.saturating_sub(win_ticks);
    let mut oldest_in_win: Option<i64> = None;
    let mut count: usize = 0;

    for &ts in ring.iter().rev() {
        if ts < cutoff {
            break;
        }
        oldest_in_win = Some(ts);
        count += 1;
    }

    if count < 2 {
        return Some(1);
    }
    let span = newest.saturating_sub(oldest_in_win.unwrap_or(newest));
    if span <= 0 {
        return None;
    }
    let fps = ((count - 1) as f64) * (qpc_freq as f64) / (span as f64);
    Some(fps.round().clamp(1.0, 9999.0) as u32)
}

pub fn query_qpc() -> i64 {
    let mut val = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut val);
    }
    val
}

pub fn query_qpc_freq() -> i64 {
    let mut freq = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    freq.max(1)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn build_trace_properties_buf(session_wide: &[u16]) -> Vec<u8> {
    let props_size = size_of::<EVENT_TRACE_PROPERTIES>();
    let name_bytes = std::mem::size_of_val(session_wide);
    let total = props_size + name_bytes + 64;
    let mut buf = vec![0u8; total];
    init_trace_properties_in_place(&mut buf, session_wide);
    buf
}

fn init_trace_properties_in_place(buf: &mut [u8], session_wide: &[u16]) {
    let props_size = size_of::<EVENT_TRACE_PROPERTIES>();
    let total = buf.len();
    buf.fill(0);

    let props = unsafe { &mut *(buf.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>()) };
    props.Wnode.BufferSize = total as u32;
    props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    props.Wnode.ClientContext = 1; // QPC high-resolution clock
    props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    props.LoggerNameOffset = props_size as u32;
    // Small 16 KB buffers + explicit EVENT_TRACE_CONTROL_FLUSH every 50ms eliminate the
    // 1-second kernel batching stall while keeping zero event loss even at 1000+ FPS.
    props.BufferSize = 16;
    props.MinimumBuffers = 4;
    props.MaximumBuffers = 16;
    props.FlushTimer = 1;

    let name_dst = unsafe { buf.as_mut_ptr().add(props_size).cast::<u16>() };
    unsafe {
        std::ptr::copy_nonoverlapping(session_wide.as_ptr(), name_dst, session_wide.len());
    }
}

fn stop_named_session(session_wide: &[u16]) {
    let mut buf = build_trace_properties_buf(session_wide);
    let props_ptr = buf.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>();
    unsafe {
        let _ = ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            PCWSTR(session_wide.as_ptr()),
            props_ptr,
            EVENT_TRACE_CONTROL_STOP,
        );
    }
}

unsafe extern "system" fn etw_event_record_callback(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let rec = unsafe { &*record };
    if rec.UserContext.is_null() {
        return;
    }
    let state = unsafe { &*(rec.UserContext as *const SharedEtwState) };
    if state.stop_flag.load(Ordering::Relaxed) {
        return;
    }

    let target_pid = state.target_pid.load(Ordering::Relaxed);
    if target_pid == 0 || rec.EventHeader.ProcessId != target_pid {
        return;
    }

    let provider = rec.EventHeader.ProviderId;
    let event_id = rec.EventHeader.EventDescriptor.Id;
    let ts = rec.EventHeader.TimeStamp;

    if (provider == DXGI_PROVIDER && event_id == DXGI_EVENT_PRESENT_START)
        || (provider == D3D9_PROVIDER && event_id == D3D9_EVENT_PRESENT_START)
    {
        if let Ok(mut ring) = state.ring.lock() {
            ring.push_primary(ts);
        }
    } else if (provider == DXGKRNL_PROVIDER && event_id == DXGKRNL_EVENT_PRESENT)
        || (provider == DXGI_PROVIDER && event_id == DXGI_EVENT_PRESENT_MPO_START)
    {
        if let Ok(mut ring) = state.ring.lock() {
            ring.push_fallback(ts);
        }
    }
}

pub struct DirectEtwSession {
    state: Arc<SharedEtwState>,
    session_wide: Vec<u16>,
    flush_buf: Mutex<Vec<u8>>,
    trace_handle: AtomicU64,
    worker: Option<JoinHandle<()>>,
}

impl DirectEtwSession {
    pub fn start(initial_pid: u32) -> Result<Self, EtwStartError> {
        let session_wide = to_wide_null(SESSION_NAME);
        stop_named_session(&session_wide);

        let mut props_buf = build_trace_properties_buf(&session_wide);
        let props_ptr = props_buf.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>();
        let mut session_handle = CONTROLTRACE_HANDLE { Value: 0 };

        let mut start_err = unsafe {
            StartTraceW(
                &mut session_handle,
                PCWSTR(session_wide.as_ptr()),
                props_ptr,
            )
        };
        if start_err == ERROR_ALREADY_EXISTS {
            stop_named_session(&session_wide);
            props_buf = build_trace_properties_buf(&session_wide);
            start_err = unsafe {
                StartTraceW(
                    &mut session_handle,
                    PCWSTR(session_wide.as_ptr()),
                    props_buf.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>(),
                )
            };
        }

        if start_err != ERROR_SUCCESS {
            return Err(if start_err == ERROR_ACCESS_DENIED {
                EtwStartError::AccessDenied
            } else {
                EtwStartError::Other(start_err.0)
            });
        }

        unsafe {
            let _ = EnableTraceEx2(
                session_handle,
                &DXGI_PROVIDER,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                TRACE_LEVEL_INFORMATION,
                u64::MAX,
                0,
                0,
                None,
            );
            let _ = EnableTraceEx2(
                session_handle,
                &D3D9_PROVIDER,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                TRACE_LEVEL_INFORMATION,
                u64::MAX,
                0,
                0,
                None,
            );
            let _ = EnableTraceEx2(
                session_handle,
                &DXGKRNL_PROVIDER,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                TRACE_LEVEL_INFORMATION,
                DXGKRNL_KEYWORD_PRESENT,
                0,
                0,
                None,
            );
        }

        let state = Arc::new(SharedEtwState {
            target_pid: AtomicU32::new(initial_pid),
            stop_flag: AtomicBool::new(false),
            qpc_freq: query_qpc_freq(),
            ring: Mutex::new(FrameRing::new()),
        });

        let mut logger_name_buf = session_wide.clone();
        let mut logfile = EVENT_TRACE_LOGFILEW {
            LoggerName: PWSTR(logger_name_buf.as_mut_ptr()),
            Context: Arc::as_ptr(&state) as *mut c_void,
            ..Default::default()
        };
        logfile.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME
            | PROCESS_TRACE_MODE_EVENT_RECORD
            | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
        logfile.Anonymous2.EventRecordCallback = Some(etw_event_record_callback);

        let handle = unsafe { OpenTraceW(&mut logfile) };
        if handle.Value == INVALID_TRACE_HANDLE {
            stop_named_session(&session_wide);
            return Err(EtwStartError::Other(u32::MAX));
        }

        let state_bg = Arc::clone(&state);
        let raw_handle = handle.Value;
        let worker = thread::Builder::new()
            .name("zc-fps-etw".to_string())
            .spawn(move || {
                let _keep_alive = state_bg;
                let handles = [PROCESSTRACE_HANDLE { Value: raw_handle }];
                unsafe {
                    let _ = ProcessTrace(&handles, None, None);
                }
            })
            .ok();

        let flush_buf = Mutex::new(build_trace_properties_buf(&session_wide));
        Ok(Self {
            state,
            session_wide,
            flush_buf,
            trace_handle: AtomicU64::new(raw_handle),
            worker,
        })
    }

    pub fn set_target_pid(&self, pid: u32) {
        let prev = self.state.target_pid.swap(pid, Ordering::AcqRel);
        if prev != pid {
            if let Ok(mut ring) = self.state.ring.lock() {
                ring.clear();
            }
        }
    }

    /// Forces the Windows ETW kernel logger to deliver partial buffers to `ProcessTrace`
    /// immediately with zero heap allocations (eliminates the 1-second `FlushTimer` stall).
    pub fn flush(&self) {
        if let Ok(mut buf) = self.flush_buf.lock() {
            init_trace_properties_in_place(&mut buf, &self.session_wide);
            let props_ptr = buf.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>();
            unsafe {
                let _ = ControlTraceW(
                    CONTROLTRACE_HANDLE { Value: 0 },
                    PCWSTR(self.session_wide.as_ptr()),
                    props_ptr,
                    EVENT_TRACE_CONTROL_FLUSH,
                );
            }
        }
    }

    pub fn sample_fps(&self) -> Option<u32> {
        if self.state.target_pid.load(Ordering::Acquire) == 0 {
            return None;
        }
        let now = query_qpc();
        let freq = self.state.qpc_freq;
        let mut ring = self.state.ring.lock().ok()?;
        // Responsive 250ms sliding window sampled at 20 Hz (50ms) — instant drop/spike reaction
        // matching Steam / NVIDIA overlays with clean readability.
        if let Some(fps) = compute_fps_from_timestamps(&mut ring.primary_qpc, now, freq, 0.25, 1.5) {
            return Some(fps);
        }
        compute_fps_from_timestamps(&mut ring.fallback_qpc, now, freq, 0.25, 1.5)
    }
}

impl Drop for DirectEtwSession {
    fn drop(&mut self) {
        self.state.stop_flag.store(true, Ordering::Release);
        let raw = self.trace_handle.swap(INVALID_TRACE_HANDLE, Ordering::AcqRel);
        if raw != INVALID_TRACE_HANDLE {
            unsafe {
                let _ = CloseTrace(PROCESSTRACE_HANDLE { Value: raw });
            }
        }
        stop_named_session(&self.session_wide);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
