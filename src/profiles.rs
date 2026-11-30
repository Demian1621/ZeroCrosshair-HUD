//! Crosshair profile data model, `profiles.json` persistence, tactical presets,
//! and O(1) in-memory exe lookup.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}

fn default_dot_size() -> u16 {
    2
}

fn default_full_opacity() -> u8 {
    100
}

fn default_ring_radius() -> u16 {
    16
}

fn default_ring_thickness() -> u16 {
    2
}

fn default_png_scale() -> u16 {
    100
}

fn default_scale_pct() -> u16 {
    100
}

fn default_fps_size() -> u16 {
    18
}

fn default_fps_color() -> [u8; 3] {
    [0x2B, 0xFF, 0x88]
}

fn default_fps_bg_color() -> [u8; 3] {
    [0x0A, 0x0C, 0x0E]
}

fn default_fps_bg_opacity() -> u8 {
    70
}

/// Active overlay presentation mode (`Auto` uses ultra-light Win32 on desktop/borderless
/// and seamlessly hands off to the pinned Xbox Game Bar widget in fullscreen games).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OverlayBackendKind {
    #[default]
    Auto,
    Win32,
    GameBar,
}

/// Six screen anchor positions for the real-time ETW FPS counter HUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FpsPosition {
    #[default]
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl FpsPosition {
    pub fn from_ui_index(index: i32) -> Self {
        match index {
            1 => Self::TopCenter,
            2 => Self::TopRight,
            3 => Self::BottomLeft,
            4 => Self::BottomCenter,
            5 => Self::BottomRight,
            _ => Self::TopLeft,
        }
    }

    pub fn to_ui_index(self) -> i32 {
        match self {
            Self::TopLeft => 0,
            Self::TopCenter => 1,
            Self::TopRight => 2,
            Self::BottomLeft => 3,
            Self::BottomCenter => 4,
            Self::BottomRight => 5,
        }
    }
}

/// Placement of the optional `"FPS"` text label relative to the numeric FPS counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FpsLabelPosition {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

impl FpsLabelPosition {
    pub fn from_ui_index(index: i32) -> Self {
        match index {
            0 => Self::Left,
            2 => Self::Top,
            3 => Self::Bottom,
            _ => Self::Right,
        }
    }

    pub fn to_ui_index(self) -> i32 {
        match self {
            Self::Left => 0,
            Self::Right => 1,
            Self::Top => 2,
            Self::Bottom => 3,
        }
    }
}

/// Complete visual & placement configuration for the zero-overhead ETW FPS counter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FpsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_fps_size")]
    pub size: u16,
    #[serde(default = "default_fps_color")]
    pub color: [u8; 3],
    #[serde(default = "default_full_opacity")]
    pub opacity: u8,
    #[serde(default = "default_true")]
    pub bg_enabled: bool,
    #[serde(default = "default_fps_bg_color")]
    pub bg_color: [u8; 3],
    #[serde(default = "default_fps_bg_opacity")]
    pub bg_opacity: u8,
    #[serde(default)]
    pub position: FpsPosition,
    #[serde(default = "default_true")]
    pub show_label: bool,
    #[serde(default)]
    pub label_position: FpsLabelPosition,
}

impl Default for FpsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            size: default_fps_size(),
            color: default_fps_color(),
            opacity: 100,
            bg_enabled: true,
            bg_color: default_fps_bg_color(),
            bg_opacity: default_fps_bg_opacity(),
            position: FpsPosition::TopLeft,
            show_label: true,
            label_position: FpsLabelPosition::Right,
        }
    }
}

impl FpsConfig {
    pub fn clamp_fields(&mut self) {
        self.size = self.size.clamp(6, 36);
        self.opacity = self.opacity.clamp(10, 100);
        self.bg_opacity = self.bg_opacity.clamp(0, 100);
    }
}

/// Supported crosshair geometries (`Png` loads a local raster image instead of vector lines).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CrosshairShape {
    Cross,
    XCross,
    TShape,
    Chevron,
    Circle,
    Brackets,
    Dot,
    Png,
}

impl CrosshairShape {
    /// Short tactical HUD label for the shape.
    pub fn label(self) -> &'static str {
        match self {
            Self::Cross => "CRUZ",
            Self::XCross => "X",
            Self::TShape => "T",
            Self::Chevron => "CHEVRÓN",
            Self::Circle => "CÍRC",
            Self::Brackets => "CORCH",
            Self::Dot => "PUNTO",
            Self::Png => "PNG",
        }
    }

    /// Maps UI tab index (`0..=7`) to `CrosshairShape`.
    pub fn from_ui_index(index: i32) -> Self {
        match index {
            1 => Self::XCross,
            2 => Self::TShape,
            3 => Self::Chevron,
            4 => Self::Circle,
            5 => Self::Brackets,
            6 => Self::Dot,
            7 => Self::Png,
            _ => Self::Cross,
        }
    }

    /// Maps `CrosshairShape` to UI tab index (`0..=7`).
    pub fn to_ui_index(self) -> i32 {
        match self {
            Self::Cross => 0,
            Self::XCross => 1,
            Self::TShape => 2,
            Self::Chevron => 3,
            Self::Circle => 4,
            Self::Brackets => 5,
            Self::Dot => 6,
            Self::Png => 7,
        }
    }
}

/// Complete visual and behavioral configuration for a single game or default profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrosshairProfile {
    pub display_name: String,
    pub executable: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub shape: CrosshairShape,
    pub length: u16,
    #[serde(default = "default_true")]
    pub link_lengths: bool,
    #[serde(default)]
    pub length_v: u16,
    pub thickness: u16,
    pub gap: u16,
    #[serde(default)]
    pub rotation: u16,
    pub center_dot: bool,
    #[serde(default = "default_dot_size")]
    pub dot_size: u16,
    #[serde(default = "default_full_opacity")]
    pub dot_opacity: u8,
    #[serde(default)]
    pub dot_round: bool,
    pub outline: u16,
    #[serde(default = "default_full_opacity")]
    pub outline_opacity: u8,
    #[serde(default)]
    pub outline_color: [u8; 3],
    #[serde(default)]
    pub outer_ring: bool,
    #[serde(default = "default_ring_radius")]
    pub ring_radius: u16,
    #[serde(default = "default_ring_thickness")]
    pub ring_thickness: u16,
    pub color: [u8; 3],
    pub opacity: u8,
    #[serde(default = "default_scale_pct")]
    pub scale_x: u16,
    #[serde(default = "default_scale_pct")]
    pub scale_y: u16,
    pub offset_x: i32,
    pub offset_y: i32,
    pub png_path: Option<String>,
    #[serde(default = "default_png_scale")]
    pub png_scale: u16,
    pub ocultar_al_apuntar: bool,
    pub monitor_index: usize,
}

impl Default for CrosshairProfile {
    fn default() -> Self {
        Self {
            display_name: "DEFAULT".to_string(),
            executable: String::new(),
            enabled: true,
            shape: CrosshairShape::Cross,
            length: 12,
            link_lengths: true,
            length_v: 12,
            thickness: 2,
            gap: 4,
            rotation: 0,
            center_dot: true,
            dot_size: 2,
            dot_opacity: 100,
            dot_round: false,
            outline: 1,
            outline_opacity: 100,
            outline_color: [0, 0, 0],
            outer_ring: false,
            ring_radius: 16,
            ring_thickness: 2,
            color: [0x2B, 0xFF, 0x88],
            opacity: 100,
            scale_x: 100,
            scale_y: 100,
            offset_x: 0,
            offset_y: 0,
            png_path: None,
            png_scale: 100,
            ocultar_al_apuntar: false,
            monitor_index: 0,
        }
    }
}

impl CrosshairProfile {
    /// Returns the effective vertical arm length respecting `link_lengths`.
    pub fn effective_length_v(&self) -> u16 {
        if self.link_lengths || self.length_v == 0 {
            self.length.clamp(1, 64)
        } else {
            self.length_v.clamp(1, 64)
        }
    }

    /// Clamps numeric parameters to safe geometric and rendering ranges.
    pub fn clamp_fields(&mut self) {
        self.length = self.length.clamp(1, 64);
        if self.link_lengths || self.length_v == 0 {
            self.length_v = self.length;
        } else {
            self.length_v = self.length_v.clamp(1, 64);
        }
        self.thickness = self.thickness.clamp(1, 16);
        self.gap = self.gap.clamp(0, 32);
        self.rotation = self.rotation.clamp(0, 45);
        self.dot_size = self.dot_size.clamp(1, 12);
        self.dot_opacity = self.dot_opacity.clamp(0, 100);
        self.outline = self.outline.clamp(0, 6);
        self.outline_opacity = self.outline_opacity.clamp(0, 100);
        self.ring_radius = self.ring_radius.clamp(6, 48);
        self.ring_thickness = self.ring_thickness.clamp(1, 8);
        self.opacity = self.opacity.clamp(0, 100);
        self.scale_x = self.scale_x.clamp(25, 300);
        self.scale_y = self.scale_y.clamp(25, 300);
        self.offset_x = self.offset_x.clamp(-100, 100);
        self.offset_y = self.offset_y.clamp(-100, 100);
        self.png_scale = self.png_scale.clamp(25, 200);
    }

    /// Applies one of the tactical 1-click presets while preserving profile game binding.
    pub fn apply_preset(&mut self, preset_id: &str) {
        self.png_path = None;
        self.rotation = 0;
        self.scale_x = 100;
        self.scale_y = 100;
        self.outline_color = [0, 0, 0];
        match preset_id {
            "cs2" => {
                self.shape = CrosshairShape::Cross;
                self.length = 8;
                self.link_lengths = true;
                self.length_v = 8;
                self.thickness = 2;
                self.gap = 3;
                self.center_dot = false;
                self.dot_size = 2;
                self.dot_opacity = 100;
                self.dot_round = false;
                self.outline = 1;
                self.outline_opacity = 100;
                self.outer_ring = false;
                self.color = [0x2B, 0xFF, 0x88];
                self.opacity = 100;
            }
            "val" => {
                self.shape = CrosshairShape::Cross;
                self.length = 6;
                self.link_lengths = true;
                self.length_v = 6;
                self.thickness = 2;
                self.gap = 2;
                self.center_dot = true;
                self.dot_size = 2;
                self.dot_opacity = 100;
                self.dot_round = false;
                self.outline = 1;
                self.outline_opacity = 80;
                self.outer_ring = false;
                self.color = [0x00, 0xE5, 0xFF];
                self.opacity = 100;
            }
            "holo" => {
                self.shape = CrosshairShape::Dot;
                self.center_dot = true;
                self.dot_size = 2;
                self.dot_opacity = 100;
                self.dot_round = true;
                self.outline = 1;
                self.outline_opacity = 75;
                self.outer_ring = true;
                self.ring_radius = 16;
                self.ring_thickness = 2;
                self.color = [0xFF, 0x4D, 0x4D];
                self.opacity = 95;
            }
            "acog" => {
                self.shape = CrosshairShape::Chevron;
                self.length = 10;
                self.link_lengths = true;
                self.length_v = 10;
                self.thickness = 2;
                self.gap = 2;
                self.center_dot = true;
                self.dot_size = 2;
                self.dot_opacity = 100;
                self.dot_round = true;
                self.outline = 1;
                self.outline_opacity = 90;
                self.outer_ring = false;
                self.color = [0xFF, 0xE6, 0x00];
                self.opacity = 100;
            }
            "dot" => {
                self.shape = CrosshairShape::Dot;
                self.center_dot = true;
                self.dot_size = 3;
                self.dot_opacity = 100;
                self.dot_round = true;
                self.outline = 1;
                self.outline_opacity = 85;
                self.outer_ring = false;
                self.color = [0x2B, 0xFF, 0x88];
                self.opacity = 100;
            }
            _ => {}
        }
        self.clamp_fields();
    }
}

/// Saved/pinned favorite crosshair design with share code for 1-click apply or copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FavoriteCrosshair {
    pub id: String,
    pub name: String,
    pub code: String,
    pub profile: CrosshairProfile,
}

/// Persistent configuration backed by `profiles.json` and held in RAM as a `HashMap`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub version: u32,
    pub ocultar_en_escritorio: bool,
    #[serde(default = "default_true")]
    pub auto_detect_games: bool,
    #[serde(default)]
    pub overlay_backend: OverlayBackendKind,
    #[serde(default)]
    pub fps: FpsConfig,
    #[serde(default)]
    pub favorites: Vec<FavoriteCrosshair>,
    pub default_profile_id: String,
    pub active_profile_id: String,
    pub profiles: HashMap<String, CrosshairProfile>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut profiles = HashMap::new();

        profiles.insert("default".to_string(), CrosshairProfile::default());

        profiles.insert(
            "cs2.exe".to_string(),
            CrosshairProfile {
                display_name: "CS2".to_string(),
                executable: "cs2.exe".to_string(),
                length: 10,
                length_v: 10,
                gap: 3,
                ..CrosshairProfile::default()
            },
        );

        profiles.insert(
            "valorant-win64-shipping.exe".to_string(),
            CrosshairProfile {
                display_name: "VALORANT".to_string(),
                executable: "VALORANT-Win64-Shipping.exe".to_string(),
                length: 8,
                length_v: 8,
                gap: 2,
                center_dot: false,
                color: [0x00, 0xE5, 0xFF],
                ocultar_al_apuntar: true,
                ..CrosshairProfile::default()
            },
        );

        profiles.insert(
            "rustclient.exe".to_string(),
            CrosshairProfile {
                display_name: "RUST".to_string(),
                executable: "RustClient.exe".to_string(),
                shape: CrosshairShape::TShape,
                length: 11,
                length_v: 11,
                gap: 3,
                color: [0xFF, 0xE6, 0x00],
                opacity: 95,
                ocultar_al_apuntar: true,
                ..CrosshairProfile::default()
            },
        );

        Self {
            version: 1,
            ocultar_en_escritorio: false,
            auto_detect_games: true,
            overlay_backend: OverlayBackendKind::Auto,
            fps: FpsConfig::default(),
            favorites: Vec::new(),
            default_profile_id: "default".to_string(),
            active_profile_id: "default".to_string(),
            profiles,
        }
    }
}

impl AppConfig {
    /// Resolves `profiles.json` location: portable beside the executable if present,
    /// otherwise `%APPDATA%\ZeroCrosshair\profiles.json`.
    pub fn config_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let portable = dir.join("profiles.json");
                if portable.exists() {
                    return portable;
                }
            }
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata)
                .join("ZeroCrosshair")
                .join("profiles.json");
        }
        PathBuf::from("profiles.json")
    }

    /// Loads `profiles.json` from the standard location or initializes defaults on disk.
    pub fn load_or_default() -> Self {
        let path = Self::config_path();
        Self::load_from_path(&path)
    }

    /// Loads `profiles.json` from `path` or writes and returns defaults if missing/invalid.
    pub fn load_from_path(path: &Path) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(mut parsed) = serde_json::from_str::<AppConfig>(&raw) {
                parsed.normalize();
                return parsed;
            }
        }
        let cfg = Self::default();
        let _ = cfg.save_to_path(path);
        cfg
    }

    /// Atomically persists configuration to the standard `profiles.json` path.
    pub fn save(&self) -> Result<(), String> {
        self.save_to_path(&Self::config_path())
    }

    /// Atomically writes configuration to `path` via a sibling `.tmp` file.
    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("No se pudo crear carpeta de perfiles: {e}"))?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Error al serializar perfiles: {e}"))?;
        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, json.as_bytes())
            .map_err(|e| format!("No se pudo escribir archivo temporal: {e}"))?;
        fs::rename(&tmp_path, path)
            .map_err(|e| format!("No se pudo guardar profiles.json: {e}"))?;
        Ok(())
    }

    /// Ensures keys are lowercase, fields are clamped, and active/default profile IDs exist.
    pub fn normalize(&mut self) {
        self.fps.clamp_fields();
        for fav in &mut self.favorites {
            fav.profile.clamp_fields();
        }
        let mut normalized = HashMap::with_capacity(self.profiles.len());
        for (k, mut v) in self.profiles.drain() {
            v.clamp_fields();
            let key = k.trim().to_ascii_lowercase();
            if !key.is_empty() {
                normalized.insert(key, v);
            }
        }
        if normalized.is_empty() {
            let defaults = Self::default();
            *self = defaults;
            return;
        }
        self.profiles = normalized;

        let def_lower = self.default_profile_id.to_ascii_lowercase();
        if self.profiles.contains_key(&def_lower) {
            self.default_profile_id = def_lower;
        } else if self.profiles.contains_key("default") {
            self.default_profile_id = "default".to_string();
        } else if let Some(first_key) = self.profiles.keys().next().cloned() {
            self.default_profile_id = first_key;
        }

        let act_lower = self.active_profile_id.to_ascii_lowercase();
        if self.profiles.contains_key(&act_lower) {
            self.active_profile_id = act_lower;
        } else {
            self.active_profile_id = self.default_profile_id.clone();
        }
    }

    /// O(1) lookup by lowercase executable name (e.g. `"cs2.exe"`).
    pub fn resolve_profile_for_exe(&self, exe_lower: &str) -> Option<(&str, &CrosshairProfile)> {
        self.profiles
            .get_key_value(exe_lower)
            .map(|(k, v)| (k.as_str(), v))
    }

    /// Returns the currently active profile, falling back to `default_profile_id`.
    pub fn active_profile(&self) -> &CrosshairProfile {
        self.profiles
            .get(&self.active_profile_id)
            .or_else(|| self.profiles.get(&self.default_profile_id))
            .expect("AppConfig always preserves at least one profile")
    }

    /// Returns mutable access to the active profile.
    pub fn active_profile_mut(&mut self) -> &mut CrosshairProfile {
        let key = if self.profiles.contains_key(&self.active_profile_id) {
            self.active_profile_id.clone()
        } else {
            self.default_profile_id.clone()
        };
        self.profiles
            .get_mut(&key)
            .expect("AppConfig always preserves at least one profile")
    }

    /// Deterministic ordering of profile IDs for the HUD list.
    pub fn ordered_profile_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.profiles.keys().cloned().collect();
        ids.sort_by(|a, b| {
            let rank = |id: &str| match id {
                "cs2.exe" => 0,
                "valorant-win64-shipping.exe" => 1,
                "rustclient.exe" => 2,
                "default" => 3,
                _ => 4,
            };
            rank(a).cmp(&rank(b)).then_with(|| {
                let da = &self.profiles[a].display_name;
                let db = &self.profiles[b].display_name;
                da.cmp(db).then_with(|| a.cmp(b))
            })
        });
        ids
    }

    /// Adds or selects a profile bound to `exe_name`, inheriting visual settings from the active profile.
    pub fn upsert_game_profile(&mut self, exe_name: &str, display_name: &str) -> Option<String> {
        let cleaned_exe = exe_name.trim();
        if cleaned_exe.is_empty() {
            return None;
        }
        let exe_key = cleaned_exe.to_ascii_lowercase();
        if self.profiles.contains_key(&exe_key) {
            self.active_profile_id = exe_key.clone();
            return Some(exe_key);
        }

        let clean_display = display_name.trim();
        let label = if clean_display.is_empty() {
            cleaned_exe
                .strip_suffix(".exe")
                .or_else(|| cleaned_exe.strip_suffix(".EXE"))
                .unwrap_or(cleaned_exe)
                .to_ascii_uppercase()
        } else {
            clean_display.to_ascii_uppercase()
        };

        let mut profile = self.active_profile().clone();
        profile.display_name = label;
        profile.executable = cleaned_exe.to_string();
        self.profiles.insert(exe_key.clone(), profile);
        self.active_profile_id = exe_key.clone();
        Some(exe_key)
    }

    /// Pins a favorite crosshair design so it can be previewed, copied, or applied to any game in 1 click.
    pub fn add_favorite(
        &mut self,
        raw_name: &str,
        code: String,
        mut profile: CrosshairProfile,
    ) -> String {
        profile.clamp_fields();
        profile.executable.clear();
        let mut next_num = self.favorites.len() + 1;
        let id = loop {
            let cand = format!("fav-{next_num}");
            if !self.favorites.iter().any(|f| f.id == cand) {
                break cand;
            }
            next_num += 1;
        };
        let clean_name = raw_name.trim();
        let name = if clean_name.is_empty() {
            format!("{} #{}", profile.shape.label(), self.favorites.len() + 1)
        } else {
            clean_name.to_ascii_uppercase()
        };
        self.favorites.insert(
            0,
            FavoriteCrosshair {
                id: id.clone(),
                name,
                code,
                profile,
            },
        );
        id
    }

    /// Removes a pinned favorite crosshair by ID.
    pub fn remove_favorite(&mut self, fav_id: &str) -> bool {
        let before = self.favorites.len();
        self.favorites.retain(|f| f.id != fav_id);
        self.favorites.len() != before
    }

    /// Applies a pinned favorite's visual geometry/colors onto the active game profile
    /// while preserving the game's binding, ADS toggle, monitor, and enabled switch.
    pub fn apply_favorite_to_active(&mut self, fav_id: &str) -> bool {
        let Some(src) = self.favorites.iter().find(|f| f.id == fav_id).map(|f| f.profile.clone()) else {
            return false;
        };
        let dst = self.active_profile_mut();
        dst.shape = src.shape;
        dst.length = src.length;
        dst.link_lengths = src.link_lengths;
        dst.length_v = src.length_v;
        dst.thickness = src.thickness;
        dst.gap = src.gap;
        dst.rotation = src.rotation;
        dst.center_dot = src.center_dot;
        dst.dot_size = src.dot_size;
        dst.dot_opacity = src.dot_opacity;
        dst.dot_round = src.dot_round;
        dst.outline = src.outline;
        dst.outline_opacity = src.outline_opacity;
        dst.outline_color = src.outline_color;
        dst.outer_ring = src.outer_ring;
        dst.ring_radius = src.ring_radius;
        dst.ring_thickness = src.ring_thickness;
        dst.color = src.color;
        dst.opacity = src.opacity;
        dst.scale_x = src.scale_x;
        dst.scale_y = src.scale_y;
        dst.offset_x = src.offset_x;
        dst.offset_y = src.offset_y;
        dst.png_path = src.png_path;
        dst.png_scale = src.png_scale;
        dst.clamp_fields();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_resolves_starter_games_in_o1() {
        let cfg = AppConfig::default();
        assert_eq!(
            cfg.resolve_profile_for_exe("cs2.exe").map(|(k, _)| k),
            Some("cs2.exe")
        );
        assert_eq!(
            cfg.resolve_profile_for_exe("valorant-win64-shipping.exe")
                .map(|(_, p)| p.display_name.as_str()),
            Some("VALORANT")
        );
        assert!(cfg.resolve_profile_for_exe("notepad.exe").is_none());
    }

    #[test]
    fn json_roundtrip_preserves_and_clamps_profiles() {
        let dir = std::env::temp_dir().join("zero_crosshair_test_profiles_v2");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("profiles.json");
        let _ = fs::remove_file(&path);

        let mut cfg = AppConfig::default();
        cfg.ocultar_en_escritorio = true;
        cfg.auto_detect_games = false;
        cfg.overlay_backend = OverlayBackendKind::GameBar;
        cfg.fps.enabled = true;
        cfg.fps.size = 99;
        cfg.fps.opacity = 5;
        cfg.fps.bg_enabled = false;
        cfg.fps.bg_opacity = 180;
        cfg.fps.position = FpsPosition::BottomCenter;
        cfg.upsert_game_profile("ApexLegends.exe", "Apex");
        cfg.active_profile_mut().apply_preset("holo");
        cfg.active_profile_mut().scale_x = 240;
        cfg.active_profile_mut().scale_y = 45;
        cfg.upsert_game_profile("ClampTest.exe", "ClampTest");
        cfg.active_profile_mut().scale_x = 10;
        cfg.active_profile_mut().scale_y = 500;
        cfg.save_to_path(&path).expect("save succeeds");

        let loaded = AppConfig::load_from_path(&path);
        assert!(loaded.ocultar_en_escritorio);
        assert!(!loaded.auto_detect_games);
        assert_eq!(loaded.overlay_backend, OverlayBackendKind::GameBar);
        assert!(loaded.fps.enabled);
        assert_eq!(loaded.fps.size, 36);
        assert_eq!(loaded.fps.opacity, 10);
        assert!(!loaded.fps.bg_enabled);
        assert_eq!(loaded.fps.bg_opacity, 100);
        assert_eq!(loaded.fps.position, FpsPosition::BottomCenter);

        let mut fav_cfg = loaded.clone();
        let mut fav_prof = CrosshairProfile::default();
        fav_prof.color = [0xFF, 0x00, 0xFF];
        fav_prof.length = 14;
        let fav_id = fav_cfg.add_favorite("MI FAV", "XH3-TEST".to_string(), fav_prof);
        assert_eq!(fav_cfg.favorites.len(), 1);
        fav_cfg.active_profile_id = "cs2.exe".to_string();
        fav_cfg.active_profile_mut().enabled = false;
        assert!(fav_cfg.apply_favorite_to_active(&fav_id));
        assert_eq!(fav_cfg.active_profile().executable, "cs2.exe");
        assert!(!fav_cfg.active_profile().enabled);
        assert_eq!(fav_cfg.active_profile().color, [0xFF, 0x00, 0xFF]);
        assert!(fav_cfg.remove_favorite(&fav_id));
        assert!(fav_cfg.favorites.is_empty());
        let apex = loaded.resolve_profile_for_exe("apexlegends.exe").unwrap().1;
        assert!(apex.outer_ring);
        assert!(apex.dot_round);
        assert_eq!(apex.scale_x, 240);
        assert_eq!(apex.scale_y, 45);
        let clamped = loaded.resolve_profile_for_exe("clamptest.exe").unwrap().1;
        assert_eq!(clamped.scale_x, 25);
        assert_eq!(clamped.scale_y, 300);

        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(&dir);
    }

    #[test]
    fn legacy_v1_profiles_json_deserializes_with_safe_defaults() {
        let legacy_json = r#"{
            "version": 1,
            "ocultar_en_escritorio": true,
            "default_profile_id": "default",
            "active_profile_id": "rob run.exe",
            "profiles": {
                "default": {
                    "display_name": "DEFAULT",
                    "executable": "",
                    "shape": "Cross",
                    "length": 12,
                    "thickness": 2,
                    "gap": 4,
                    "center_dot": true,
                    "outline": 1,
                    "color": [43, 255, 136],
                    "opacity": 100,
                    "offset_x": 0,
                    "offset_y": 0,
                    "png_path": null,
                    "ocultar_al_apuntar": false,
                    "monitor_index": 0
                },
                "rob run.exe": {
                    "display_name": "ROB RUN",
                    "executable": "ROB RUN.exe",
                    "shape": "Cross",
                    "length": 5,
                    "thickness": 2,
                    "gap": 3,
                    "center_dot": false,
                    "outline": 0,
                    "color": [43, 255, 136],
                    "opacity": 100,
                    "offset_x": 0,
                    "offset_y": 0,
                    "png_path": null,
                    "ocultar_al_apuntar": true,
                    "monitor_index": 0
                }
            }
        }"#;

        let mut parsed: AppConfig = serde_json::from_str(legacy_json).expect("legacy JSON parses");
        parsed.normalize();
        assert_eq!(parsed.overlay_backend, OverlayBackendKind::Auto);
        assert!(parsed.auto_detect_games);
        assert!(!parsed.fps.enabled);
        assert_eq!(parsed.fps.position, FpsPosition::TopLeft);
        let rob = parsed.resolve_profile_for_exe("rob run.exe").unwrap().1;
        assert!(rob.link_lengths);
        assert_eq!(rob.length_v, 5);
        assert_eq!(rob.png_scale, 100);
        assert_eq!(rob.scale_x, 100);
        assert_eq!(rob.scale_y, 100);
        assert_eq!(rob.outline_opacity, 100);
        assert_eq!(rob.dot_opacity, 100);
    }
}
