//! 32-bit premultiplied BGRA crosshair rasterizer (8 shapes, H/V lengths, rotation,
//! independent center dot, customizable outline, combinable outer ring, and scaled PNG)
//! plus optical viewport preview.

use crate::backend::BgraSurface;
use crate::profiles::{CrosshairProfile, CrosshairShape};
use image::imageops::FilterType;
use std::path::Path;

const MIN_OVERLAY_BOX: i32 = 64;
const MAX_VECTOR_BOX: i32 = 256;
const MAX_PNG_BOX: u32 = 512;

/// Renders a crosshair profile into a premultiplied BGRA surface along with an optional
/// non-fatal warning message (for example if a configured PNG file could not be loaded).
pub fn render_profile_bgra_checked(profile: &CrosshairProfile) -> (BgraSurface, Option<String>) {
    if profile.shape == CrosshairShape::Png {
        return render_png_profile(profile);
    }
    (render_vector_profile(profile), None)
}

/// Renders a crosshair profile into a premultiplied BGRA surface.
pub fn render_profile_bgra(profile: &CrosshairProfile) -> BgraSurface {
    render_profile_bgra_checked(profile).0
}

fn render_png_profile(profile: &CrosshairProfile) -> (BgraSurface, Option<String>) {
    let Some(raw_path) = profile
        .png_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        let fallback = CrosshairProfile {
            shape: CrosshairShape::Dot,
            dot_size: 4,
            outline: 1,
            color: [0xFF, 0x4D, 0x4D],
            opacity: profile.opacity,
            ..Default::default()
        };
        return (
            render_vector_profile(&fallback),
            Some("Sin archivo PNG seleccionado".to_string()),
        );
    };

    let path = Path::new(raw_path);
    match image::open(path) {
        Ok(dyn_img) => {
            let mut rgba = dyn_img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let base_scale = profile.png_scale.clamp(25, 200) as f32 / 100.0;
            let sx = base_scale * (profile.scale_x.clamp(25, 300) as f32 / 100.0);
            let sy = base_scale * (profile.scale_y.clamp(25, 300) as f32 / 100.0);
            let target_w = ((w as f32 * sx).round() as u32).clamp(2, MAX_PNG_BOX);
            let target_h = ((h as f32 * sy).round() as u32).clamp(2, MAX_PNG_BOX);

            if target_w != w || target_h != h {
                rgba = image::imageops::resize(&rgba, target_w, target_h, FilterType::Lanczos3);
            }

            let (rw, rh) = rgba.dimensions();
            let rw = rw.max(2);
            let rh = rh.max(2);
            let mut surface = BgraSurface::new(rw, rh);
            let opacity_scale = profile.opacity.min(100) as f32 / 100.0;

            for (i, px) in rgba.pixels().enumerate() {
                let [r, g, b, a] = px.0;
                let effective_a = ((a as f32) * opacity_scale).round().clamp(0.0, 255.0) as u8;
                let a_norm = effective_a as f32 / 255.0;
                let pm_b = ((b as f32) * a_norm).round().min(effective_a as f32) as u8;
                let pm_g = ((g as f32) * a_norm).round().min(effective_a as f32) as u8;
                let pm_r = ((r as f32) * a_norm).round().min(effective_a as f32) as u8;

                let idx = i * 4;
                surface.pixels[idx] = pm_b;
                surface.pixels[idx + 1] = pm_g;
                surface.pixels[idx + 2] = pm_r;
                surface.pixels[idx + 3] = effective_a;
            }
            (surface, None)
        }
        Err(err) => {
            let fallback = CrosshairProfile {
                shape: CrosshairShape::Dot,
                dot_size: 4,
                outline: 1,
                color: [0xFF, 0x4D, 0x4D],
                opacity: profile.opacity,
                ..Default::default()
            };
            (
                render_vector_profile(&fallback),
                Some(format!("Error PNG: {err}")),
            )
        }
    }
}

/// Analytical box-filter anti-aliased rectangle coverage (`[x0, x1] × [y0, y1]`).
/// When coordinates are exact integers (e.g. `scale_x == 100 && scale_y == 100`), produces
/// exact crisp 0/255 pixels identical to integer `fill_rect`, while fractional scales glide
/// smoothly sub-pixel by sub-pixel with zero dead zones or sudden jumps.
fn rasterize_rect_aa(
    mask: &mut [u8],
    box_w: i32,
    box_h: i32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
) {
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let min_x = x0.floor().max(0.0) as i32;
    let max_x = (x1.ceil() as i32).min(box_w);
    let min_y = y0.floor().max(0.0) as i32;
    let max_y = (y1.ceil() as i32).min(box_h);
    let stride = box_w as usize;

    for y in min_y..max_y {
        let fy = y as f32;
        let cov_y = ((fy + 1.0).min(y1) - fy.max(y0)).clamp(0.0, 1.0);
        if cov_y <= 0.0 {
            continue;
        }
        let row = (y as usize) * stride;
        for x in min_x..max_x {
            let fx = x as f32;
            let cov_x = ((fx + 1.0).min(x1) - fx.max(x0)).clamp(0.0, 1.0);
            let cov = cov_x * cov_y;
            if cov > 0.0 {
                let a = (cov * 255.0).round() as u8;
                let idx = row + (x as usize);
                if a > mask[idx] {
                    mask[idx] = a;
                }
            }
        }
    }
}

/// Rasterizes an oriented segment defined in unscaled rotated local space `(rax, ray) -> (rbx, rby)`
/// and stretched anisotropically by `(sx, sy)` around `(cx_f, cy_f)` with exact screen-space AA.
#[allow(clippy::too_many_arguments)]
fn rasterize_segment_scaled(
    mask: &mut [u8],
    box_w: i32,
    box_h: i32,
    cx_f: f32,
    cy_f: f32,
    rax: f32,
    ray: f32,
    rbx: f32,
    rby: f32,
    half_t: f32,
    sx: f32,
    sy: f32,
) {
    let vx = rbx - rax;
    let vy = rby - ray;
    let len = (vx * vx + vy * vy).sqrt().max(1e-5);
    let dx = vx / len;
    let dy = vy / len;
    let mcx = (rax + rbx) * 0.5;
    let mcy = (ray + rby) * 0.5;
    let t_scale = (dx * sx).hypot(dy * sy).max(1e-4);
    let n_scale = (-dy * sx).hypot(dx * sy).max(1e-4);

    let sax = cx_f + rax * sx;
    let say = cy_f + ray * sy;
    let sbx = cx_f + rbx * sx;
    let sby = cy_f + rby * sy;

    let pad_x = half_t * sx + 2.0;
    let pad_y = half_t * sy + 2.0;
    let min_x = (sax.min(sbx) - pad_x).floor().max(0.0) as i32;
    let max_x = (sax.max(sbx) + pad_x).ceil().min((box_w - 1) as f32) as i32;
    let min_y = (say.min(sby) - pad_y).floor().max(0.0) as i32;
    let max_y = (say.max(sby) + pad_y).ceil().min((box_h - 1) as f32) as i32;
    let stride = box_w as usize;

    for y in min_y..=max_y {
        let uy = ((y as f32 + 0.5) - cy_f) / sy;
        let ry = uy - mcy;
        let row = (y as usize) * stride;
        for x in min_x..=max_x {
            let ux = ((x as f32 + 0.5) - cx_f) / sx;
            let rx = ux - mcx;
            let lx = ((rx * dx + ry * dy).abs() - len * 0.5) * t_scale;
            let ly = ((-rx * dy + ry * dx).abs() - half_t) * n_scale;
            let ox = lx.max(0.0);
            let oy = ly.max(0.0);
            let d = (ox * ox + oy * oy).sqrt() + lx.max(ly).min(0.0);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                let a = (cov * 255.0).round() as u8;
                let idx = row + (x as usize);
                if a > mask[idx] {
                    mask[idx] = a;
                }
            }
        }
    }
}

/// Signed approximate Euclidean distance from `(dx, dy)` to an ellipse with semi-axes `(rx, ry)`.
/// Negative inside, positive outside; reduces to exact `sqrt(dx^2 + dy^2) - r` when `rx == ry`.
#[inline]
fn ellipse_signed_distance(dx: f32, dy: f32, rx: f32, ry: f32) -> f32 {
    let rx = rx.max(0.5);
    let ry = ry.max(0.5);
    let nx = dx / rx;
    let ny = dy / ry;
    let k0 = (nx * nx + ny * ny).sqrt();
    if k0 < 1e-5 {
        return -rx.min(ry);
    }
    let gx = dx / (rx * rx);
    let gy = dy / (ry * ry);
    let k1 = (gx * gx + gy * gy).sqrt().max(1e-6);
    (k0 - 1.0) * (k0 / k1)
}

#[allow(clippy::too_many_arguments)]
fn rasterize_ellipse_ring(
    mask: &mut [u8],
    box_w: i32,
    box_h: i32,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    sx: f32,
    sy: f32,
    half_t: f32,
) {
    let rx = rx.max(1.0);
    let ry = ry.max(1.0);
    let stride = box_w as usize;
    let rx_outer = rx + half_t * sx + 1.5;
    let ry_outer = ry + half_t * sy + 1.5;
    let min_x = (cx - rx_outer).floor().max(0.0) as i32;
    let max_x = (cx + rx_outer).ceil().min((box_w - 1) as f32) as i32;
    let min_y = (cy - ry_outer).floor().max(0.0) as i32;
    let max_y = (cy + ry_outer).ceil().min((box_h - 1) as f32) as i32;

    for y in min_y..=max_y {
        let dy = (y as f32 + 0.5) - cy;
        let row = (y as usize) * stride;
        for x in min_x..=max_x {
            let dx = (x as f32 + 0.5) - cx;
            let ring_dist = ellipse_signed_distance(dx, dy, rx, ry).abs();
            let gx = dx / (rx * rx);
            let gy = dy / (ry * ry);
            let glen = (gx * gx + gy * gy).sqrt();
            let half_t_eff = if glen > 1e-6 {
                let nx = gx / glen;
                let ny = gy / glen;
                half_t * (nx * sx).hypot(ny * sy)
            } else {
                half_t * sx.max(sy)
            };
            let cov = (half_t_eff + 0.5 - ring_dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                let a = (cov * 255.0).round() as u8;
                let idx = row + (x as usize);
                if a > mask[idx] {
                    mask[idx] = a;
                }
            }
        }
    }
}

fn render_vector_profile(profile: &CrosshairProfile) -> BgraSurface {
    let mut p = profile.clone();
    p.clamp_fields();

    let length_h = p.length as i32;
    let length_v = p.effective_length_v() as i32;
    let max_arm = length_h.max(length_v);
    let thickness = p.thickness as i32;
    let gap = p.gap as i32;
    let outline = p.outline as i32;
    let dot_size = p.dot_size as i32;
    let sx = p.scale_x as f32 / 100.0;
    let sy = p.scale_y as f32 / 100.0;
    let half_t = thickness as f32 * 0.5;
    let half_tx = half_t * sx;
    let half_ty = half_t * sy;

    let (mut ex, mut ey) = match p.shape {
        CrosshairShape::Dot => (dot_size as f32 * 0.5 * sx, dot_size as f32 * 0.5 * sy),
        CrosshairShape::Circle => {
            let base_rx = (gap as f32 + length_h as f32 * 0.5).max(half_t + 1.5);
            let base_ry = (gap as f32 + length_v as f32 * 0.5).max(half_t + 1.5);
            (base_rx * sx + half_tx, base_ry * sy + half_ty)
        }
        CrosshairShape::Cross | CrosshairShape::TShape => {
            if p.rotation == 0 {
                (
                    (gap + length_h) as f32 * sx + half_tx,
                    (gap + length_v) as f32 * sy + half_ty,
                )
            } else {
                let r = (gap + max_arm) as f32;
                (r * sx + half_tx, r * sy + half_ty)
            }
        }
        CrosshairShape::XCross => {
            let r = (gap + max_arm) as f32;
            (r * sx + half_tx, r * sy + half_ty)
        }
        CrosshairShape::Chevron => {
            if p.rotation == 0 {
                let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
                (
                    (gap as f32 + (length_h as f32).max(3.0)) * inv_sqrt2 * sx + half_tx,
                    (gap as f32 + (length_v as f32).max(3.0)) * inv_sqrt2 * sy + half_ty,
                )
            } else {
                let r = gap as f32 + (max_arm as f32).max(3.0);
                (r * sx + half_tx, r * sy + half_ty)
            }
        }
        CrosshairShape::Brackets => {
            if p.rotation == 0 {
                (
                    (gap.max(4) as f32 + thickness as f32) * sx + half_tx,
                    length_v as f32 * sy + half_ty,
                )
            } else {
                let r = (gap.max(4) as f32 + half_t).hypot(length_v as f32);
                (r * sx + half_tx, r * sy + half_ty)
            }
        }
        CrosshairShape::Png => (32.0, 32.0),
    };

    if p.outer_ring {
        let ring_half_x = p.ring_thickness as f32 * 0.5 * sx + 1.0;
        let ring_half_y = p.ring_thickness as f32 * 0.5 * sy + 1.0;
        ex = ex.max(p.ring_radius as f32 * sx + ring_half_x);
        ey = ey.max(p.ring_radius as f32 * sy + ring_half_y);
    }
    if p.center_dot {
        ex = ex.max(dot_size as f32 * 0.5 * sx);
        ey = ey.max(dot_size as f32 * 0.5 * sy);
    }

    let margin = outline as f32 + 6.0;
    let mut box_w = ((ex + margin).ceil() as i32 * 2).clamp(MIN_OVERLAY_BOX, MAX_VECTOR_BOX);
    let mut box_h = ((ey + margin).ceil() as i32 * 2).clamp(MIN_OVERLAY_BOX, MAX_VECTOR_BOX);
    if box_w % 2 != 0 {
        box_w += 1;
    }
    if box_h % 2 != 0 {
        box_h += 1;
    }

    let stride = box_w as usize;
    let total_px = stride * (box_h as usize);
    let mut main_mask = vec![0u8; total_px];
    let mut dot_mask = vec![0u8; total_px];

    let cx = box_w / 2;
    let cy = box_h / 2;
    let cx_f = cx as f32;
    let cy_f = cy as f32;
    // Anchor aligns odd thicknesses to exact pixel centers at 100% scale and scales smoothly around them.
    let anchor_x = if thickness % 2 != 0 { cx_f + 0.5 } else { cx_f };
    let anchor_y = if thickness % 2 != 0 { cy_f + 0.5 } else { cy_f };

    let rot_rad = (p.rotation as f32).to_radians();
    let rotate_pt = |lx: f32, ly: f32, angle: f32| -> (f32, f32) {
        let (s, c) = angle.sin_cos();
        (lx * c - ly * s, lx * s + ly * c)
    };

    let lh_f = length_h as f32 * sx;
    let lv_f = length_v as f32 * sy;
    let gap_xf = gap as f32 * sx;
    let gap_yf = gap as f32 * sy;
    let tx_f = thickness as f32 * sx;
    let ty_f = thickness as f32 * sy;

    match p.shape {
        CrosshairShape::Cross => {
            if p.rotation == 0 {
                if gap == 0 {
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x - half_tx - lh_f,
                        anchor_y - half_ty,
                        anchor_x + half_tx + lh_f,
                        anchor_y + half_ty,
                    );
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x - half_tx,
                        anchor_y - half_ty - lv_f,
                        anchor_x + half_tx,
                        anchor_y + half_ty + lv_f,
                    );
                } else {
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x - half_tx - gap_xf - lh_f,
                        anchor_y - half_ty,
                        anchor_x - half_tx - gap_xf,
                        anchor_y + half_ty,
                    );
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x + half_tx + gap_xf,
                        anchor_y - half_ty,
                        anchor_x + half_tx + gap_xf + lh_f,
                        anchor_y + half_ty,
                    );
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x - half_tx,
                        anchor_y - half_ty - gap_yf - lv_f,
                        anchor_x + half_tx,
                        anchor_y - half_ty - gap_yf,
                    );
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x - half_tx,
                        anchor_y + half_ty + gap_yf,
                        anchor_x + half_tx,
                        anchor_y + half_ty + gap_yf + lv_f,
                    );
                }
            } else {
                let g = gap as f32;
                let lh = length_h as f32;
                let lv = length_v as f32;
                let arms = [
                    ((-g - lh, 0.0), (-g, 0.0)),
                    ((g, 0.0), (g + lh, 0.0)),
                    ((0.0, -g - lv), (0.0, -g)),
                    ((0.0, g), (0.0, g + lv)),
                ];
                for ((ax, ay), (bx, by)) in arms {
                    let (rax, ray) = rotate_pt(ax, ay, rot_rad);
                    let (rbx, rby) = rotate_pt(bx, by, rot_rad);
                    rasterize_segment_scaled(
                        &mut main_mask,
                        box_w,
                        box_h,
                        cx_f,
                        cy_f,
                        rax,
                        ray,
                        rbx,
                        rby,
                        half_t,
                        sx,
                        sy,
                    );
                }
            }
        }
        CrosshairShape::XCross => {
            let angle = std::f32::consts::FRAC_PI_4 + rot_rad;
            let g = gap as f32;
            let lh = length_h as f32;
            let lv = length_v as f32;
            let arms = [
                ((-g - lh, 0.0), (-g.max(0.5), 0.0)),
                ((g.max(0.5), 0.0), (g + lh, 0.0)),
                ((0.0, -g - lv), (0.0, -g.max(0.5))),
                ((0.0, g.max(0.5)), (0.0, g + lv)),
            ];
            for ((ax, ay), (bx, by)) in arms {
                let (rax, ray) = rotate_pt(ax, ay, angle);
                let (rbx, rby) = rotate_pt(bx, by, angle);
                rasterize_segment_scaled(
                    &mut main_mask,
                    box_w,
                    box_h,
                    cx_f,
                    cy_f,
                    rax,
                    ray,
                    rbx,
                    rby,
                    half_t,
                    sx,
                    sy,
                );
            }
        }
        CrosshairShape::TShape => {
            if p.rotation == 0 {
                if gap == 0 {
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x - half_tx - lh_f,
                        anchor_y - half_ty,
                        anchor_x + half_tx + lh_f,
                        anchor_y + half_ty,
                    );
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x - half_tx,
                        anchor_y - half_ty,
                        anchor_x + half_tx,
                        anchor_y + half_ty + lv_f,
                    );
                } else {
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x - half_tx - gap_xf - lh_f,
                        anchor_y - half_ty,
                        anchor_x - half_tx - gap_xf,
                        anchor_y + half_ty,
                    );
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x + half_tx + gap_xf,
                        anchor_y - half_ty,
                        anchor_x + half_tx + gap_xf + lh_f,
                        anchor_y + half_ty,
                    );
                    rasterize_rect_aa(
                        &mut main_mask,
                        box_w,
                        box_h,
                        anchor_x - half_tx,
                        anchor_y + half_ty + gap_yf,
                        anchor_x + half_tx,
                        anchor_y + half_ty + gap_yf + lv_f,
                    );
                }
            } else {
                let g = gap as f32;
                let lh = length_h as f32;
                let lv = length_v as f32;
                let arms = [
                    ((-g - lh, 0.0), (-g, 0.0)),
                    ((g, 0.0), (g + lh, 0.0)),
                    ((0.0, g), (0.0, g + lv)),
                ];
                for ((ax, ay), (bx, by)) in arms {
                    let (rax, ray) = rotate_pt(ax, ay, rot_rad);
                    let (rbx, rby) = rotate_pt(bx, by, rot_rad);
                    rasterize_segment_scaled(
                        &mut main_mask,
                        box_w,
                        box_h,
                        cx_f,
                        cy_f,
                        rax,
                        ray,
                        rbx,
                        rby,
                        half_t,
                        sx,
                        sy,
                    );
                }
            }
        }
        CrosshairShape::Chevron => {
            // Inverted-V tactical chevron (point of aim at apex when gap == 0)
            let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
            let g = gap as f32;
            let start = g * inv_sqrt2;
            let end_x = (g + (length_h as f32).max(3.0)) * inv_sqrt2;
            let end_y = (g + (length_v as f32).max(3.0)) * inv_sqrt2;
            let legs = [
                ((-start, start), (-end_x, end_y)),
                ((start, start), (end_x, end_y)),
            ];
            for ((ax, ay), (bx, by)) in legs {
                let (rax, ray) = rotate_pt(ax, ay, rot_rad);
                let (rbx, rby) = rotate_pt(bx, by, rot_rad);
                rasterize_segment_scaled(
                    &mut main_mask,
                    box_w,
                    box_h,
                    cx_f,
                    cy_f,
                    rax,
                    ray,
                    rbx,
                    rby,
                    half_t,
                    sx,
                    sy,
                );
            }
        }
        CrosshairShape::Circle => {
            let rx = (gap as f32 + length_h as f32 * 0.5).max(half_t + 1.5) * sx;
            let ry = (gap as f32 + length_v as f32 * 0.5).max(half_t + 1.5) * sy;
            rasterize_ellipse_ring(
                &mut main_mask,
                box_w,
                box_h,
                cx_f,
                cy_f,
                rx,
                ry,
                sx,
                sy,
                half_t,
            );
        }
        CrosshairShape::Brackets => {
            let bx_off_base = gap.max(4);
            if p.rotation == 0 {
                let bx_off = (bx_off_base as f32 * sx).max(2.0);
                let y_span = (length_v as f32 * sy).max(2.0);
                let max_serif = (bx_off - 1.0).max(1.5);
                let serif = ((length_h as f32 * 0.5) * sx).clamp(1.5_f32.min(max_serif), max_serif);

                let lx0 = anchor_x - half_tx - bx_off - tx_f;
                let lx1 = anchor_x - half_tx - bx_off;
                let rx0 = anchor_x + half_tx + bx_off;
                let rx1 = anchor_x + half_tx + bx_off + tx_f;
                let y0 = anchor_y - half_ty - y_span;
                let y1 = anchor_y + half_ty + y_span;
                // Left vertical & top/bottom inward serifs
                rasterize_rect_aa(&mut main_mask, box_w, box_h, lx0, y0, lx1, y1);
                rasterize_rect_aa(&mut main_mask, box_w, box_h, lx0, y0, lx1 + serif, y0 + ty_f);
                rasterize_rect_aa(&mut main_mask, box_w, box_h, lx0, y1 - ty_f, lx1 + serif, y1);
                // Right vertical & top/bottom inward serifs
                rasterize_rect_aa(&mut main_mask, box_w, box_h, rx0, y0, rx1, y1);
                rasterize_rect_aa(&mut main_mask, box_w, box_h, rx0 - serif, y0, rx1, y0 + ty_f);
                rasterize_rect_aa(&mut main_mask, box_w, box_h, rx0 - serif, y1 - ty_f, rx1, y1);
            } else {
                let x_dist = bx_off_base as f32 + half_t;
                let y_span = length_v as f32;
                let s_len = (length_h / 2).clamp(3, bx_off_base - 1) as f32;
                let segs = [
                    ((-x_dist, -y_span), (-x_dist, y_span)),
                    ((-x_dist, -y_span), (-x_dist + s_len, -y_span)),
                    ((-x_dist, y_span), (-x_dist + s_len, y_span)),
                    ((x_dist, -y_span), (x_dist, y_span)),
                    ((x_dist - s_len, -y_span), (x_dist, -y_span)),
                    ((x_dist - s_len, y_span), (x_dist, y_span)),
                ];
                for ((ax, ay), (bx, by)) in segs {
                    let (rax, ray) = rotate_pt(ax, ay, rot_rad);
                    let (rbx, rby) = rotate_pt(bx, by, rot_rad);
                    rasterize_segment_scaled(
                        &mut main_mask,
                        box_w,
                        box_h,
                        cx_f,
                        cy_f,
                        rax,
                        ray,
                        rbx,
                        rby,
                        half_t,
                        sx,
                        sy,
                    );
                }
            }
        }
        CrosshairShape::Dot | CrosshairShape::Png => {}
    }

    // Optional combinable outer holographic ring / ellipse
    if p.outer_ring {
        rasterize_ellipse_ring(
            &mut main_mask,
            box_w,
            box_h,
            cx_f,
            cy_f,
            p.ring_radius as f32 * sx,
            p.ring_radius as f32 * sy,
            sx,
            sy,
            p.ring_thickness as f32 * 0.5,
        );
    }

    // Independent center dot (primary shape when Dot, optional overlay dot on all other vector shapes)
    let draw_dot = (p.shape == CrosshairShape::Dot || p.center_dot) && p.dot_opacity > 0;
    if draw_dot {
        let dot_w = (dot_size as f32 * sx).max(0.5);
        let dot_h = (dot_size as f32 * sy).max(0.5);
        let dot_cx = if dot_size % 2 != 0 { cx_f + 0.5 } else { cx_f };
        let dot_cy = if dot_size % 2 != 0 { cy_f + 0.5 } else { cy_f };
        if p.dot_round && (dot_w >= 1.5 || dot_h >= 1.5) {
            let rx = dot_w * 0.5;
            let ry = dot_h * 0.5;
            let min_x = (dot_cx - rx - 1.5).floor().max(0.0) as i32;
            let max_x = (dot_cx + rx + 1.5).ceil().min((box_w - 1) as f32) as i32;
            let min_y = (dot_cy - ry - 1.5).floor().max(0.0) as i32;
            let max_y = (dot_cy + ry + 1.5).ceil().min((box_h - 1) as f32) as i32;
            for y in min_y..=max_y {
                let dy = (y as f32 + 0.5) - dot_cy;
                let row = (y as usize) * stride;
                for x in min_x..=max_x {
                    let dx = (x as f32 + 0.5) - dot_cx;
                    let sd = ellipse_signed_distance(dx, dy, rx, ry);
                    let cov = (0.5 - sd).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        dot_mask[row + (x as usize)] = (cov * 255.0).round() as u8;
                    }
                }
            }
        } else {
            rasterize_rect_aa(
                &mut dot_mask,
                box_w,
                box_h,
                dot_cx - dot_w * 0.5,
                dot_cy - dot_h * 0.5,
                dot_cx + dot_w * 0.5,
                dot_cy + dot_h * 0.5,
            );
        }
    }

    // Morphological outline behind the union of active masks
    let mut ol_mask = vec![0u8; total_px];
    if outline > 0 {
        let mut union_mask = vec![0u8; total_px];
        for i in 0..total_px {
            union_mask[i] = main_mask[i].max(dot_mask[i]);
        }

        let sharp_axis_only = p.rotation == 0
            && p.scale_x == 100
            && p.scale_y == 100
            && !p.outer_ring
            && !(draw_dot && p.dot_round)
            && matches!(
                p.shape,
                CrosshairShape::Cross
                    | CrosshairShape::TShape
                    | CrosshairShape::Brackets
                    | CrosshairShape::Dot
            );

        let r_sq = (outline as f32 + 0.35) * (outline as f32 + 0.35);

        for y in 0..box_h {
            let y_min = (y - outline).max(0);
            let y_max = (y + outline).min(box_h - 1);
            for x in 0..box_w {
                let x_min = (x - outline).max(0);
                let x_max = (x + outline).min(box_w - 1);
                let mut max_neighbor = 0u8;
                for ny in y_min..=y_max {
                    let dy = (ny - y) as f32;
                    let row = (ny as usize) * stride;
                    for nx in x_min..=x_max {
                        if !sharp_axis_only {
                            let dx = (nx - x) as f32;
                            if dx * dx + dy * dy > r_sq {
                                continue;
                            }
                        }
                        let v = union_mask[row + nx as usize];
                        if v > max_neighbor {
                            max_neighbor = v;
                            if v == 255 {
                                break;
                            }
                        }
                    }
                    if max_neighbor == 255 {
                        break;
                    }
                }
                ol_mask[(y as usize) * stride + (x as usize)] = max_neighbor;
            }
        }
    }

    let mut surface = BgraSurface::new(box_w as u32, box_h as u32);
    let main_op = p.opacity as f32 / 100.0;
    let dot_op = main_op * (p.dot_opacity as f32 / 100.0);
    let ol_op = main_op * (p.outline_opacity as f32 / 100.0);

    let [r_col, g_col, b_col] = p.color;
    let [r_ol, g_ol, b_ol] = p.outline_color;

    for i in 0..total_px {
        let a_main = (main_mask[i] as f32 / 255.0) * main_op;
        let a_dot = (dot_mask[i] as f32 / 255.0) * dot_op;
        let a_fg = a_main + a_dot * (1.0 - a_main);
        let a_ol = (ol_mask[i] as f32 / 255.0) * ol_op;

        if a_fg == 0.0 && a_ol == 0.0 {
            continue;
        }

        // Foreground OVER customizable outline using exact premultiplied Porter-Duff SRC_OVER
        let inv_fg = 1.0 - a_fg;
        let a_total = (a_fg + a_ol * inv_fg).clamp(0.0, 1.0);
        let final_a = (a_total * 255.0).round().clamp(0.0, 255.0) as u8;
        if final_a == 0 {
            continue;
        }

        let pm_b = ((b_col as f32) * a_fg + (b_ol as f32) * a_ol * inv_fg)
            .round()
            .clamp(0.0, final_a as f32) as u8;
        let pm_g = ((g_col as f32) * a_fg + (g_ol as f32) * a_ol * inv_fg)
            .round()
            .clamp(0.0, final_a as f32) as u8;
        let pm_r = ((r_col as f32) * a_fg + (r_ol as f32) * a_ol * inv_fg)
            .round()
            .clamp(0.0, final_a as f32) as u8;

        let px = i * 4;
        surface.pixels[px] = pm_b;
        surface.pixels[px + 1] = pm_g;
        surface.pixels[px + 2] = pm_r;
        surface.pixels[px + 3] = final_a;
    }

    surface
}

/// Renders a straight RGBA8 optical preview canvas with coordinate grid, center X/Y axes,
/// test backdrop (`0 = Dark`, `1 = Mid`, `2 = Light`), and pixel-accurate crosshair placement
/// shifted by `(profile.offset_x, profile.offset_y)`.
///
/// Returns `(rgba_pixels, overlay_width, overlay_height, optional_png_warning)`.
pub fn render_viewport_preview_rgba(
    profile: &CrosshairProfile,
    width: u32,
    height: u32,
    bg_mode: u8,
) -> (Vec<u8>, u32, u32, Option<String>) {
    let w = width.max(64);
    let h = height.max(64);
    let (bg, minor_grid, major_axis): ([u8; 3], [u8; 3], [u8; 3]) = match bg_mode {
        1 => ([0x4E, 0x55, 0x62], [0x63, 0x6C, 0x7A], [0x78, 0x82, 0x92]),
        2 => ([0xD8, 0xDE, 0xE6], [0xB8, 0xC2, 0xCE], [0x98, 0xA4, 0xB2]),
        _ => ([0x14, 0x17, 0x1F], [0x2A, 0x31, 0x40], [0x3B, 0x45, 0x59]),
    };

    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    let cx = (w / 2) as i32;
    let cy = (h / 2) as i32;

    for y in 0..h as i32 {
        let dy = y - cy;
        for x in 0..w as i32 {
            let dx = x - cx;
            let is_dot = dx.rem_euclid(16) == 0 && dy.rem_euclid(16) == 0;
            let is_center_tick = (dx == 0 && dy.abs() <= 4) || (dy == 0 && dx.abs() <= 4);

            let col = if is_center_tick {
                major_axis
            } else if is_dot {
                minor_grid
            } else {
                bg
            };

            let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
            rgba[idx] = col[0];
            rgba[idx + 1] = col[1];
            rgba[idx + 2] = col[2];
            rgba[idx + 3] = 255;
        }
    }

    let (surface, warning) = render_profile_bgra_checked(profile);
    let ox = cx - (surface.width as i32 / 2) + profile.offset_x;
    let oy = cy - (surface.height as i32 / 2) + profile.offset_y;

    for sy in 0..surface.height as i32 {
        let dy = oy + sy;
        if dy < 0 || dy >= h as i32 {
            continue;
        }
        for sx in 0..surface.width as i32 {
            let dx = ox + sx;
            if dx < 0 || dx >= w as i32 {
                continue;
            }
            let s_idx = ((sy as usize) * (surface.width as usize) + (sx as usize)) * 4;
            let pm_b = surface.pixels[s_idx] as f32;
            let pm_g = surface.pixels[s_idx + 1] as f32;
            let pm_r = surface.pixels[s_idx + 2] as f32;
            let sa = surface.pixels[s_idx + 3] as f32 / 255.0;
            if sa == 0.0 {
                continue;
            }
            let inv_a = 1.0 - sa;
            let d_idx = ((dy as usize) * (w as usize) + (dx as usize)) * 4;
            rgba[d_idx] = (pm_r + rgba[d_idx] as f32 * inv_a).round().clamp(0.0, 255.0) as u8;
            rgba[d_idx + 1] = (pm_g + rgba[d_idx + 1] as f32 * inv_a)
                .round()
                .clamp(0.0, 255.0) as u8;
            rgba[d_idx + 2] = (pm_b + rgba[d_idx + 2] as f32 * inv_a)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    (rgba, surface.width, surface.height, warning)
}

/// Renders a compact `size × size` RGBA thumbnail of `profile` for the `FAVS` visual gallery.
/// Automatically fits oversized crosshairs so the full design is always clearly visible.
pub fn render_favorite_thumbnail_rgba(profile: &CrosshairProfile, size: u32) -> Vec<u8> {
    let s = size.max(16);
    let mut rgba = vec![0u8; (s as usize) * (s as usize) * 4];
    let bg = [18u8, 21u8, 28u8];
    let dot = [38u8, 44u8, 56u8];

    for y in 0..s {
        for x in 0..s {
            let is_dot = (x % 8 == 4) && (y % 8 == 4);
            let col = if is_dot { dot } else { bg };
            let idx = ((y * s + x) * 4) as usize;
            rgba[idx] = col[0];
            rgba[idx + 1] = col[1];
            rgba[idx + 2] = col[2];
            rgba[idx + 3] = 255;
        }
    }

    let (surface, _) = render_profile_bgra_checked(profile);
    let sw = surface.width.max(1);
    let sh = surface.height.max(1);
    let max_fit = (s.saturating_sub(4)).max(8);

    // Find tight non-transparent bounds so even small or large crosshairs are well-framed.
    let mut min_x = sw;
    let mut max_x = 0u32;
    let mut min_y = sh;
    let mut max_y = 0u32;
    for y in 0..sh {
        for x in 0..sw {
            let a = surface.pixels[((y * sw + x) * 4 + 3) as usize];
            if a > 0 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return rgba;
    }

    let content_w = (max_x - min_x + 1) as f32;
    let content_h = (max_y - min_y + 1) as f32;
    let scale = (max_fit as f32 / content_w.max(content_h)).min(1.5);
    let dst_w = (content_w * scale).round().max(1.0) as i32;
    let dst_h = (content_h * scale).round().max(1.0) as i32;
    let ox = (s as i32 - dst_w) / 2;
    let oy = (s as i32 - dst_h) / 2;

    for dy_rel in 0..dst_h {
        let dy = oy + dy_rel;
        if dy < 0 || dy >= s as i32 {
            continue;
        }
        let sy = (min_y as f32 + (dy_rel as f32 + 0.5) / scale)
            .floor()
            .clamp(0.0, (sh - 1) as f32) as u32;
        for dx_rel in 0..dst_w {
            let dx = ox + dx_rel;
            if dx < 0 || dx >= s as i32 {
                continue;
            }
            let sx = (min_x as f32 + (dx_rel as f32 + 0.5) / scale)
                .floor()
                .clamp(0.0, (sw - 1) as f32) as u32;
            let s_idx = ((sy * sw + sx) * 4) as usize;
            let pm_b = surface.pixels[s_idx] as f32;
            let pm_g = surface.pixels[s_idx + 1] as f32;
            let pm_r = surface.pixels[s_idx + 2] as f32;
            let sa = surface.pixels[s_idx + 3] as f32 / 255.0;
            if sa == 0.0 {
                continue;
            }
            let inv_a = 1.0 - sa;
            let d_idx = ((dy as u32 * s + dx as u32) * 4) as usize;
            rgba[d_idx] = (pm_r + rgba[d_idx] as f32 * inv_a).round().clamp(0.0, 255.0) as u8;
            rgba[d_idx + 1] = (pm_g + rgba[d_idx + 1] as f32 * inv_a)
                .round()
                .clamp(0.0, 255.0) as u8;
            rgba[d_idx + 2] = (pm_b + rgba[d_idx + 2] as f32 * inv_a)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_bgra_invariant_holds_for_all_vector_shapes_and_effects() {
        for (idx, shape) in [
            CrosshairShape::Cross,
            CrosshairShape::XCross,
            CrosshairShape::TShape,
            CrosshairShape::Chevron,
            CrosshairShape::Circle,
            CrosshairShape::Brackets,
            CrosshairShape::Dot,
        ]
        .into_iter()
        .enumerate()
        {
            let mut p = CrosshairProfile::default();
            p.shape = shape;
            p.link_lengths = false;
            p.length = 12;
            p.length_v = 8;
            p.rotation = if idx % 2 == 0 { 15 } else { 0 };
            p.dot_size = 3;
            p.dot_round = idx % 2 == 1;
            p.dot_opacity = 75;
            p.outline = 2;
            p.outline_opacity = 65;
            p.outline_color = [0xFF, 0xFF, 0xFF];
            p.outer_ring = idx % 3 == 0;
            p.ring_radius = 18;
            p.ring_thickness = 2;
            p.opacity = 82;

            let surf = render_profile_bgra(&p);
            assert!(surf.width >= 64 && surf.height >= 64);
            assert_eq!(surf.width % 2, 0);
            assert_eq!(surf.height % 2, 0);

            let mut non_empty = 0usize;
            for chunk in surf.pixels.chunks_exact(4) {
                let [b, g, r, a] = [chunk[0], chunk[1], chunk[2], chunk[3]];
                assert!(b <= a && g <= a && r <= a);
                if a > 0 {
                    non_empty += 1;
                }
            }
            assert!(non_empty > 0, "shape {shape:?} rendered empty");
        }
    }

    #[test]
    fn zero_opacity_yields_fully_transparent_surface() {
        let mut p = CrosshairProfile::default();
        p.opacity = 0;
        let surf = render_profile_bgra(&p);
        assert!(surf.pixels.iter().all(|&b| b == 0));
    }

    #[test]
    fn bounding_box_expands_for_large_crosshair_or_outer_ring() {
        let mut p = CrosshairProfile::default();
        p.length = 40;
        p.gap = 12;
        p.outline = 2;
        let surf = render_profile_bgra(&p);
        assert!(surf.width > 64 && surf.height > 64);

        let mut p_ring = CrosshairProfile::default();
        p_ring.shape = CrosshairShape::Dot;
        p_ring.outer_ring = true;
        p_ring.ring_radius = 36;
        p_ring.ring_thickness = 3;
        let surf_ring = render_profile_bgra(&p_ring);
        assert!(surf_ring.width > 64 && surf_ring.height > 64);
    }

    #[test]
    fn viewport_preview_produces_expected_rgba_length() {
        let p = CrosshairProfile::default();
        let (rgba, sw, sh, warn) = render_viewport_preview_rgba(&p, 320, 320, 0);
        assert_eq!(rgba.len(), 320 * 320 * 4);
        assert!(sw >= 64 && sh >= 64);
        assert!(warn.is_none());
    }

    fn active_pixel_bbox(surf: &BgraSurface) -> (u32, u32) {
        let mut min_x = u32::MAX;
        let mut max_x = 0u32;
        let mut min_y = u32::MAX;
        let mut max_y = 0u32;
        for y in 0..surf.height {
            for x in 0..surf.width {
                let idx = ((y * surf.width + x) * 4 + 3) as usize;
                if surf.pixels[idx] > 0 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        (max_x - min_x + 1, max_y - min_y + 1)
    }

    #[test]
    fn anisotropic_scaling_deforms_all_vector_shapes_and_circles_safely() {
        for (sx, sy) in [(260, 40), (40, 260)] {
            for shape in [
                CrosshairShape::Cross,
                CrosshairShape::XCross,
                CrosshairShape::TShape,
                CrosshairShape::Chevron,
                CrosshairShape::Circle,
                CrosshairShape::Brackets,
                CrosshairShape::Dot,
            ] {
                let mut p = CrosshairProfile::default();
                p.shape = shape;
                p.length = 16;
                p.dot_size = 6;
                p.dot_round = true;
                p.outer_ring = shape == CrosshairShape::Dot;
                p.ring_radius = 18;
                p.scale_x = sx;
                p.scale_y = sy;

                let surf = render_profile_bgra(&p);
                assert!((64..=256).contains(&(surf.width as i32)));
                assert!((64..=256).contains(&(surf.height as i32)));
                assert_eq!(surf.width % 2, 0);
                assert_eq!(surf.height % 2, 0);

                let mut non_empty = 0usize;
                for chunk in surf.pixels.chunks_exact(4) {
                    let [b, g, r, a] = [chunk[0], chunk[1], chunk[2], chunk[3]];
                    assert!(b <= a && g <= a && r <= a);
                    if a > 0 {
                        non_empty += 1;
                    }
                }
                assert!(non_empty > 0, "anisotropic {shape:?} ({sx}x{sy}) rendered empty");
            }
        }

        let mut wide = CrosshairProfile::default();
        wide.shape = CrosshairShape::Circle;
        wide.length = 24;
        wide.gap = 10;
        wide.scale_x = 260;
        wide.scale_y = 50;
        let surf_wide = render_profile_bgra(&wide);
        assert!(surf_wide.width > surf_wide.height);
        let (bw_w, bw_h) = active_pixel_bbox(&surf_wide);
        assert!(bw_w > bw_h * 2);

        let mut tall = wide.clone();
        tall.scale_x = 50;
        tall.scale_y = 260;
        let surf_tall = render_profile_bgra(&tall);
        assert!(surf_tall.height > surf_tall.width);
        let (bt_w, bt_h) = active_pixel_bbox(&surf_tall);
        assert!(bt_h > bt_w * 2);
    }

    #[test]
    fn anisotropic_scaling_stretches_png_x_and_y_independently() {
        let path = std::env::temp_dir().join("zero_crosshair_aniso_test.png");
        let img = image::RgbaImage::from_pixel(20, 20, image::Rgba([0x2B, 0xFF, 0x88, 0xFF]));
        img.save(&path).expect("save temp png");

        let mut p = CrosshairProfile::default();
        p.shape = CrosshairShape::Png;
        p.png_path = Some(path.to_string_lossy().into_owned());
        p.png_scale = 100;
        p.scale_x = 200;
        p.scale_y = 50;

        let (surf, warn) = render_profile_bgra_checked(&p);
        let _ = std::fs::remove_file(&path);
        assert!(warn.is_none());
        assert_eq!(surf.width, 40);
        assert_eq!(surf.height, 10);
    }

    #[test]
    fn scale_x_and_y_respond_smoothly_without_dead_zones() {
        // Small crosshair where integer rounding previously froze across 100%..120%
        let mut base = CrosshairProfile::default();
        base.shape = CrosshairShape::Cross;
        base.length = 4;
        base.gap = 2;
        base.thickness = 1;
        base.outline = 0;
        base.center_dot = false;

        let alpha_sum = |p: &CrosshairProfile| -> u64 {
            render_profile_bgra(p)
                .pixels
                .chunks_exact(4)
                .map(|px| px[3] as u64)
                .sum()
        };

        let mut prev_x = alpha_sum(&base);
        for sx in [105u16, 110, 115, 120, 121] {
            let mut p = base.clone();
            p.scale_x = sx;
            let cur = alpha_sum(&p);
            assert!(
                cur > prev_x,
                "scale_x={sx}% should smoothly increase coverage ({cur} <= {prev_x})"
            );
            prev_x = cur;
        }

        let mut prev_y = alpha_sum(&base);
        for sy in [105u16, 110, 115, 120, 121] {
            let mut p = base.clone();
            p.scale_y = sy;
            let cur = alpha_sum(&p);
            assert!(
                cur > prev_y,
                "scale_y={sy}% should smoothly increase coverage ({cur} <= {prev_y})"
            );
            prev_y = cur;
        }
    }
}
