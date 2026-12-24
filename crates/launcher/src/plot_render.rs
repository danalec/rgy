// SPDX-License-Identifier: AGPL-3.0-only

//! Pure `#![no_std]` + `alloc` anti-aliased 2D/3D software rasterizer for CAS plots.

use alloc::vec;
use alloc::vec::Vec;

use crate::calc::math;
use crate::cas_extras::{CalcPlot, CalcPlot3D, CalcPlotKind, PlotSnap, PlotViewState, nice_ticks};

/// Theme colours passed to the plot rasterizer and SVG exporter (`0xRRGGBB`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlotPalette {
    pub bg: u32,
    pub grid: u32,
    pub axis: u32,
    pub border: u32,
    pub dim: u32,
    pub text: u32,
    pub series: [u32; 4],
}

impl Default for PlotPalette {
    fn default() -> Self {
        Self {
            bg: 0x181818,
            grid: 0x2a2a2a,
            axis: 0x6e6e6e,
            border: 0x404040,
            dim: 0x999999,
            text: 0xf0f0f0,
            series: [0xff9e3b, 0x50fa7b, 0x8be9fd, 0xf8f8f2],
        }
    }
}

/// ARGB pixel buffer (`0xFFRRGGBB`) produced by [`render_plot_canvas`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlotCanvas {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

impl PlotCanvas {
    pub fn new(width: u32, height: u32, bg: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            pixels: vec![0xFF00_0000 | (bg & 0x00FF_FFFF); len],
        }
    }

    #[inline]
    pub fn blend_px(&mut self, x: i32, y: i32, rgb: u32, alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || alpha <= 0.002 {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        let dst = self.pixels[idx];
        let dr = ((dst >> 16) & 0xFF) as f32;
        let dg = ((dst >> 8) & 0xFF) as f32;
        let db = (dst & 0xFF) as f32;
        let sr = ((rgb >> 16) & 0xFF) as f32;
        let sg = ((rgb >> 8) & 0xFF) as f32;
        let sb = (rgb & 0xFF) as f32;
        let r = (dr + (sr - dr) * a + 0.5).clamp(0.0, 255.0) as u32;
        let g = (dg + (sg - dg) * a + 0.5).clamp(0.0, 255.0) as u32;
        let b = (db + (sb - db) * a + 0.5).clamp(0.0, 255.0) as u32;
        self.pixels[idx] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
    }

    #[inline]
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32, alpha: f32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend_px(px, py, rgb, alpha);
            }
        }
    }

    /// Anti-aliased line segment rendered via exact capsule SDF coverage.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_line_aa(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        rgb: u32,
        alpha: f32,
    ) {
        let half_w = (width * 0.5).max(0.25);
        let pad = half_w + 1.0;
        let min_x = (x0.min(x1) - pad).max(0.0) as i32;
        let max_x = (x0.max(x1) + pad).min((self.width as i32 - 1).max(0) as f32) as i32;
        let min_y = (y0.min(y1) - pad).max(0.0) as i32;
        let max_y = (y0.max(y1) + pad).min((self.height as i32 - 1).max(0) as f32) as i32;
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len_sq = dx * dx + dy * dy;
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let t = if len_sq > 1e-6 {
                    (((fx - x0) * dx + (fy - y0) * dy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = x0 + t * dx;
                let cy = y0 + t * dy;
                let ddx = fx - cx;
                let ddy = fy - cy;
                let dist = math::sqrt((ddx * ddx + ddy * ddy) as f64) as f32;
                let cov = (half_w + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, rgb, cov * alpha);
                }
            }
        }
    }

    pub fn draw_circle_aa(&mut self, cx: f32, cy: f32, radius: f32, rgb: u32, alpha: f32) {
        let pad = radius + 1.0;
        let min_x = (cx - pad).max(0.0) as i32;
        let max_x = (cx + pad).min((self.width as i32 - 1).max(0) as f32) as i32;
        let min_y = (cy - pad).max(0.0) as i32;
        let max_y = (cy + pad).min((self.height as i32 - 1).max(0) as f32) as i32;
        for py in min_y..=max_y {
            let dy = py as f32 + 0.5 - cy;
            for px in min_x..=max_x {
                let dx = px as f32 + 0.5 - cx;
                let dist = math::sqrt((dx * dx + dy * dy) as f64) as f32;
                let cov = (radius + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, rgb, cov * alpha);
                }
            }
        }
    }

    pub fn draw_ring_aa(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke: f32,
        rgb: u32,
        alpha: f32,
    ) {
        let half = (stroke * 0.5).max(0.25);
        let pad = radius + half + 1.0;
        let min_x = (cx - pad).max(0.0) as i32;
        let max_x = (cx + pad).min((self.width as i32 - 1).max(0) as f32) as i32;
        let min_y = (cy - pad).max(0.0) as i32;
        let max_y = (cy + pad).min((self.height as i32 - 1).max(0) as f32) as i32;
        for py in min_y..=max_y {
            let dy = py as f32 + 0.5 - cy;
            for px in min_x..=max_x {
                let dx = px as f32 + 0.5 - cx;
                let dist = math::sqrt((dx * dx + dy * dy) as f64) as f32;
                let edge = (dist - radius).abs();
                let cov = (half + 0.5 - edge).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, rgb, cov * alpha);
                }
            }
        }
    }

    pub fn fill_triangle(&mut self, a: (f32, f32), b: (f32, f32), c: (f32, f32), rgb: u32) {
        let min_x = a.0.min(b.0).min(c.0).max(0.0) as i32;
        let max_x =
            a.0.max(b.0)
                .max(c.0)
                .min((self.width as i32 - 1).max(0) as f32) as i32;
        let min_y = a.1.min(b.1).min(c.1).max(0.0) as i32;
        let max_y =
            a.1.max(b.1)
                .max(c.1)
                .min((self.height as i32 - 1).max(0) as f32) as i32;
        let area = edge(a, b, c);
        if area.abs() < 1e-4 {
            return;
        }
        let sign = if area > 0.0 { 1.0 } else { -1.0 };
        for py in min_y..=max_y {
            let p = (0.0, py as f32 + 0.5);
            for px in min_x..=max_x {
                let pt = (px as f32 + 0.5, p.1);
                let w0 = edge(b, c, pt) * sign;
                let w1 = edge(c, a, pt) * sign;
                let w2 = edge(a, b, pt) * sign;
                if w0 >= -0.05 && w1 >= -0.05 && w2 >= -0.05 {
                    let idx = (py as usize) * (self.width as usize) + (px as usize);
                    self.pixels[idx] = 0xFF00_0000 | (rgb & 0x00FF_FFFF);
                }
            }
        }
    }
}

#[inline]
fn edge(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    (c.0 - a.0) * (b.1 - a.1) - (c.1 - a.1) * (b.0 - a.0)
}

#[inline]
pub fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let f = t.clamp(0.0, 1.0);
    let ch = |sh: u32| {
        let va = ((a >> sh) & 0xFF) as f32;
        let vb = ((b >> sh) & 0xFF) as f32;
        ((va + (vb - va) * f + 0.5).clamp(0.0, 255.0) as u32) << sh
    };
    ch(16) | ch(8) | ch(0)
}

#[inline]
pub fn shade_rgb(rgb: u32, factor: f32) -> u32 {
    let f = factor.clamp(0.0, 1.3);
    let ch = |sh: u32| (((rgb >> sh) & 0xFF) as f32 * f + 0.5).clamp(0.0, 255.0) as u32;
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// 3D point projected onto the 2D canvas `(sx, sy, depth)`.
#[derive(Debug, Clone, Copy)]
pub struct Projected3D {
    pub x: f32,
    pub y: f32,
    pub depth: f32,
}

/// Project normalized cube coordinate `[-1, 1]^3` using `view` camera parameters.
pub fn project_3d(nx: f64, ny: f64, nz: f64, view: PlotViewState, w: f32, h: f32) -> Projected3D {
    let cy = math::cos(view.yaw);
    let sy = math::sin(view.yaw);
    let cp = math::cos(view.pitch);
    let sp = math::sin(view.pitch);
    let rx = nx * cy - ny * sy;
    let ry = nx * sy + ny * cy;
    let rz = nz;
    let yr = ry * cp - rz * sp;
    let zr = ry * sp + rz * cp;
    let dist = view.cam_dist.clamp(1.6, 9.0);
    let denom = (dist - yr).max(0.35);
    let fov = w.min(h) as f64 * 0.72;
    let sx = (w * 0.5) as f64 + (rx / denom) * fov * 1.9;
    let sy_p = (h * 0.53) as f64 - (zr / denom) * fov * 1.9;
    Projected3D {
        x: sx as f32,
        y: sy_p as f32,
        depth: yr as f32,
    }
}

/// Return projected 2D screen locations for the 3D bounding-box axis labels.
pub fn project_3d_axis_labels(
    view: PlotViewState,
    w: f32,
    h: f32,
) -> [(f32, f32, &'static str); 3] {
    let px = project_3d(1.12, -1.0, -1.0, view, w, h);
    let py = project_3d(-1.0, 1.12, -1.0, view, w, h);
    let pz = project_3d(-1.0, -1.0, 1.14, view, w, h);
    [(px.x, px.y, "x"), (py.x, py.y, "y"), (pz.x, pz.y, "z")]
}

/// Render a [`CalcPlot`] (2D Cartesian, Polar, Parametric, or 3D Surface) with anti-aliasing.
pub fn render_plot_canvas(
    plot: &CalcPlot,
    view: PlotViewState,
    palette: PlotPalette,
    width: u32,
    height: u32,
    stroke_scale: f32,
    snap: Option<&PlotSnap>,
) -> PlotCanvas {
    let w = width.max(4);
    let h = height.max(4);
    let mut canvas = PlotCanvas::new(w, h, palette.bg);
    if plot.kind == CalcPlotKind::Surface3D
        && let Some(surf) = &plot.surface
    {
        render_surface_3d(&mut canvas, surf, view, palette, stroke_scale);
        draw_border(&mut canvas, palette.border);
        return canvas;
    }

    let (x_min, x_max, y_min, y_max) = plot.view_bounds(view);
    if !(x_min < x_max && y_min < y_max) {
        draw_border(&mut canvas, palette.border);
        return canvas;
    }
    let wf = (w - 1) as f64;
    let hf = (h - 1) as f64;
    let to_px = |x: f64, y: f64| -> (f32, f32) {
        (
            (((x - x_min) / (x_max - x_min)) * wf) as f32,
            (((y_max - y) / (y_max - y_min)) * hf) as f32,
        )
    };

    // Gridlines: polar rings/spokes or Cartesian nice ticks.
    if plot.kind == CalcPlotKind::Polar {
        let max_r = x_max
            .abs()
            .max(x_min.abs())
            .max(y_max.abs())
            .max(y_min.abs());
        let ticks = nice_ticks(0.0, max_r, 5, false);
        let (ox, oy) = to_px(0.0, 0.0);
        for (rv, _) in ticks {
            if rv <= 0.0 {
                continue;
            }
            let (rx_p, _) = to_px(rv, 0.0);
            let rad = (rx_p - ox).abs();
            if rad >= 4.0 && rad <= (w.max(h) as f32 * 1.6) {
                canvas.draw_ring_aa(ox, oy, rad, 1.0, palette.grid, 0.9);
            }
        }
        for i in 0..4 {
            let ang = (i as f64) * math::PI * 0.25;
            let ex = max_r * 1.5 * math::cos(ang);
            let ey = max_r * 1.5 * math::sin(ang);
            let p0 = to_px(-ex, -ey);
            let p1 = to_px(ex, ey);
            canvas.draw_line_aa(p0.0, p0.1, p1.0, p1.1, 1.0, palette.grid, 0.65);
        }
    } else {
        for (xv, _) in nice_ticks(x_min, x_max, 6, plot.prefer_pi_ticks) {
            let sx = (((xv - x_min) / (x_max - x_min)) * wf) as i32;
            if sx > 0 && sx < w as i32 - 1 {
                canvas.fill_rect(sx, 0, 1, h as i32, palette.grid, 1.0);
            }
        }
        for (yv, _) in nice_ticks(y_min, y_max, 5, false) {
            let sy = (((y_max - yv) / (y_max - y_min)) * hf) as i32;
            if sy > 0 && sy < h as i32 - 1 {
                canvas.fill_rect(0, sy, w as i32, 1, palette.grid, 1.0);
            }
        }
    }

    // Zero axes.
    if y_min <= 0.0 && y_max >= 0.0 {
        let (_, ay) = to_px(x_min, 0.0);
        let iyi = (ay as i32).clamp(0, h as i32 - 1);
        canvas.fill_rect(0, iyi, w as i32, 1, palette.axis, 1.0);
    }
    if x_min <= 0.0 && x_max >= 0.0 {
        let (ax, _) = to_px(0.0, y_min);
        let ixi = (ax as i32).clamp(0, w as i32 - 1);
        canvas.fill_rect(ixi, 0, 1, h as i32, palette.axis, 1.0);
    }

    // Anti-aliased curves with asymptote breaks.
    let line_w = (1.55 * stroke_scale).clamp(1.15, 3.6);
    for (si, series) in plot.series.iter().enumerate() {
        let col = palette.series[si % palette.series.len()];
        let mut prev: Option<((f64, f64), (f32, f32))> = None;
        for pt in &series.points {
            let Some((x, yv)) = *pt else {
                prev = None;
                continue;
            };
            if !x.is_finite() || !yv.is_finite() {
                prev = None;
                continue;
            }
            let cur = to_px(x, yv);
            if let Some((lp, lp_px)) = prev {
                let is_break = plot.kind == CalcPlotKind::Cartesian
                    && CalcPlot::is_asymptote_break(lp, (x, yv), y_min, y_max);
                let out_both = (lp_px.1 < -20.0 && cur.1 < -20.0)
                    || (lp_px.1 > h as f32 + 20.0 && cur.1 > h as f32 + 20.0)
                    || (lp_px.0 < -20.0 && cur.0 < -20.0)
                    || (lp_px.0 > w as f32 + 20.0 && cur.0 > w as f32 + 20.0);
                if !is_break && !out_both {
                    canvas.draw_line_aa(lp_px.0, lp_px.1, cur.0, cur.1, line_w, col, 1.0);
                }
            }
            prev = Some(((x, yv), cur));
        }
    }

    // Optional snap marker + finite-difference tangent segment.
    if let Some(sn) = snap {
        let col = palette.series[sn.series_index % palette.series.len()];
        if let Some(slope) = sn.slope
            && slope.is_finite()
        {
            let span_x = (x_max - x_min) * 0.14;
            let p0 = to_px(sn.x - span_x, sn.y - slope * span_x);
            let p1 = to_px(sn.x + span_x, sn.y + slope * span_x);
            canvas.draw_line_aa(
                p0.0,
                p0.1,
                p1.0,
                p1.1,
                (1.1 * stroke_scale).max(1.0),
                palette.dim,
                0.78,
            );
        }
        canvas.draw_ring_aa(
            sn.px as f32,
            sn.py as f32,
            5.0 * stroke_scale.clamp(0.9, 1.8),
            1.4 * stroke_scale.clamp(0.9, 1.6),
            palette.text,
            0.95,
        );
        canvas.draw_circle_aa(
            sn.px as f32,
            sn.py as f32,
            2.8 * stroke_scale.clamp(0.9, 1.8),
            col,
            1.0,
        );
    }

    draw_border(&mut canvas, palette.border);
    canvas
}

fn draw_border(canvas: &mut PlotCanvas, col: u32) {
    let w = canvas.width as i32;
    let h = canvas.height as i32;
    canvas.fill_rect(0, 0, w, 1, col, 1.0);
    canvas.fill_rect(0, h - 1, w, 1, col, 1.0);
    canvas.fill_rect(0, 0, 1, h, col, 1.0);
    canvas.fill_rect(w - 1, 0, 1, h, col, 1.0);
}

fn render_surface_3d(
    canvas: &mut PlotCanvas,
    surf: &CalcPlot3D,
    view: PlotViewState,
    palette: PlotPalette,
    stroke_scale: f32,
) {
    let w = canvas.width as f32;
    let h = canvas.height as f32;
    // Subtle 3D bounding cube edges.
    let corners: [(f64, f64, f64); 8] = [
        (-1.0, -1.0, -1.0),
        (1.0, -1.0, -1.0),
        (1.0, 1.0, -1.0),
        (-1.0, 1.0, -1.0),
        (-1.0, -1.0, 1.0),
        (1.0, -1.0, 1.0),
        (1.0, 1.0, 1.0),
        (-1.0, 1.0, 1.0),
    ];
    let pc: Vec<Projected3D> = corners
        .iter()
        .map(|&(x, y, z)| project_3d(x, y, z, view, w, h))
        .collect();
    const EDGES: [(usize, usize); 12] = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 0),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 4),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    for &(a, b) in &EDGES {
        canvas.draw_line_aa(pc[a].x, pc[a].y, pc[b].x, pc[b].y, 1.0, palette.grid, 0.72);
    }

    let z_span = (surf.z_max - surf.z_min).max(1e-9);
    let cols = surf.cols;
    let rows = surf.rows;
    if cols < 2 || rows < 2 || surf.heights.len() < cols * rows {
        return;
    }

    struct Quad {
        depth: f32,
        p: [(f32, f32); 4],
        fill: u32,
        wire: u32,
    }
    let mut quads = Vec::with_capacity((cols - 1) * (rows - 1));
    let lx = 0.48f64;
    let ly = -0.36f64;
    let lz = 0.80f64;

    for r in 0..(rows - 1) {
        let ny0 = (r as f64 / (rows - 1) as f64) * 2.0 - 1.0;
        let ny1 = ((r + 1) as f64 / (rows - 1) as f64) * 2.0 - 1.0;
        for c in 0..(cols - 1) {
            let Some(z00) = surf.heights[r * cols + c] else {
                continue;
            };
            let Some(z10) = surf.heights[r * cols + c + 1] else {
                continue;
            };
            let Some(z11) = surf.heights[(r + 1) * cols + c + 1] else {
                continue;
            };
            let Some(z01) = surf.heights[(r + 1) * cols + c] else {
                continue;
            };
            let nx0 = (c as f64 / (cols - 1) as f64) * 2.0 - 1.0;
            let nx1 = ((c + 1) as f64 / (cols - 1) as f64) * 2.0 - 1.0;
            let nz = |z: f64| ((z - surf.z_min) / z_span * 1.8 - 0.9).clamp(-1.05, 1.05);
            let vz = [nz(z00), nz(z10), nz(z11), nz(z01)];
            let p0 = project_3d(nx0, ny0, vz[0], view, w, h);
            let p1 = project_3d(nx1, ny0, vz[1], view, w, h);
            let p2 = project_3d(nx1, ny1, vz[2], view, w, h);
            let p3 = project_3d(nx0, ny1, vz[3], view, w, h);
            // Cross product normal in normalized space for Lambertian shading.
            let ux = nx1 - nx0;
            let uy = 0.0;
            let uz = vz[1] - vz[0];
            let vx = 0.0;
            let vy = ny1 - ny0;
            let vz_d = vz[3] - vz[0];
            let nnx = uy * vz_d - uz * vy;
            let nny = uz * vx - ux * vz_d;
            let nnz = ux * vy - uy * vx;
            let nlen = math::sqrt(nnx * nnx + nny * nny + nnz * nnz).max(1e-9);
            let dot = ((nnx * lx + nny * ly + nnz * lz) / nlen).abs();
            let light = (0.34 + 0.66 * dot) as f32;
            let t = ((z00 + z10 + z11 + z01) * 0.25 - surf.z_min) / z_span;
            let base = if t < 0.5 {
                lerp_rgb(palette.series[2], palette.series[1], (t * 2.0) as f32)
            } else {
                lerp_rgb(
                    palette.series[1],
                    palette.series[0],
                    ((t - 0.5) * 2.0) as f32,
                )
            };
            let fill = shade_rgb(base, light);
            let wire = shade_rgb(base, (light * 0.55).max(0.18));
            let depth = (p0.depth + p1.depth + p2.depth + p3.depth) * 0.25;
            quads.push(Quad {
                depth,
                p: [(p0.x, p0.y), (p1.x, p1.y), (p2.x, p2.y), (p3.x, p3.y)],
                fill,
                wire,
            });
        }
    }
    // Painter's algorithm: draw farthest quads first (smaller depth first).
    quads.sort_by(|a, b| {
        a.depth
            .partial_cmp(&b.depth)
            .unwrap_or(core::cmp::Ordering::Equal)
    });
    let wire_w = (0.7 * stroke_scale).clamp(0.6, 1.4);
    for q in &quads {
        canvas.fill_triangle(q.p[0], q.p[1], q.p[2], q.fill);
        canvas.fill_triangle(q.p[0], q.p[2], q.p[3], q.fill);
        canvas.draw_line_aa(q.p[0].0, q.p[0].1, q.p[1].0, q.p[1].1, wire_w, q.wire, 0.45);
        canvas.draw_line_aa(q.p[1].0, q.p[1].1, q.p[2].0, q.p[2].1, wire_w, q.wire, 0.45);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calc::DecimalSep;
    use crate::calc_vocab::VocabChain;
    use crate::cas::CasEnv;
    use crate::cas_extras::plotted_call;
    use alloc::collections::BTreeMap;

    #[test]
    fn aa_rasterizer_renders_2d_and_3d_without_blank_output() {
        let vocab = VocabChain::english();
        let vars = BTreeMap::new();
        let fns = BTreeMap::new();
        let env = CasEnv {
            vars: &vars,
            fns: &fns,
            ans: None,
            line_vals: &[],
            decimal: DecimalSep::Dot,
            vocab: &vocab,
        };
        let (plot, _) = plotted_call("plot(sin(x), -pi, pi)", &env);
        let pal = PlotPalette::default();
        let canvas = render_plot_canvas(&plot, PlotViewState::default(), pal, 240, 120, 1.0, None);
        let bg = 0xFF00_0000 | pal.bg;
        assert!(canvas.pixels.iter().any(|&px| px != bg));
        // Anti-aliased curves should produce blended intermediate pixels (neither pure bg nor pure series).
        let fg = 0xFF00_0000 | pal.series[0];
        let blended = canvas
            .pixels
            .iter()
            .filter(|&&px| {
                px != bg
                    && px != fg
                    && px != (0xFF00_0000 | pal.grid)
                    && px != (0xFF00_0000 | pal.axis)
                    && px != (0xFF00_0000 | pal.border)
            })
            .count();
        assert!(blended > 10, "expected AA blended pixels, got {blended}");

        let (plot3, _) = plotted_call("plot3d(sin(x)*cos(y), -2, 2, -2, 2)", &env);
        let canvas3 =
            render_plot_canvas(&plot3, PlotViewState::default(), pal, 240, 160, 1.0, None);
        assert!(canvas3.pixels.iter().filter(|&&px| px != bg).count() > 500);
    }
}
