//! Layer 2 on-demand visual editor built with Slint (`renderer-software`).
//! Runs in a dedicated `--editor` child process that is completely destroyed on close or minimize
//! to the System Tray so 100% of Slint's UI, font, and graphics memory is reclaimed.

use crate::clipboard::{get_clipboard_text, set_clipboard_text};
use crate::fps_etw::{FpsEtwMonitor, FpsTelemetryMode};
use crate::game_detect::{
    enable_gamebar_no_recording, enumerate_open_game_windows, is_autostart_enabled,
    is_gamebar_installed, open_gamebar_native, open_shell_uri, set_autostart_enabled,
};
use crate::ipc::{pick_png_file_dialog, send_ipc, IpcMessage};
use crate::monitor::{enumerate_monitors, select_monitor, MonitorRect};
use crate::overlay_gamebar::GameBarBackend;
use crate::profiles::{AppConfig, CrosshairShape, FpsLabelPosition, FpsPosition, OverlayBackendKind};
use crate::renderer::{render_favorite_thumbnail_rgba, render_viewport_preview_rgba};
use crate::share_code::{decode_to_profile, encode_profile};
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{CloseRequestResponse, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::path::Path;
use std::rc::Rc;
use windows::Win32::Foundation::HWND;

slint::include_modules!();

// Exact 1:1 logical dimensions of the center preview card (1020 - 24 - 24 - 218 - 368 = 386,
// 716 - 40 - 24 = 652) so Slint never resamples/breaks 1px crosshair lines.
const PREVIEW_WIDTH: u32 = 386;
const PREVIEW_HEIGHT: u32 = 652;
const FAV_THUMB_SIZE: u32 = 44;

/// Detects installed monospace fonts in priority order (`JetBrains Mono` -> `Cascadia Mono` -> `Consolas`).
fn detect_mono_font() -> &'static str {
    let mut dirs = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(Path::new(&local).join("Microsoft").join("Windows").join("Fonts"));
    }
    dirs.push(Path::new("C:\\Windows\\Fonts").to_path_buf());

    let has_font_prefix = |prefix_lower: &str| -> bool {
        for dir in &dirs {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.starts_with(prefix_lower) && (name.ends_with(".ttf") || name.ends_with(".otf")) {
                        return true;
                    }
                }
            }
        }
        false
    };

    if has_font_prefix("jetbrainsmono") {
        "JetBrains Mono"
    } else if has_font_prefix("cascadiamono") {
        "Cascadia Mono"
    } else {
        "Consolas"
    }
}

fn format_hex(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

fn parse_hex_color(raw: &str) -> Option<[u8; 3]> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

struct EditorState {
    config: AppConfig,
    monitors: Vec<MonitorRect>,
    overlay_hwnd: HWND,
    editor_hwnd: Option<HWND>,
    overlay_visible: bool,
    preview_bg_mode: u8,
    last_generated_code: String,
}

impl EditorState {
    fn save_and_preview(&self) {
        let _ = self.config.save();
        if !self.overlay_hwnd.is_invalid() {
            let id = self.config.active_profile_id.clone();
            let profile = self.config.active_profile().clone();
            let _ = send_ipc(
                self.overlay_hwnd,
                &IpcMessage::PreviewProfile {
                    profile_id: id,
                    profile,
                },
            );
        }
    }

    fn save_and_sync_fps(&self) {
        let _ = self.config.save();
        if !self.overlay_hwnd.is_invalid() {
            let _ = send_ipc(
                self.overlay_hwnd,
                &IpcMessage::SetFpsConfig(self.config.fps.clone()),
            );
        }
    }

    fn save_and_reload(&self) {
        let _ = self.config.save();
        if !self.overlay_hwnd.is_invalid() {
            let _ = send_ipc(
                self.overlay_hwnd,
                &IpcMessage::ReloadConfig {
                    active_profile_id: self.config.active_profile_id.clone(),
                },
            );
        }
    }

    fn sync_ui(&mut self, ui: &EditorWindow, clear_feedback: bool) {
        let ordered_ids = self.config.ordered_profile_ids();
        let active_id = self.config.active_profile_id.clone();
        let default_id = self.config.default_profile_id.clone();

        let items: Vec<ProfileItem> = ordered_ids
            .iter()
            .filter_map(|id| {
                let p = self.config.profiles.get(id)?;
                Some(ProfileItem {
                    id: id.as_str().into(),
                    name: p.display_name.as_str().into(),
                    exe: p.executable.as_str().into(),
                    active: id == &active_id,
                    is_default: id == &default_id,
                    enabled: p.enabled,
                })
            })
            .collect();
        ui.set_profiles(ModelRc::new(VecModel::from(items)));

        let fav_items: Vec<FavoriteItem> = self
            .config
            .favorites
            .iter()
            .map(|f| {
                let thumb_rgba = render_favorite_thumbnail_rgba(&f.profile, FAV_THUMB_SIZE);
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    &thumb_rgba,
                    FAV_THUMB_SIZE,
                    FAV_THUMB_SIZE,
                );
                FavoriteItem {
                    id: f.id.as_str().into(),
                    name: f.name.as_str().into(),
                    code: f.code.as_str().into(),
                    preview: Image::from_rgba8(buf),
                }
            })
            .collect();
        ui.set_favorites(ModelRc::new(VecModel::from(fav_items)));

        let active = self.config.active_profile().clone();
        let (rgba, sw, sh, warn) = render_viewport_preview_rgba(
            &active,
            PREVIEW_WIDTH,
            PREVIEW_HEIGHT,
            self.preview_bg_mode,
        );
        let pixel_buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &rgba,
            PREVIEW_WIDTH,
            PREVIEW_HEIGHT,
        );
        ui.set_preview_image(Image::from_rgba8(pixel_buf));
        ui.set_preview_bg_mode(self.preview_bg_mode as i32);
        ui.set_center_readout(format!("CENTRO: {}, {}", active.offset_x, active.offset_y).into());
        ui.set_size_readout(format!("{} · {}×{}", active.shape.label(), sw, sh).into());
        ui.set_png_warning(warn.unwrap_or_default().into());

        let png_label = active
            .png_path
            .as_deref()
            .and_then(|p| Path::new(p).file_name().map(|f| f.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "SIN PNG SELECCIONADO".to_string());

        ui.set_shape_index(active.shape.to_ui_index());
        ui.set_png_label(png_label.into());
        ui.set_val_png_scale(active.png_scale as i32);
        ui.set_link_lengths(active.link_lengths);
        ui.set_val_length(active.length as i32);
        ui.set_val_length_v(active.effective_length_v() as i32);
        ui.set_val_thickness(active.thickness as i32);
        ui.set_val_gap(active.gap as i32);
        ui.set_val_rotation(active.rotation as i32);
        ui.set_val_scale_x(active.scale_x as i32);
        ui.set_val_scale_y(active.scale_y as i32);
        ui.set_val_opacity(active.opacity as i32);
        ui.set_val_offset_x(active.offset_x);
        ui.set_val_offset_y(active.offset_y);

        ui.set_hex_text(format_hex(active.color).into());
        ui.set_center_dot(active.center_dot);
        ui.set_val_dot_size(active.dot_size as i32);
        ui.set_val_dot_opacity(active.dot_opacity as i32);
        ui.set_dot_round(active.dot_round);
        ui.set_val_outline(active.outline as i32);
        ui.set_val_outline_opacity(active.outline_opacity as i32);
        ui.set_outline_hex_text(format_hex(active.outline_color).into());
        ui.set_outer_ring(active.outer_ring);
        ui.set_val_ring_radius(active.ring_radius as i32);
        ui.set_val_ring_thickness(active.ring_thickness as i32);

        let backend_idx = match self.config.overlay_backend {
            OverlayBackendKind::Auto => 0,
            OverlayBackendKind::Win32 => 1,
            OverlayBackendKind::GameBar => 2,
        };
        ui.set_backend_kind(backend_idx);
        let probe_gamebar = backend_idx != 1;
        ui.set_gamebar_alive(if probe_gamebar {
            GameBarBackend::is_widget_alive()
        } else {
            false
        });
        ui.set_fps_gamebar_alive(if probe_gamebar {
            GameBarBackend::is_fps_widget_alive()
        } else {
            false
        });

        ui.set_fps_enabled(self.config.fps.enabled);
        let etw_mode = FpsEtwMonitor::telemetry_mode();
        ui.set_fps_etw_ready(matches!(
            etw_mode,
            FpsTelemetryMode::ServiceInstalled | FpsTelemetryMode::DirectEtw
        ));
        ui.set_fps_etw_outdated(etw_mode == FpsTelemetryMode::ServiceOutdated);
        ui.set_fps_etw_status(
            match etw_mode {
                FpsTelemetryMode::ServiceInstalled => "SERVICIO ETW FLUIDO ACTIVO (50MS · 0% INYECCIÓN)",
                FpsTelemetryMode::ServiceOutdated => "SERVICIO FPS DESACTUALIZADO · TOCÁ ACTUALIZAR",
                FpsTelemetryMode::DirectEtw => "ETW DIRECTO ACTIVO · 0% INYECCIÓN",
                FpsTelemetryMode::NeedsSetup => "INSTALÁ EL SERVICIO FPS (1 VEZ, SIN REINICIAR)",
            }
            .into(),
        );
        ui.set_gamebar_installed(is_gamebar_installed());
        ui.set_fps_position(self.config.fps.position.to_ui_index());
        ui.set_fps_show_label(self.config.fps.show_label);
        ui.set_fps_label_position(self.config.fps.label_position.to_ui_index());
        ui.set_val_fps_size(self.config.fps.size as i32);
        ui.set_fps_hex_text(format_hex(self.config.fps.color).into());
        ui.set_val_fps_opacity(self.config.fps.opacity as i32);
        ui.set_fps_bg_enabled(self.config.fps.bg_enabled);
        ui.set_fps_bg_hex_text(format_hex(self.config.fps.bg_color).into());
        ui.set_val_fps_bg_opacity(self.config.fps.bg_opacity as i32);

        let mon_label = select_monitor(&self.monitors, active.monitor_index)
            .map(|m| m.label())
            .unwrap_or_else(|| "MON 1 · PRINCIPAL".to_string());
        ui.set_monitor_label(mon_label.into());

        ui.set_hide_on_ads(active.ocultar_al_apuntar);
        ui.set_auto_hide_desktop(self.config.ocultar_en_escritorio);
        ui.set_auto_detect_games(self.config.auto_detect_games);
        ui.set_autostart_windows(is_autostart_enabled());

        ui.set_overlay_enabled(self.overlay_visible);
        ui.set_engine_status(
            if self.overlay_visible {
                "EN REPOSO · 0.0% CPU"
            } else {
                "OCULTO · 0.0% CPU"
            }
            .into(),
        );

        let code = match encode_profile(&active) {
            Ok(c) => {
                self.last_generated_code = c.clone();
                c
            }
            Err(_) => {
                self.last_generated_code.clear();
                "PNG LOCAL (SOLO VECTOR)".to_string()
            }
        };
        ui.set_share_code_text(code.into());

        if clear_feedback {
            ui.set_share_feedback("".into());
            ui.set_share_feedback_error(false);
        }
    }

    fn refresh_open_windows_model(&self, ui: &EditorWindow) {
        let windows = enumerate_open_game_windows();
        let items: Vec<OpenWindowItem> = windows
            .into_iter()
            .map(|w| OpenWindowItem {
                title: w.title.into(),
                executable: w.executable.into(),
            })
            .collect();
        ui.set_open_windows(ModelRc::new(VecModel::from(items)));
    }
}

/// Runs the Layer 2 Slint visual editor. Returns cleanly once the user closes or minimizes to tray,
/// allowing the `--editor` process to terminate and free 100% of Slint memory.
pub fn run_editor(
    overlay_hwnd_raw: isize,
    initial_active_profile: Option<String>,
    overlay_visible: bool,
) -> Result<(), String> {
    let mut config = AppConfig::load_or_default();
    if let Some(id) = initial_active_profile {
        let lower = id.to_ascii_lowercase();
        if config.profiles.contains_key(&lower) {
            config.active_profile_id = lower;
        }
    }

    let overlay_hwnd = if overlay_hwnd_raw != 0 {
        HWND(overlay_hwnd_raw as *mut c_void)
    } else {
        HWND::default()
    };

    let state = Rc::new(RefCell::new(EditorState {
        config,
        monitors: enumerate_monitors(),
        overlay_hwnd,
        editor_hwnd: None,
        overlay_visible,
        preview_bg_mode: 0,
        last_generated_code: String::new(),
    }));

    let ui = EditorWindow::new().map_err(|e| format!("Failed to create Slint EditorWindow: {e}"))?;
    ui.set_mono_font(detect_mono_font().into());

    {
        let mut st = state.borrow_mut();
        st.sync_ui(&ui, true);
    }

    let ui_weak = ui.as_weak();
    let shutdown_to_tray = {
        let state = Rc::clone(&state);
        move || {
            let _ = state.borrow().config.save();
            let _ = slint::quit_event_loop();
        }
    };

    ui.on_drag_window({
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        }
    });

    ui.on_minimize_to_tray({
        let shutdown = shutdown_to_tray.clone();
        move || shutdown()
    });

    ui.on_close_to_tray({
        let shutdown = shutdown_to_tray.clone();
        move || shutdown()
    });

    ui.window().on_close_requested({
        let shutdown = shutdown_to_tray.clone();
        move || {
            shutdown();
            CloseRequestResponse::HideWindow
        }
    });

    ui.window().on_winit_window_event({
        let shutdown = shutdown_to_tray.clone();
        move |winit_win, _event| {
            if winit_win.is_minimized() {
                shutdown();
            }
            EventResult::Propagate
        }
    });

    ui.on_select_profile({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let key = id.as_str().to_ascii_lowercase();
                if st.config.profiles.contains_key(&key) {
                    st.config.active_profile_id = key;
                    st.sync_ui(&ui, true);
                    st.save_and_preview();
                }
            }
        }
    });

    ui.on_toggle_profile_enabled({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let key = id.as_str().to_ascii_lowercase();
                if let Some(prof) = st.config.profiles.get_mut(&key) {
                    prof.enabled = !prof.enabled;
                    st.sync_ui(&ui, false);
                    st.save_and_reload();
                }
            }
        }
    });

    ui.on_pin_favorite({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |raw_name| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let active = st.config.active_profile().clone();
                let code = encode_profile(&active)
                    .unwrap_or_else(|_| "PNG LOCAL".to_string());
                st.config.add_favorite(raw_name.as_str(), code, active);
                let _ = st.config.save();
                ui.set_fav_name_text("".into());
                st.sync_ui(&ui, false);
                ui.set_share_feedback("FIJADA EN FAVS".into());
                ui.set_share_feedback_error(false);
            }
        }
    });

    ui.on_apply_favorite({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |fav_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                if st.config.apply_favorite_to_active(fav_id.as_str()) {
                    st.sync_ui(&ui, false);
                    ui.set_share_feedback("MIRA APLICADA".into());
                    ui.set_share_feedback_error(false);
                    st.save_and_preview();
                }
            }
        }
    });

    ui.on_copy_favorite_code({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |fav_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let st = state.borrow();
                if let Some(fav) = st.config.favorites.iter().find(|f| f.id == fav_id.as_str()) {
                    if fav.code.starts_with("XH") && set_clipboard_text(&fav.code).is_ok() {
                        ui.set_share_feedback("CÓDIGO COPIADO".into());
                        ui.set_share_feedback_error(false);
                    } else {
                        ui.set_share_feedback("SOLO VECTOR".into());
                        ui.set_share_feedback_error(true);
                    }
                }
            }
        }
    });

    ui.on_delete_favorite({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |fav_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                if st.config.remove_favorite(fav_id.as_str()) {
                    let _ = st.config.save();
                    st.sync_ui(&ui, false);
                }
            }
        }
    });

    ui.on_delete_profile({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let key = id.as_str().to_ascii_lowercase();
                if key != st.config.default_profile_id && st.config.profiles.remove(&key).is_some()
                {
                    if st.config.active_profile_id == key {
                        st.config.active_profile_id = st.config.default_profile_id.clone();
                    }
                    st.sync_ui(&ui, true);
                    st.save_and_reload();
                }
            }
        }
    });

    ui.on_open_link_modal({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow().refresh_open_windows_model(&ui);
                ui.set_custom_exe_text("".into());
                ui.set_custom_name_text("".into());
                ui.set_link_modal_open(true);
            }
        }
    });

    ui.on_refresh_open_windows({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                state.borrow().refresh_open_windows_model(&ui);
            }
        }
    });

    ui.on_link_game_profile({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |exe, name| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                if st
                    .config
                    .upsert_game_profile(exe.as_str(), name.as_str())
                    .is_some()
                {
                    ui.set_link_modal_open(false);
                    st.sync_ui(&ui, true);
                    st.save_and_preview();
                }
            }
        }
    });

    ui.on_toggle_overlay({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.overlay_visible = !st.overlay_visible;
                if !st.overlay_hwnd.is_invalid() {
                    let _ = send_ipc(st.overlay_hwnd, &IpcMessage::ToggleOverlay);
                }
                st.sync_ui(&ui, false);
            }
        }
    });

    ui.on_select_shape({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.active_profile_mut().shape = CrosshairShape::from_ui_index(idx);
                st.sync_ui(&ui, true);
                st.save_and_preview();
            }
        }
    });

    ui.on_browse_png({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let owner = state.borrow().editor_hwnd;
                if let Some(path) = pick_png_file_dialog(owner) {
                    let mut st = state.borrow_mut();
                    let active = st.config.active_profile_mut();
                    active.shape = CrosshairShape::Png;
                    active.png_path = Some(path);
                    st.sync_ui(&ui, true);
                    st.save_and_preview();
                }
            }
        }
    });

    ui.on_toggle_link_lengths({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let active = st.config.active_profile_mut();
                active.link_lengths = !active.link_lengths;
                if active.link_lengths {
                    active.length_v = active.length;
                }
                active.clamp_fields();
                st.sync_ui(&ui, true);
                st.save_and_preview();
            }
        }
    });

    macro_rules! bind_int_param {
        ($cb:ident, $field:ident, $cast:ty) => {
            ui.$cb({
                let state = Rc::clone(&state);
                let ui_weak = ui_weak.clone();
                move |val| {
                    if let Some(ui) = ui_weak.upgrade() {
                        let mut st = state.borrow_mut();
                        let active = st.config.active_profile_mut();
                        active.$field = val as $cast;
                        active.clamp_fields();
                        st.sync_ui(&ui, true);
                        st.save_and_preview();
                    }
                }
            });
        };
    }

    bind_int_param!(on_set_png_scale, png_scale, u16);
    bind_int_param!(on_set_length, length, u16);
    bind_int_param!(on_set_length_v, length_v, u16);
    bind_int_param!(on_set_thickness, thickness, u16);
    bind_int_param!(on_set_gap, gap, u16);
    bind_int_param!(on_set_rotation, rotation, u16);
    bind_int_param!(on_set_scale_x, scale_x, u16);
    bind_int_param!(on_set_scale_y, scale_y, u16);
    bind_int_param!(on_set_opacity, opacity, u8);

    ui.on_reset_scales({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let active = st.config.active_profile_mut();
                active.scale_x = 100;
                active.scale_y = 100;
                active.clamp_fields();
                st.sync_ui(&ui, true);
                st.save_and_preview();
            }
        }
    });
    bind_int_param!(on_set_offset_x, offset_x, i32);
    bind_int_param!(on_set_offset_y, offset_y, i32);

    ui.on_reset_offsets({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let active = st.config.active_profile_mut();
                active.offset_x = 0;
                active.offset_y = 0;
                active.clamp_fields();
                st.sync_ui(&ui, true);
                st.save_and_preview();
            }
        }
    });
    bind_int_param!(on_set_dot_size, dot_size, u16);
    bind_int_param!(on_set_dot_opacity, dot_opacity, u8);
    bind_int_param!(on_set_outline, outline, u16);
    bind_int_param!(on_set_outline_opacity, outline_opacity, u8);
    bind_int_param!(on_set_ring_radius, ring_radius, u16);
    bind_int_param!(on_set_ring_thickness, ring_thickness, u16);

    ui.on_apply_preset({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |preset_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.active_profile_mut().apply_preset(preset_id.as_str());
                st.sync_ui(&ui, true);
                st.save_and_preview();
            }
        }
    });

    ui.on_select_color_hex({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |raw_hex| {
            if let Some(ui) = ui_weak.upgrade() {
                if let Some(rgb) = parse_hex_color(raw_hex.as_str()) {
                    let mut st = state.borrow_mut();
                    let active = st.config.active_profile_mut();
                    if active.color != rgb {
                        active.color = rgb;
                        st.sync_ui(&ui, true);
                        st.save_and_preview();
                    } else {
                        st.sync_ui(&ui, false);
                    }
                }
            }
        }
    });

    ui.on_select_outline_color_hex({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |raw_hex| {
            if let Some(ui) = ui_weak.upgrade() {
                if let Some(rgb) = parse_hex_color(raw_hex.as_str()) {
                    let mut st = state.borrow_mut();
                    let active = st.config.active_profile_mut();
                    active.outline_color = rgb;
                    st.sync_ui(&ui, true);
                    st.save_and_preview();
                }
            }
        }
    });

    ui.on_toggle_center_dot({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let active = st.config.active_profile_mut();
                if active.shape != CrosshairShape::Dot {
                    active.center_dot = !active.center_dot;
                    st.sync_ui(&ui, true);
                    st.save_and_preview();
                }
            }
        }
    });

    ui.on_toggle_dot_round({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let active = st.config.active_profile_mut();
                active.dot_round = !active.dot_round;
                st.sync_ui(&ui, true);
                st.save_and_preview();
            }
        }
    });

    ui.on_toggle_outer_ring({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let active = st.config.active_profile_mut();
                active.outer_ring = !active.outer_ring;
                st.sync_ui(&ui, true);
                st.save_and_preview();
            }
        }
    });

    ui.on_select_backend_kind({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                let kind = match idx {
                    1 => OverlayBackendKind::Win32,
                    2 => {
                        let _ = enable_gamebar_no_recording();
                        OverlayBackendKind::GameBar
                    }
                    _ => {
                        if is_gamebar_installed() {
                            let _ = enable_gamebar_no_recording();
                        }
                        OverlayBackendKind::Auto
                    }
                };
                let mut st = state.borrow_mut();
                st.config.overlay_backend = kind;
                let _ = st.config.save();
                if !st.overlay_hwnd.is_invalid() {
                    let _ = send_ipc(st.overlay_hwnd, &IpcMessage::SetOverlayBackend(kind));
                }
                st.sync_ui(&ui, false);
                if kind == OverlayBackendKind::GameBar && !GameBarBackend::is_widget_alive() {
                    ui.set_gamebar_wizard_open(true);
                }
            }
        }
    });

    ui.on_refresh_gamebar_status({
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let installed = is_gamebar_installed();
                let reticle_ok = GameBarBackend::is_widget_alive();
                let fps_ok = GameBarBackend::is_fps_widget_alive();
                ui.set_gamebar_installed(installed);
                ui.set_gamebar_alive(reticle_ok);
                ui.set_fps_gamebar_alive(fps_ok);

                let etw_mode = FpsEtwMonitor::telemetry_mode();
                let etw_ready = matches!(
                    etw_mode,
                    FpsTelemetryMode::ServiceInstalled | FpsTelemetryMode::DirectEtw
                );
                ui.set_fps_etw_ready(etw_ready);
                ui.set_fps_etw_outdated(etw_mode == FpsTelemetryMode::ServiceOutdated);
                ui.set_fps_etw_status(
                    match etw_mode {
                        FpsTelemetryMode::ServiceInstalled => {
                            "SERVICIO ETW FLUIDO ACTIVO (50MS · 0% INYECCIÓN)"
                        }
                        FpsTelemetryMode::ServiceOutdated => {
                            "SERVICIO FPS DESACTUALIZADO · TOCÁ ACTUALIZAR"
                        }
                        FpsTelemetryMode::DirectEtw => "ETW DIRECTO ACTIVO · 0% INYECCIÓN",
                        FpsTelemetryMode::NeedsSetup => {
                            "INSTALÁ EL SERVICIO FPS (1 VEZ, SIN REINICIAR)"
                        }
                    }
                    .into(),
                );

                let (msg, is_err) = if !installed {
                    ("XBOX GAME BAR NO INSTALADA EN WINDOWS", true)
                } else if reticle_ok {
                    ("OK · WIDGET 'ZeroCrosshair HUD' CONECTADO", false)
                } else {
                    ("NO DETECTADO · ABRÍ WIN+G Y FIJÁ 'ZeroCrosshair HUD'", true)
                };
                ui.set_gamebar_probe_msg(msg.into());

                let (fps_msg, fps_err) = match etw_mode {
                    FpsTelemetryMode::ServiceInstalled => (
                        if fps_ok {
                            "OK · SERVICIO FPS FLUIDO · WIDGET GAME BAR CONECTADO"
                        } else {
                            "OK · SERVICIO FPS FLUIDO (WIN32 ACTIVO)"
                        },
                        false,
                    ),
                    FpsTelemetryMode::ServiceOutdated => (
                        "TOCÁ 'ACTUALIZAR' (1 CLIC UAC) PARA FPS FLUIDOS EN TIEMPO REAL",
                        true,
                    ),
                    FpsTelemetryMode::DirectEtw => ("OK · TELEMETRÍA ETW DIRECTA ACTIVA", false),
                    FpsTelemetryMode::NeedsSetup => (
                        "TOCÁ 'ACTIVAR FPS' (1 CLIC UAC) PARA MEDIR FPS REALES",
                        true,
                    ),
                };
                ui.set_fps_probe_msg(fps_msg.into());
                ui.set_share_feedback(
                    if etw_ready && reticle_ok {
                        "TODO OK"
                    } else if reticle_ok {
                        "WIDGET OK"
                    } else if etw_ready {
                        "FPS ETW OK"
                    } else {
                        "REVISAR ESTADO"
                    }
                    .into(),
                );
                ui.set_share_feedback_error(is_err && fps_err);
            }
        }
    });

    ui.on_install_fps_service({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                match FpsEtwMonitor::install_service_via_uac() {
                    Ok(()) => {
                        let st = state.borrow();
                        st.save_and_sync_fps();
                        ui.set_fps_etw_ready(true);
                        ui.set_fps_etw_outdated(false);
                        ui.set_fps_etw_status("SERVICIO ETW FLUIDO ACTIVO (50MS · 0% INYECCIÓN)".into());
                        ui.set_fps_probe_msg("OK · SERVICIO ACTUALIZADO · FPS FLUIDOS EN TIEMPO REAL".into());
                        ui.set_share_feedback("FPS ACTIVADO".into());
                        ui.set_share_feedback_error(false);
                    }
                    Err(err) => {
                        let etw_mode = FpsEtwMonitor::telemetry_mode();
                        let ready = matches!(
                            etw_mode,
                            FpsTelemetryMode::ServiceInstalled | FpsTelemetryMode::DirectEtw
                        );
                        ui.set_fps_etw_ready(ready);
                        ui.set_fps_etw_outdated(etw_mode == FpsTelemetryMode::ServiceOutdated);
                        ui.set_fps_probe_msg(err.into());
                        ui.set_share_feedback("ERROR SERVICIO".into());
                        ui.set_share_feedback_error(true);
                    }
                }
            }
        }
    });

    ui.on_open_gamebar_overlay({
        let ui_weak = ui_weak.clone();
        move || {
            let installed = is_gamebar_installed();
            if installed {
                let _ = enable_gamebar_no_recording();
                let _ = open_gamebar_native();
            }
            if let Some(ui) = ui_weak.upgrade() {
                let reticle_ok = GameBarBackend::is_widget_alive();
                let fps_ok = GameBarBackend::is_fps_widget_alive();
                ui.set_gamebar_installed(installed);
                ui.set_gamebar_alive(reticle_ok);
                ui.set_fps_gamebar_alive(fps_ok);
                if installed {
                    ui.set_gamebar_probe_msg("ENVIADO WIN+G · ELEGÍ 'ZeroCrosshair HUD'".into());
                    ui.set_share_feedback("ABRIENDO WIN+G".into());
                    ui.set_share_feedback_error(false);
                } else {
                    ui.set_gamebar_probe_msg("XBOX GAME BAR NO INSTALADA (USÁ INSTALAR STORE)".into());
                    ui.set_share_feedback("SIN GAME BAR".into());
                    ui.set_share_feedback_error(true);
                }
            }
        }
    });

    ui.on_install_gamebar_store(move || {
        open_shell_uri("ms-windows-store://pdp/?ProductId=9NZKPSTSNW4P");
    });

    ui.on_toggle_fps_enabled({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.fps.enabled = !st.config.fps.enabled;
                st.sync_ui(&ui, false);
                st.save_and_sync_fps();
            }
        }
    });

    ui.on_select_fps_position({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.fps.position = FpsPosition::from_ui_index(idx);
                st.sync_ui(&ui, false);
                st.save_and_sync_fps();
            }
        }
    });

    ui.on_toggle_fps_show_label({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.fps.show_label = !st.config.fps.show_label;
                st.sync_ui(&ui, false);
                st.save_and_sync_fps();
            }
        }
    });

    ui.on_select_fps_label_position({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.fps.label_position = FpsLabelPosition::from_ui_index(idx);
                st.sync_ui(&ui, false);
                st.save_and_sync_fps();
            }
        }
    });

    ui.on_set_fps_size({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |val| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.fps.size = val as u16;
                st.config.fps.clamp_fields();
                st.sync_ui(&ui, false);
                st.save_and_sync_fps();
            }
        }
    });

    ui.on_select_fps_color_hex({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |raw_hex| {
            if let Some(ui) = ui_weak.upgrade() {
                if let Some(rgb) = parse_hex_color(raw_hex.as_str()) {
                    let mut st = state.borrow_mut();
                    if st.config.fps.color != rgb {
                        st.config.fps.color = rgb;
                        st.sync_ui(&ui, false);
                        st.save_and_sync_fps();
                    } else {
                        st.sync_ui(&ui, false);
                    }
                }
            }
        }
    });

    ui.on_set_fps_opacity({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |val| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.fps.opacity = val as u8;
                st.config.fps.clamp_fields();
                st.sync_ui(&ui, false);
                st.save_and_sync_fps();
            }
        }
    });

    ui.on_toggle_fps_bg_enabled({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.fps.bg_enabled = !st.config.fps.bg_enabled;
                st.sync_ui(&ui, false);
                st.save_and_sync_fps();
            }
        }
    });

    ui.on_select_fps_bg_color_hex({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |raw_hex| {
            if let Some(ui) = ui_weak.upgrade() {
                if let Some(rgb) = parse_hex_color(raw_hex.as_str()) {
                    let mut st = state.borrow_mut();
                    if st.config.fps.bg_color != rgb {
                        st.config.fps.bg_color = rgb;
                        st.sync_ui(&ui, false);
                        st.save_and_sync_fps();
                    } else {
                        st.sync_ui(&ui, false);
                    }
                }
            }
        }
    });

    ui.on_set_fps_bg_opacity({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |val| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.fps.bg_opacity = val as u8;
                st.config.fps.clamp_fields();
                st.sync_ui(&ui, false);
                st.save_and_sync_fps();
            }
        }
    });

    ui.on_toggle_auto_detect_games({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.auto_detect_games = !st.config.auto_detect_games;
                let auto_detect = st.config.auto_detect_games;
                let _ = st.config.save();
                if !st.overlay_hwnd.is_invalid() {
                    let _ = send_ipc(
                        st.overlay_hwnd,
                        &IpcMessage::SetAutoDetectGames(auto_detect),
                    );
                }
                st.sync_ui(&ui, false);
            }
        }
    });

    ui.on_toggle_autostart_windows({
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let next = !is_autostart_enabled();
                let _ = set_autostart_enabled(next);
                ui.set_autostart_windows(is_autostart_enabled());
            }
        }
    });

    ui.on_cycle_monitor({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.monitors = enumerate_monitors();
                let count = st.monitors.len().max(1);
                let active = st.config.active_profile_mut();
                active.monitor_index = (active.monitor_index + 1) % count;
                st.sync_ui(&ui, true);
                st.save_and_preview();
            }
        }
    });

    ui.on_toggle_hide_ads({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let active = st.config.active_profile_mut();
                active.ocultar_al_apuntar = !active.ocultar_al_apuntar;
                st.sync_ui(&ui, true);
                st.save_and_preview();
            }
        }
    });

    ui.on_toggle_auto_hide_desktop({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.config.ocultar_en_escritorio = !st.config.ocultar_en_escritorio;
                let auto_hide = st.config.ocultar_en_escritorio;
                let _ = st.config.save();
                if !st.overlay_hwnd.is_invalid() {
                    let _ = send_ipc(st.overlay_hwnd, &IpcMessage::SetDesktopAutoHide(auto_hide));
                }
                st.sync_ui(&ui, false);
            }
        }
    });

    ui.on_set_preview_bg({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |mode| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                st.preview_bg_mode = mode.clamp(0, 2) as u8;
                st.sync_ui(&ui, false);
            }
        }
    });

    ui.on_copy_share_code({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                let st = state.borrow();
                match encode_profile(st.config.active_profile()) {
                    Ok(code) => {
                        if set_clipboard_text(&code).is_ok() {
                            ui.set_share_code_text(code.into());
                            ui.set_share_feedback("COPIADO".into());
                            ui.set_share_feedback_error(false);
                        } else {
                            ui.set_share_feedback("ERROR PORTAPAPELES".into());
                            ui.set_share_feedback_error(true);
                        }
                    }
                    Err(err) => {
                        ui.set_share_feedback(err.short_message().into());
                        ui.set_share_feedback_error(true);
                    }
                }
            }
        }
    });

    ui.on_import_share_code({
        let state = Rc::clone(&state);
        let ui_weak = ui_weak.clone();
        move |typed_code| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                let candidate_owned = typed_code.trim().to_string();
                let source_code = if !candidate_owned.is_empty()
                    && candidate_owned != st.last_generated_code
                    && candidate_owned != "PNG LOCAL (SOLO VECTOR)"
                {
                    candidate_owned
                } else if let Ok(clip) = get_clipboard_text() {
                    clip.trim().to_string()
                } else {
                    candidate_owned
                };

                let base = st.config.active_profile().clone();
                match decode_to_profile(&source_code, &base) {
                    Ok(updated) => {
                        *st.config.active_profile_mut() = updated;
                        st.sync_ui(&ui, false);
                        ui.set_share_feedback("IMPORTADO".into());
                        ui.set_share_feedback_error(false);
                        st.save_and_preview();
                    }
                    Err(err) => {
                        ui.set_share_feedback(err.short_message().into());
                        ui.set_share_feedback_error(true);
                    }
                }
            }
        }
    });

    ui.show().map_err(|e| format!("Failed to show EditorWindow: {e}"))?;

    ui.window().with_winit_window(|w| {
        if let Ok(handle) = w.window_handle() {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                let raw_hwnd = win32.hwnd.get();
                let mut st = state.borrow_mut();
                st.editor_hwnd = Some(HWND(raw_hwnd as *mut c_void));
                if !st.overlay_hwnd.is_invalid() {
                    let _ = send_ipc(st.overlay_hwnd, &IpcMessage::RegisterEditorHwnd(raw_hwnd));
                }
            }
        }
    });

    let _ = slint::run_event_loop();
    let _ = state.borrow().config.save();
    drop(ui);
    Ok(())
}
