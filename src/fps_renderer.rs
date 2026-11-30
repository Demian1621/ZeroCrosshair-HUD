//! Zero-dependency tactical bitmap renderer for the real-time ETW FPS counter HUD.
//! Produces premultiplied 32-bit BGRA surfaces (`B, G, R <= A`) so Layer 1 never loads
//! DirectWrite/FreeType/Slint and updates only when the integer FPS value changes.

use crate::backend::BgraSurface;
use crate::monitor::MonitorRect;
use crate::profiles::{FpsConfig, FpsLabelPosition, FpsPosition};
use image::imageops::FilterType;
use image::RgbaImage;

/// Crisp 5x7 monospaced tactical HUD glyphs.
fn glyph_rows(ch: char) -> [u8; 7] {
    match ch {
        '0' => [
            0b01110,
            0b10001,
            0b10011,
            0b10101,
            0b11001,
            0b10001,
            0b01110,
        ],
        '1' => [
            0b00100,
            0b01100,
            0b00100,
            0b00100,
            0b00100,
            0b00100,
            0b01110,
        ],
        '2' => [
            0b01110,
            0b10001,
            0b00001,
            0b00110,
            0b01000,
            0b10000,
            0b11111,
        ],
        '3' => [
            0b01110,
            0b10001,
            0b00001,
            0b00110,
            0b00001,
            0b10001,
            0b01110,
        ],
        '4' => [
            0b00010,
            0b00110,
            0b01010,
            0b10010,
            0b11111,
            0b00010,
            0b00010,
        ],
        '5' => [
            0b11111,
            0b10000,
            0b11110,
            0b00001,
            0b00001,
            0b10001,
            0b01110,
        ],
        '6' => [
            0b00110,
            0b01000,
            0b10000,
            0b11110,
            0b10001,
            0b10001,
            0b01110,
        ],
        '7' => [
            0b11111,
            0b00001,
            0b00010,
            0b00100,
            0b01000,
            0b01000,
            0b01000,
        ],
        '8' => [
            0b01110,
            0b10001,
            0b10001,
            0b01110,
            0b10001,
            0b10001,
            0b01110,
        ],
        '9' => [
            0b01110,
            0b10001,
            0b10001,
            0b01111,
            0b00001,
            0b00010,
            0b01100,
        ],
        'F' => [
            0b11111,
            0b10000,
            0b10000,
            0b11110,
            0b10000,
            0b10000,
            0b10000,
        ],
        'P' => [
            0b11110,
            0b10001,
            0b10001,
            0b11110,
            0b10000,
            0b10000,
            0b10000,
        ],
        'S' => [
            0b01111,
            0b10000,
            0b10000,
            0b01110,
            0b00001,
            0b00001,
            0b11110,
        ],
        '-' => [
            0b00000,
            0b00000,
            0b00000,
            0b11111,
            0b00000,
            0b00000,
            0b00000,
        ],
        _ => [0; 7],
    }
}

fn premul_blend_pixel(dst: &mut [u8], rgb: [u8; 3], alpha: u8) {
    if alpha == 0 {
        return;
    }
    let sa = alpha as u32;
    let sr = (rgb[0] as u32 * sa + 127) / 255;
    let sg = (rgb[1] as u32 * sa + 127) / 255;
    let sb = (rgb[2] as u32 * sa + 127) / 255;

    if alpha == 255 || dst[3] == 0 {
        dst[0] = sb as u8;
        dst[1] = sg as u8;
        dst[2] = sr as u8;
        dst[3] = alpha;
        return;
    }

    let inv_sa = 255 - sa;
    let out_b = sb + (dst[0] as u32 * inv_sa + 127) / 255;
    let out_g = sg + (dst[1] as u32 * inv_sa + 127) / 255;
    let out_r = sr + (dst[2] as u32 * inv_sa + 127) / 255;
    let out_a = sa + (dst[3] as u32 * inv_sa + 127) / 255;

    let a_clamped = out_a.min(255) as u8;
    dst[0] = (out_b.min(out_a).min(255)) as u8;
    dst[1] = (out_g.min(out_a).min(255)) as u8;
    dst[2] = (out_r.min(out_a).min(255)) as u8;
    dst[3] = a_clamped;
}

/// Formats the numeric FPS reading cleanly (`"240"` or `"--"`).
pub fn format_fps_number(fps: Option<u32>) -> String {
    match fps {
        Some(v) => format!("{}", v.min(9999)),
        None => "--".to_string(),
    }
}

/// Rasterizes a single line of text at exact pixel height `target_h` (`5..=36 px`) smoothly
/// with zero jumps between consecutive sizes. Uses exact integer 5x7 pixels on exact multiples
/// of 7 (`7, 14, 21, 28, 35`) and smooth high-res area-filtered resampling for every other size.
fn rasterize_text_line(text: &str, target_h: u32) -> (u32, u32, Vec<u8>) {
    let target_h = target_h.clamp(5, 36);
    let char_count = text.chars().count().max(1) as u32;

    if target_h.is_multiple_of(7) {
        let scale = (target_h / 7).clamp(1, 5);
        let gw = 5 * scale;
        let gh = 7 * scale;
        let adv = gw + scale;
        let mw = (char_count * adv - scale).max(gw);
        let mut mask = vec![0u8; (mw * gh) as usize];
        for (ci, ch) in text.chars().enumerate() {
            let rows = glyph_rows(ch);
            let gx = (ci as u32) * adv;
            for (ry, &bits) in rows.iter().enumerate() {
                for rx in 0..5u32 {
                    if (bits & (1 << (4 - rx))) == 0 {
                        continue;
                    }
                    let px0 = gx + rx * scale;
                    let py0 = (ry as u32) * scale;
                    for dy in 0..scale {
                        for dx in 0..scale {
                            mask[((py0 + dy) * mw + px0 + dx) as usize] = 255;
                        }
                    }
                }
            }
        }
        return (mw, gh, mask);
    }

    // High-resolution 8x master (56px tall) downsampled smoothly to exact `target_h` px.
    let hi_scale = 8u32;
    let gw = 5 * hi_scale;
    let gh = 7 * hi_scale;
    let adv = gw + hi_scale;
    let hi_w = (char_count * adv - hi_scale).max(gw);
    let mut hi_img = RgbaImage::new(hi_w, gh);
    for (ci, ch) in text.chars().enumerate() {
        let rows = glyph_rows(ch);
        let gx = (ci as u32) * adv;
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits & (1 << (4 - rx))) == 0 {
                    continue;
                }
                let px0 = gx + rx * hi_scale;
                let py0 = (ry as u32) * hi_scale;
                for dy in 0..hi_scale {
                    for dx in 0..hi_scale {
                        hi_img.put_pixel(px0 + dx, py0 + dy, image::Rgba([255, 255, 255, 255]));
                    }
                }
            }
        }
    }

    let target_w = ((hi_w as f32 * (target_h as f32 / gh as f32)).round() as u32).clamp(6, 480);
    let resized = image::imageops::resize(&hi_img, target_w, target_h, FilterType::Triangle);
    // Slight contrast lift at very small heights (<12px) keeps thin 1px strokes crisp & legible.
    let boost = if target_h < 12 { 1.28f32 } else { 1.08f32 };
    let mask: Vec<u8> = resized
        .pixels()
        .map(|p| ((p.0[3] as f32 * boost).round().clamp(0.0, 255.0)) as u8)
        .collect();
    (target_w, target_h, mask)
}

/// Renders the FPS HUD label into a premultiplied BGRA surface matching `cfg`.
/// Supports smooth fluid scaling (`6..=36px`), optional `"FPS"` label toggle, and 4 label placements.
pub fn render_fps_surface(fps: Option<u32>, cfg: &FpsConfig) -> BgraSurface {
    let num_text = format_fps_number(fps);
    let size = cfg.size.clamp(6, 36) as u32;

    // 1. Build unified foreground text mask according to `show_label` and `label_position`.
    let (mask_w, mask_h, text_mask): (u32, u32, Vec<u8>) = if !cfg.show_label {
        rasterize_text_line(&num_text, size)
    } else {
        match cfg.label_position {
            FpsLabelPosition::Right => rasterize_text_line(&format!("{num_text} FPS"), size),
            FpsLabelPosition::Left => rasterize_text_line(&format!("FPS {num_text}"), size),
            FpsLabelPosition::Top | FpsLabelPosition::Bottom => {
                let lbl_h = ((size as f32 * 0.65).round() as u32).clamp(5, size);
                let (nw, nh, nmask) = rasterize_text_line(&num_text, size);
                let (lw, lh, lmask) = rasterize_text_line("FPS", lbl_h);
                let line_gap = (size / 5).clamp(2, 6);
                let total_w = nw.max(lw);
                let total_h = nh + line_gap + lh;
                let mut combined = vec![0u8; (total_w * total_h) as usize];

                let blit = |dst: &mut [u8], src: &[u8], sw: u32, sh: u32, ox: u32, oy: u32| {
                    for y in 0..sh {
                        for x in 0..sw {
                            let v = src[(y * sw + x) as usize];
                            if v > 0 {
                                dst[((oy + y) * total_w + (ox + x)) as usize] = v;
                            }
                        }
                    }
                };

                if cfg.label_position == FpsLabelPosition::Top {
                    blit(&mut combined, &lmask, lw, lh, (total_w - lw) / 2, 0);
                    blit(
                        &mut combined,
                        &nmask,
                        nw,
                        nh,
                        (total_w - nw) / 2,
                        lh + line_gap,
                    );
                } else {
                    blit(&mut combined, &nmask, nw, nh, (total_w - nw) / 2, 0);
                    blit(
                        &mut combined,
                        &lmask,
                        lw,
                        lh,
                        (total_w - lw) / 2,
                        nh + line_gap,
                    );
                }
                (total_w, total_h, combined)
            }
        }
    };

    let pad_x = ((size as f32 * 0.35).round() as u32).clamp(2, 12);
    let pad_y = ((size as f32 * 0.22).round() as u32).clamp(1, 8);
    let width = (mask_w + pad_x * 2).clamp(14, 512);
    let height = (mask_h + pad_y * 2).clamp(8, 128);

    let mut surf = BgraSurface::new(width, height);

    // Optional tinted tactical box background with configurable transparency.
    if cfg.bg_enabled && cfg.bg_opacity > 0 {
        let bg_alpha = ((cfg.bg_opacity.min(100) as u32 * 255 + 50) / 100) as u8;
        let border_alpha = ((bg_alpha as u32 * 3) / 2).min(255) as u8;
        let border_rgb = [
            cfg.bg_color[0].saturating_add(36),
            cfg.bg_color[1].saturating_add(40),
            cfg.bg_color[2].saturating_add(44),
        ];

        for y in 0..height {
            for x in 0..width {
                let is_border = x == 0 || y == 0 || x + 1 == width || y + 1 == height;
                let idx = ((y * width + x) * 4) as usize;
                if is_border {
                    premul_blend_pixel(&mut surf.pixels[idx..idx + 4], border_rgb, border_alpha);
                } else {
                    premul_blend_pixel(&mut surf.pixels[idx..idx + 4], cfg.bg_color, bg_alpha);
                }
            }
        }
    }

    let text_alpha_base = (cfg.opacity.clamp(10, 100) as u32 * 255 + 50) / 100;
    let shadow_alpha_base = (text_alpha_base * 75) / 100;

    // Pass 1: crisp dark shadow when background is transparent/low opacity.
    let draw_shadow = !cfg.bg_enabled || cfg.bg_opacity < 50;
    if draw_shadow {
        let shadow_off = (size / 14).max(1);
        for my in 0..mask_h {
            let py = pad_y + my + shadow_off;
            if py >= height {
                continue;
            }
            for mx in 0..mask_w {
                let m = text_mask[(my * mask_w + mx) as usize] as u32;
                if m == 0 {
                    continue;
                }
                let px = pad_x + mx + shadow_off;
                if px >= width {
                    continue;
                }
                let a = ((m * shadow_alpha_base + 127) / 255) as u8;
                let idx = ((py * width + px) * 4) as usize;
                premul_blend_pixel(&mut surf.pixels[idx..idx + 4], [0, 0, 0], a);
            }
        }
    }

    // Pass 2: crisp foreground digits & label.
    for my in 0..mask_h {
        let py = pad_y + my;
        if py >= height {
            continue;
        }
        for mx in 0..mask_w {
            let m = text_mask[(my * mask_w + mx) as usize] as u32;
            if m == 0 {
                continue;
            }
            let px = pad_x + mx;
            if px >= width {
                continue;
            }
            let a = ((m * text_alpha_base + 127) / 255) as u8;
            let idx = ((py * width + px) * 4) as usize;
            premul_blend_pixel(&mut surf.pixels[idx..idx + 4], cfg.color, a);
        }
    }

    surf
}

/// Computes the physical top-left `(x, y)` coordinates on `monitor` for the FPS HUD box
/// across all 6 supported anchor positions (4 corners + top/bottom center).
pub fn compute_fps_origin(
    monitor: &MonitorRect,
    win_w: i32,
    win_h: i32,
    position: FpsPosition,
) -> (i32, i32) {
    const MARGIN: i32 = 14;
    let x = match position {
        FpsPosition::TopLeft | FpsPosition::BottomLeft => monitor.left + MARGIN,
        FpsPosition::TopCenter | FpsPosition::BottomCenter => {
            monitor.left + (monitor.width() - win_w) / 2
        }
        FpsPosition::TopRight | FpsPosition::BottomRight => monitor.right - win_w - MARGIN,
    };
    let y = match position {
        FpsPosition::TopLeft | FpsPosition::TopCenter | FpsPosition::TopRight => {
            monitor.top + MARGIN
        }
        FpsPosition::BottomLeft | FpsPosition::BottomCenter | FpsPosition::BottomRight => {
            monitor.bottom - win_h - MARGIN
        }
    };
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon_1080p() -> MonitorRect {
        MonitorRect {
            index: 0,
            device_name: "\\\\.\\DISPLAY1".to_string(),
            is_primary: true,
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    }

    #[test]
    fn renders_premultiplied_bgra_for_transparent_and_solid_bg() {
        let mut cfg = FpsConfig::default();
        cfg.enabled = true;
        cfg.bg_enabled = false;
        let s_trans = render_fps_surface(Some(240), &cfg);
        assert!(s_trans.width >= 32 && s_trans.height >= 16);
        assert_eq!(s_trans.pixels[3], 0, "corner pixel must stay transparent");
        for px in s_trans.pixels.chunks_exact(4) {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }

        cfg.bg_enabled = true;
        cfg.bg_opacity = 65;
        cfg.size = 28;
        let s_bg = render_fps_surface(Some(144), &cfg);
        assert!(s_bg.pixels[3] > 0, "corner pixel must be tinted with background");
        for px in s_bg.pixels.chunks_exact(4) {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }
    }

    #[test]
    fn anchors_all_six_monitor_positions_correctly() {
        let m = mon_1080p();
        assert_eq!(compute_fps_origin(&m, 120, 32, FpsPosition::TopLeft), (14, 14));
        assert_eq!(compute_fps_origin(&m, 120, 32, FpsPosition::TopCenter), (900, 14));
        assert_eq!(compute_fps_origin(&m, 120, 32, FpsPosition::TopRight), (1786, 14));
        assert_eq!(compute_fps_origin(&m, 120, 32, FpsPosition::BottomLeft), (14, 1034));
        assert_eq!(compute_fps_origin(&m, 120, 32, FpsPosition::BottomCenter), (900, 1034));
        assert_eq!(compute_fps_origin(&m, 120, 32, FpsPosition::BottomRight), (1786, 1034));
    }

    #[test]
    fn supports_ultra_micro_and_smooth_fps_sizes() {
        let mut cfg = FpsConfig::default();
        cfg.enabled = true;
        let mut prev_h = 0u32;
        for sz in 6u16..=15 {
            cfg.size = sz;
            let s = render_fps_surface(Some(240), &cfg);
            assert!(
                s.height > prev_h,
                "size={sz} should grow fluidly without plateaus ({} <= {prev_h})",
                s.height
            );
            prev_h = s.height;
            for px in s.pixels.chunks_exact(4) {
                assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
            }
        }

        // Optional "FPS" text toggle and 4 label placements
        cfg.size = 16;
        cfg.show_label = false;
        let s_num = render_fps_surface(Some(240), &cfg);
        cfg.show_label = true;
        cfg.label_position = FpsLabelPosition::Right;
        let s_right = render_fps_surface(Some(240), &cfg);
        cfg.label_position = FpsLabelPosition::Left;
        let s_left = render_fps_surface(Some(240), &cfg);
        cfg.label_position = FpsLabelPosition::Top;
        let s_top = render_fps_surface(Some(240), &cfg);
        cfg.label_position = FpsLabelPosition::Bottom;
        let s_bottom = render_fps_surface(Some(240), &cfg);
        assert!(s_num.width < s_right.width);
        assert_eq!(s_left.width, s_right.width);
        assert!(s_top.height > s_right.height);
        assert_eq!(s_top.height, s_bottom.height);
    }
}
