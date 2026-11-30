//! Lightweight dual-backend presenter for the tactical FPS counter HUD.
//! Supports `Auto` (Win32 on desktop/borderless, automatic hand-off to unified `ZeroCrosshair HUD`
//! Xbox Game Bar widget in fullscreen games when pinned), `Win32`, and `GameBar`.
//! Never renders both backends simultaneously (zero double HUD).

use crate::backend::{BgraSurface, OverlayBackend};
use crate::fps_renderer::{compute_fps_origin, render_fps_surface};
use crate::monitor::{enumerate_monitors, select_monitor, MonitorRect};
use crate::overlay_gamebar::{GameBarBackend, FPS_SURFACE_LEAF_NAME, FPS_UPDATE_LEAF_NAME};
use crate::overlay_win32::Win32LayeredBackend;
use crate::profiles::{FpsConfig, OverlayBackendKind};

/// Manages the FPS HUD surface and only pushes frames to the active backend when the FPS
/// integer, visual config, or monitor actually changes (zero GDI/syscall waste in hot loop).
pub struct FpsOverlayPresenter {
    win32: Win32LayeredBackend,
    gamebar: Option<GameBarBackend>,
    mode: OverlayBackendKind,
    active_is_gamebar: bool,
    visible: bool,
    last_fps: Option<u32>,
    last_cfg: Option<FpsConfig>,
    last_monitor_index: usize,
    cached_monitor: Option<MonitorRect>,
    last_width: i32,
    last_height: i32,
}

impl FpsOverlayPresenter {
    pub fn create(mode: OverlayBackendKind) -> Result<Self, String> {
        let win32 = Win32LayeredBackend::create(None)?;
        let gamebar = if mode != OverlayBackendKind::Win32 {
            GameBarBackend::create_for_leaves(FPS_SURFACE_LEAF_NAME, FPS_UPDATE_LEAF_NAME).ok()
        } else {
            None
        };
        Ok(Self {
            win32,
            gamebar,
            mode,
            active_is_gamebar: false,
            visible: false,
            last_fps: None,
            last_cfg: None,
            last_monitor_index: 0,
            cached_monitor: None,
            last_width: 64,
            last_height: 24,
        })
    }

    pub fn set_mode(&mut self, mode: OverlayBackendKind, fg_is_fullscreen_game: bool) {
        self.mode = mode;
        if mode == OverlayBackendKind::Win32 {
            if let Some(ref mut gb) = self.gamebar {
                gb.set_visible(false);
            }
            self.gamebar = None;
        } else if self.gamebar.is_none() {
            self.gamebar =
                GameBarBackend::create_for_leaves(FPS_SURFACE_LEAF_NAME, FPS_UPDATE_LEAF_NAME).ok();
            self.last_cfg = None; // push current surface into newly attached channel
        }
        self.sync_presentation(fg_is_fullscreen_game);
    }

    pub fn sync_presentation(&mut self, fg_is_fullscreen_game: bool) {
        let want_gamebar = match self.mode {
            OverlayBackendKind::Win32 => false,
            OverlayBackendKind::GameBar => self.gamebar.is_some(),
            OverlayBackendKind::Auto => {
                fg_is_fullscreen_game
                    && self.gamebar.is_some()
                    && GameBarBackend::is_fps_widget_alive()
            }
        };
        if want_gamebar != self.active_is_gamebar {
            self.active_is_gamebar = want_gamebar;
            self.last_cfg = None; // ensure fresh surface on active channel
        }
        self.apply_visibility();
    }

    fn apply_visibility(&mut self) {
        if self.active_is_gamebar {
            self.win32.set_visible(false);
            if let Some(ref mut gb) = self.gamebar {
                gb.set_visible(self.visible);
            }
        } else {
            if let Some(ref mut gb) = self.gamebar {
                gb.set_visible(false);
            }
            self.win32.set_visible(self.visible);
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.apply_visibility();
    }

    /// Redraws and repositions the FPS HUD strictly when the displayed value, config, or monitor changed.
    pub fn update(
        &mut self,
        fps: Option<u32>,
        cfg: &FpsConfig,
        monitor_index: usize,
        force_redraw: bool,
    ) {
        if !force_redraw
            && self.last_fps == fps
            && self.last_monitor_index == monitor_index
            && self.last_cfg.as_ref() == Some(cfg)
        {
            return;
        }

        let surface: BgraSurface = render_fps_surface(fps, cfg);
        let monitor_changed = self.cached_monitor.is_none() || self.last_monitor_index != monitor_index;
        let sw = surface.width as i32;
        let sh = surface.height as i32;
        self.last_width = sw;
        self.last_height = sh;
        self.last_fps = fps;
        self.last_cfg = Some(cfg.clone());
        self.last_monitor_index = monitor_index;

        // Push strictly to the active backend (zero GDI CreateDIBSection/UpdateLayeredWindow
        // overhead while gaming in Fullscreen Exclusive Game Bar, and zero EnumDisplayMonitors
        // syscalls on every 50ms tick).
        if self.active_is_gamebar {
            if let Some(ref mut gb) = self.gamebar {
                gb.set_offsets(cfg.position.to_ui_index(), 0);
                let _ = gb.apply_surface(&surface, 0, 0);
            }
        } else {
            if monitor_changed {
                let monitors = enumerate_monitors();
                self.cached_monitor = select_monitor(&monitors, monitor_index).cloned();
            }
            let (x, y) = if let Some(ref mon) = self.cached_monitor {
                compute_fps_origin(mon, sw, sh, cfg.position)
            } else {
                (14, 14)
            };
            let _ = self.win32.apply_surface(&surface, x, y);
        }
    }

    /// Repositions the FPS HUD after a resolution/DPI change (e.g., 1920x1080 <-> 1440x1080 4:3).
    pub fn reposition(&mut self, cfg: &FpsConfig, monitor_index: usize) {
        let monitors = enumerate_monitors();
        self.cached_monitor = select_monitor(&monitors, monitor_index).cloned();
        self.last_monitor_index = monitor_index;
        if let Some(ref mon) = self.cached_monitor {
            let (x, y) = compute_fps_origin(mon, self.last_width, self.last_height, cfg.position);
            if self.active_is_gamebar {
                if let Some(ref mut gb) = self.gamebar {
                    gb.set_offsets(cfg.position.to_ui_index(), 0);
                    let _ = gb.set_position(x, y, self.last_width, self.last_height);
                }
            } else {
                let _ = self
                    .win32
                    .set_position(x, y, self.last_width, self.last_height);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::FpsPosition;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    #[test]
    fn win32_fps_overlay_moves_hwnd_to_all_six_positions() {
        let mut presenter =
            FpsOverlayPresenter::create(OverlayBackendKind::Win32).expect("create presenter");
        let mut cfg = FpsConfig {
            enabled: true,
            size: 16,
            ..Default::default()
        };

        let mut origins = Vec::new();
        for pos in [
            FpsPosition::TopLeft,
            FpsPosition::TopCenter,
            FpsPosition::TopRight,
            FpsPosition::BottomLeft,
            FpsPosition::BottomCenter,
            FpsPosition::BottomRight,
        ] {
            cfg.position = pos;
            presenter.update(Some(240), &cfg, 0, false);
            let mut rc = RECT::default();
            unsafe { GetWindowRect(presenter.win32.hwnd(), &mut rc) }.expect("GetWindowRect");
            origins.push((rc.left, rc.top));
        }

        // All 6 screen anchor coordinates must be strictly distinct and geometrically ordered.
        assert!(origins[0].0 < origins[1].0 && origins[1].0 < origins[2].0);
        assert_eq!(origins[0].1, origins[1].1);
        assert_eq!(origins[1].1, origins[2].1);
        assert!(origins[3].0 < origins[4].0 && origins[4].0 < origins[5].0);
        assert_eq!(origins[3].1, origins[4].1);
        assert_eq!(origins[4].1, origins[5].1);
        assert!(origins[0].1 < origins[3].1);
    }
}
