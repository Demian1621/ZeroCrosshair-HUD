#![cfg_attr(not(test), windows_subsystem = "windows")]

mod app;
mod backend;
mod clipboard;
mod editor;
mod fps_etw;
mod fps_etw_core;
mod fps_renderer;
mod fps_svc_proto;
mod game_detect;
mod input;
mod ipc;
mod monitor;
mod overlay_fps;
mod overlay_gamebar;
mod overlay_win32;
mod profiles;
mod renderer;
mod share_code;
mod tray;
mod win32_raii;

use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn main() {
    // Enable Per-Monitor DPI v2 before creating any window so coordinates are always physical pixels.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--editor") {
        let mut overlay_hwnd: isize = 0;
        let mut active_profile: Option<String> = None;
        let mut overlay_visible = true;

        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--overlay-hwnd" => {
                    if let Some(val) = args.get(i + 1) {
                        overlay_hwnd = val.parse::<isize>().unwrap_or(0);
                        i += 1;
                    }
                }
                "--active-profile" => {
                    if let Some(val) = args.get(i + 1) {
                        active_profile = Some(val.clone());
                        i += 1;
                    }
                }
                "--overlay-visible" => {
                    if let Some(val) = args.get(i + 1) {
                        overlay_visible = val != "0";
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }

        let _ = editor::run_editor(overlay_hwnd, active_profile, overlay_visible);
    } else {
        let start_in_tray = args.iter().any(|a| a == "--tray");
        let _ = app::run_daemon(start_in_tray);
    }
}
