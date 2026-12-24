// SPDX-License-Identifier: AGPL-3.0-only

//! Optional, runtime-loaded GPU plot renderer (disabled by default via `calc.plot_gpu`).

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::sync::Mutex;

use rgy_launcher::{
    CalcPlot, CalcPlotKind, PlotCanvas, PlotPalette, PlotSnap, PlotViewState, nice_ticks,
    project_3d,
};

// OpenGL 1.1 constants used across both EGL and WGL backends.
const GL_COLOR_BUFFER_BIT: c_uint = 0x0000_4000;
const GL_DEPTH_BUFFER_BIT: c_uint = 0x0000_0100;
const GL_BLEND: c_uint = 0x0BE2;
const GL_DEPTH_TEST: c_uint = 0x0B71;
const GL_LINE_SMOOTH: c_uint = 0x0B20;
const GL_LINE_SMOOTH_HINT: c_uint = 0x0C52;
const GL_NICEST: c_uint = 0x1102;
const GL_SRC_ALPHA: c_uint = 0x0302;
const GL_ONE_MINUS_SRC_ALPHA: c_uint = 0x0303;
const GL_LINES: c_uint = 0x0001;
const GL_LINE_STRIP: c_uint = 0x0003;
const GL_TRIANGLES: c_uint = 0x0004;
const GL_PROJECTION: c_uint = 0x1701;
const GL_MODELVIEW: c_uint = 0x1700;
const GL_RGBA: c_uint = 0x1908;
const GL_UNSIGNED_BYTE: c_uint = 0x1401;
const GL_RENDERER: c_uint = 0x1F01;
const GL_PACK_ALIGNMENT: c_uint = 0x0D05;

/// The largest picture the GPU draws.
const MAX_GPU_W: u32 = 8192;
const MAX_GPU_H: u32 = 8192;
/// The smallest picture worth a surface: below it there is nothing to see.
const MIN_GPU_SIZE: u32 = 8;

#[allow(non_snake_case)]
struct GlFns {
    glViewport: unsafe extern "system" fn(c_int, c_int, c_int, c_int),
    glClearColor: unsafe extern "system" fn(f32, f32, f32, f32),
    glClear: unsafe extern "system" fn(c_uint),
    glEnable: unsafe extern "system" fn(c_uint),
    glDisable: unsafe extern "system" fn(c_uint),
    glHint: unsafe extern "system" fn(c_uint, c_uint),
    glBlendFunc: unsafe extern "system" fn(c_uint, c_uint),
    glMatrixMode: unsafe extern "system" fn(c_uint),
    glLoadIdentity: unsafe extern "system" fn(),
    glOrtho: unsafe extern "system" fn(f64, f64, f64, f64, f64, f64),
    glLineWidth: unsafe extern "system" fn(f32),
    glColor4f: unsafe extern "system" fn(f32, f32, f32, f32),
    glBegin: unsafe extern "system" fn(c_uint),
    glEnd: unsafe extern "system" fn(),
    glVertex3f: unsafe extern "system" fn(f32, f32, f32),
    glPixelStorei: unsafe extern "system" fn(c_uint, c_int),
    glReadPixels:
        unsafe extern "system" fn(c_int, c_int, c_int, c_int, c_uint, c_uint, *mut c_void),
    glFinish: unsafe extern "system" fn(),
    glGetString: unsafe extern "system" fn(c_uint) -> *const c_char,
}

unsafe impl Send for GlFns {}

impl GlFns {
    unsafe fn load<F>(mut load_sym: F) -> Option<Self>
    where
        F: FnMut(&[u8]) -> *mut c_void,
    {
        macro_rules! sym {
            ($ty:ty, $cstr:expr) => {{
                let ptr = load_sym($cstr);
                if ptr.is_null() {
                    return None;
                }
                std::mem::transmute::<*mut c_void, $ty>(ptr)
            }};
        }
        unsafe {
            Some(Self {
                glViewport: sym!(
                    unsafe extern "system" fn(c_int, c_int, c_int, c_int),
                    b"glViewport\0"
                ),
                glClearColor: sym!(
                    unsafe extern "system" fn(f32, f32, f32, f32),
                    b"glClearColor\0"
                ),
                glClear: sym!(unsafe extern "system" fn(c_uint), b"glClear\0"),
                glEnable: sym!(unsafe extern "system" fn(c_uint), b"glEnable\0"),
                glDisable: sym!(unsafe extern "system" fn(c_uint), b"glDisable\0"),
                glHint: sym!(unsafe extern "system" fn(c_uint, c_uint), b"glHint\0"),
                glBlendFunc: sym!(unsafe extern "system" fn(c_uint, c_uint), b"glBlendFunc\0"),
                glMatrixMode: sym!(unsafe extern "system" fn(c_uint), b"glMatrixMode\0"),
                glLoadIdentity: sym!(unsafe extern "system" fn(), b"glLoadIdentity\0"),
                glOrtho: sym!(
                    unsafe extern "system" fn(f64, f64, f64, f64, f64, f64),
                    b"glOrtho\0"
                ),
                glLineWidth: sym!(unsafe extern "system" fn(f32), b"glLineWidth\0"),
                glColor4f: sym!(
                    unsafe extern "system" fn(f32, f32, f32, f32),
                    b"glColor4f\0"
                ),
                glBegin: sym!(unsafe extern "system" fn(c_uint), b"glBegin\0"),
                glEnd: sym!(unsafe extern "system" fn(), b"glEnd\0"),
                glVertex3f: sym!(unsafe extern "system" fn(f32, f32, f32), b"glVertex3f\0"),
                glPixelStorei: sym!(unsafe extern "system" fn(c_uint, c_int), b"glPixelStorei\0"),
                glReadPixels: sym!(
                    unsafe extern "system" fn(
                        c_int,
                        c_int,
                        c_int,
                        c_int,
                        c_uint,
                        c_uint,
                        *mut c_void,
                    ),
                    b"glReadPixels\0"
                ),
                glFinish: sym!(unsafe extern "system" fn(), b"glFinish\0"),
                glGetString: sym!(
                    unsafe extern "system" fn(c_uint) -> *const c_char,
                    b"glGetString\0"
                ),
            })
        }
    }

    /// The name the GL reports for its renderer, when it reports one.
    fn renderer_name(&self) -> Option<String> {
        let p = unsafe { (self.glGetString)(GL_RENDERER) };
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }

    fn renderer_is_hardware(&self) -> bool {
        self.renderer_name()
            .as_deref()
            .is_some_and(renderer_name_is_hardware)
    }
}

/// Marks of the known software renderers (Windows GDI/Basic, Mesa llvmpipe/softpipe/swrast).
const SOFTWARE_RENDERER_MARKS: [&str; 5] = [
    "gdi generic",
    "microsoft basic",
    "llvmpipe",
    "softpipe",
    "swrast",
];

/// True when a GL renderer string names hardware, not one of the software rasterizers.
fn renderer_name_is_hardware(name: &str) -> bool {
    let s = name.to_ascii_lowercase();
    SOFTWARE_RENDERER_MARKS.iter().all(|mark| !s.contains(mark))
}

enum GpuState {
    Uninitialized,
    Unavailable,
    Ready(Box<PlatformCtx>),
}

static GPU: Mutex<GpuState> = Mutex::new(GpuState::Uninitialized);

/// The size of the picture the GPU draws for a canvas of `width` x `height` device pixels: the canvas's own size, or none when the...
fn gpu_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let drawable =
        (MIN_GPU_SIZE..=MAX_GPU_W).contains(&width) && (MIN_GPU_SIZE..=MAX_GPU_H).contains(&height);
    drawable.then_some((width, height))
}

/// Render `plot` on the GPU if `enabled` is true and a hardware GL context initializes.
#[allow(clippy::too_many_arguments)]
pub fn render_if_enabled(
    enabled: bool,
    plot: &CalcPlot,
    view: PlotViewState,
    palette: PlotPalette,
    width: u32,
    height: u32,
    stroke_scale: f32,
    snap: Option<&PlotSnap>,
) -> (Option<PlotCanvas>, Option<&'static str>) {
    if !enabled {
        return (None, None);
    }
    let Some((w, h)) = gpu_size(width, height) else {
        return (None, Some("CPU"));
    };
    let Ok(mut guard) = GPU.lock() else {
        return (None, Some("CPU"));
    };
    if matches!(*guard, GpuState::Uninitialized) {
        *guard = match PlatformCtx::init(w, h) {
            Some(ctx) => GpuState::Ready(Box::new(ctx)),
            None => GpuState::Unavailable,
        };
    }
    match &mut *guard {
        GpuState::Ready(ctx) => {
            if ctx.ensure_size(w, h)
                && let Some(canvas) = ctx.render(plot, view, palette, w, h, stroke_scale, snap)
            {
                (Some(canvas), Some("GPU"))
            } else {
                (None, Some("CPU"))
            }
        }
        _ => (None, Some("CPU")),
    }
}

fn rgb_f32(rgb: u32) -> (f32, f32, f32) {
    (
        ((rgb >> 16) & 0xFF) as f32 / 255.0,
        ((rgb >> 8) & 0xFF) as f32 / 255.0,
        (rgb & 0xFF) as f32 / 255.0,
    )
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_scene_gl(
    gl: &GlFns,
    plot: &CalcPlot,
    view: PlotViewState,
    palette: PlotPalette,
    w: u32,
    h: u32,
    stroke_scale: f32,
    snap: Option<&PlotSnap>,
) {
    unsafe {
        let (br, bg, bb) = rgb_f32(palette.bg);
        (gl.glViewport)(0, 0, w as c_int, h as c_int);
        (gl.glClearColor)(br, bg, bb, 1.0);
        (gl.glClear)(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);

        (gl.glEnable)(GL_BLEND);
        (gl.glBlendFunc)(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
        (gl.glEnable)(GL_LINE_SMOOTH);
        (gl.glHint)(GL_LINE_SMOOTH_HINT, GL_NICEST);

        (gl.glMatrixMode)(GL_PROJECTION);
        (gl.glLoadIdentity)();
        (gl.glOrtho)(0.0, w as f64, h as f64, 0.0, -2.0, 2.0);
        (gl.glMatrixMode)(GL_MODELVIEW);
        (gl.glLoadIdentity)();

        if plot.kind == CalcPlotKind::Surface3D
            && let Some(surf) = &plot.surface
        {
            (gl.glEnable)(GL_DEPTH_TEST);
            let z_span = (surf.z_max - surf.z_min).max(1e-9);
            let (cols, rows) = (surf.cols, surf.rows);
            let wf = w as f32;
            let hf = h as f32;
            (gl.glBegin)(GL_TRIANGLES);
            for r in 0..rows.saturating_sub(1) {
                let ny0 = (r as f64 / (rows - 1) as f64) * 2.0 - 1.0;
                let ny1 = ((r + 1) as f64 / (rows - 1) as f64) * 2.0 - 1.0;
                for c in 0..cols.saturating_sub(1) {
                    let (Some(z00), Some(z10), Some(z11), Some(z01)) = (
                        surf.heights[r * cols + c],
                        surf.heights[r * cols + c + 1],
                        surf.heights[(r + 1) * cols + c + 1],
                        surf.heights[(r + 1) * cols + c],
                    ) else {
                        continue;
                    };
                    let nx0 = (c as f64 / (cols - 1) as f64) * 2.0 - 1.0;
                    let nx1 = ((c + 1) as f64 / (cols - 1) as f64) * 2.0 - 1.0;
                    let nz = |z: f64| ((z - surf.z_min) / z_span * 1.8 - 0.9).clamp(-1.05, 1.05);
                    let vz = [nz(z00), nz(z10), nz(z11), nz(z01)];
                    let p0 = project_3d(nx0, ny0, vz[0], view, wf, hf);
                    let p1 = project_3d(nx1, ny0, vz[1], view, wf, hf);
                    let p2 = project_3d(nx1, ny1, vz[2], view, wf, hf);
                    let p3 = project_3d(nx0, ny1, vz[3], view, wf, hf);
                    let ux = nx1 - nx0;
                    let uz = vz[1] - vz[0];
                    let vy = ny1 - ny0;
                    let vz_d = vz[3] - vz[0];
                    let nnx = -uz * vy;
                    let nny = -ux * vz_d;
                    let nnz = ux * vy;
                    let nlen = (nnx * nnx + nny * nny + nnz * nnz).sqrt().max(1e-9);
                    let dot = ((nnx * 0.48 + nny * -0.36 + nnz * 0.80) / nlen).abs();
                    let light = (0.34 + 0.66 * dot) as f32;
                    let t = ((z00 + z10 + z11 + z01) * 0.25 - surf.z_min) / z_span;
                    let base = if t < 0.5 {
                        rgy_launcher::plot_render::lerp_rgb(
                            palette.series[2],
                            palette.series[1],
                            (t * 2.0) as f32,
                        )
                    } else {
                        rgy_launcher::plot_render::lerp_rgb(
                            palette.series[1],
                            palette.series[0],
                            ((t - 0.5) * 2.0) as f32,
                        )
                    };
                    let fill = rgy_launcher::plot_render::shade_rgb(base, light);
                    let (fr, fg, fb) = rgb_f32(fill);
                    (gl.glColor4f)(fr, fg, fb, 1.0);
                    let d = |v: f32| (v * 0.3).clamp(-1.5, 1.5);
                    (gl.glVertex3f)(p0.x, p0.y, d(p0.depth));
                    (gl.glVertex3f)(p1.x, p1.y, d(p1.depth));
                    (gl.glVertex3f)(p2.x, p2.y, d(p2.depth));
                    (gl.glVertex3f)(p0.x, p0.y, d(p0.depth));
                    (gl.glVertex3f)(p2.x, p2.y, d(p2.depth));
                    (gl.glVertex3f)(p3.x, p3.y, d(p3.depth));
                }
            }
            (gl.glEnd)();
            (gl.glDisable)(GL_DEPTH_TEST);
        } else {
            (gl.glDisable)(GL_DEPTH_TEST);
            let (x_min, x_max, y_min, y_max) = plot.view_bounds(view);
            if x_min < x_max && y_min < y_max {
                let wf = (w - 1) as f64;
                let hf = (h - 1) as f64;
                let to_px = |x: f64, y: f64| -> (f32, f32) {
                    (
                        (((x - x_min) / (x_max - x_min)) * wf) as f32,
                        (((y_max - y) / (y_max - y_min)) * hf) as f32,
                    )
                };
                let (gr, gg, gb) = rgb_f32(palette.grid);
                (gl.glLineWidth)(1.0);
                (gl.glColor4f)(gr, gg, gb, 0.9);
                (gl.glBegin)(GL_LINES);
                for (xv, _) in nice_ticks(x_min, x_max, 6, plot.prefer_pi_ticks) {
                    let (sx, _) = to_px(xv, y_min);
                    (gl.glVertex3f)(sx, 0.0, 0.0);
                    (gl.glVertex3f)(sx, h as f32, 0.0);
                }
                for (yv, _) in nice_ticks(y_min, y_max, 5, false) {
                    let (_, sy) = to_px(x_min, yv);
                    (gl.glVertex3f)(0.0, sy, 0.0);
                    (gl.glVertex3f)(w as f32, sy, 0.0);
                }
                (gl.glEnd)();
                let (ar, ag, ab) = rgb_f32(palette.axis);
                (gl.glColor4f)(ar, ag, ab, 1.0);
                (gl.glBegin)(GL_LINES);
                if y_min <= 0.0 && y_max >= 0.0 {
                    let (_, ay) = to_px(x_min, 0.0);
                    (gl.glVertex3f)(0.0, ay, 0.0);
                    (gl.glVertex3f)(w as f32, ay, 0.0);
                }
                if x_min <= 0.0 && x_max >= 0.0 {
                    let (ax, _) = to_px(0.0, y_min);
                    (gl.glVertex3f)(ax, 0.0, 0.0);
                    (gl.glVertex3f)(ax, h as f32, 0.0);
                }
                (gl.glEnd)();
                (gl.glLineWidth)((1.8 * stroke_scale).clamp(1.2, 4.0));
                for (si, series) in plot.series.iter().enumerate() {
                    let (sr, sg, sb) = rgb_f32(palette.series[si % palette.series.len()]);
                    (gl.glColor4f)(sr, sg, sb, 1.0);
                    let mut in_strip = false;
                    let mut prev: Option<(f64, f64)> = None;
                    for pt in &series.points {
                        let Some((x, yv)) = *pt else {
                            if in_strip {
                                (gl.glEnd)();
                                in_strip = false;
                            }
                            prev = None;
                            continue;
                        };
                        if !x.is_finite() || !yv.is_finite() {
                            if in_strip {
                                (gl.glEnd)();
                                in_strip = false;
                            }
                            prev = None;
                            continue;
                        }
                        if let Some(lp) = prev
                            && plot.kind == CalcPlotKind::Cartesian
                            && CalcPlot::is_asymptote_break(lp, (x, yv), y_min, y_max)
                            && in_strip
                        {
                            (gl.glEnd)();
                            in_strip = false;
                        }
                        if !in_strip {
                            (gl.glBegin)(GL_LINE_STRIP);
                            in_strip = true;
                        }
                        let (sx, sy) = to_px(x, yv);
                        (gl.glVertex3f)(sx, sy, 0.0);
                        prev = Some((x, yv));
                    }
                    if in_strip {
                        (gl.glEnd)();
                    }
                }
                if let Some(sn) = snap
                    && let Some(slope) = sn.slope
                    && slope.is_finite()
                {
                    let (dr, dg, db) = rgb_f32(palette.dim);
                    (gl.glLineWidth)(1.1);
                    (gl.glColor4f)(dr, dg, db, 0.8);
                    let span_x = (x_max - x_min) * 0.14;
                    let p0 = to_px(sn.x - span_x, sn.y - slope * span_x);
                    let p1 = to_px(sn.x + span_x, sn.y + slope * span_x);
                    (gl.glBegin)(GL_LINES);
                    (gl.glVertex3f)(p0.0, p0.1, 0.0);
                    (gl.glVertex3f)(p1.0, p1.1, 0.0);
                    (gl.glEnd)();
                }
            }
        }

        let (bdr, bdg, bdb) = rgb_f32(palette.border);
        (gl.glDisable)(GL_LINE_SMOOTH);
        (gl.glLineWidth)(1.0);
        (gl.glColor4f)(bdr, bdg, bdb, 1.0);
        (gl.glBegin)(GL_LINES);
        let wf = w as f32 - 0.5;
        let hf = h as f32 - 0.5;
        // Extend to full pixel bounds so OpenGL's diamond-exit rule paints far edges and corners.
        (gl.glVertex3f)(0.0, 0.5, 0.0);
        (gl.glVertex3f)(w as f32, 0.5, 0.0);
        (gl.glVertex3f)(0.0, hf, 0.0);
        (gl.glVertex3f)(w as f32, hf, 0.0);
        (gl.glVertex3f)(0.5, 0.0, 0.0);
        (gl.glVertex3f)(0.5, h as f32, 0.0);
        (gl.glVertex3f)(wf, 0.0, 0.0);
        (gl.glVertex3f)(wf, h as f32, 0.0);
        (gl.glEnd)();
        (gl.glFinish)();
    }
}

/// Flip OpenGL's bottom-up RGBA readback rows into top-down `0xFFRRGGBB` canvas pixels.
fn flip_readback_rows(rgba: &[u8], w: u32, h: u32) -> Vec<u32> {
    let mut pixels = vec![0u32; (w as usize) * (h as usize)];
    for y in 0..h as usize {
        // Flip OpenGL bottom-up origin to top-down canvas coordinates.
        let src_row = (h as usize - 1 - y) * (w as usize) * 4;
        let dst_row = y * (w as usize);
        for x in 0..w as usize {
            let p = src_row + x * 4;
            let r = rgba[p] as u32;
            let g = rgba[p + 1] as u32;
            let b = rgba[p + 2] as u32;
            pixels[dst_row + x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
    }
    pixels
}

fn readback_canvas(gl: &GlFns, w: u32, h: u32) -> PlotCanvas {
    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    unsafe {
        (gl.glPixelStorei)(GL_PACK_ALIGNMENT, 1);
        (gl.glReadPixels)(
            0,
            0,
            w as c_int,
            h as c_int,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            rgba.as_mut_ptr().cast::<c_void>(),
        );
    }
    PlotCanvas {
        width: w,
        height: h,
        pixels: flip_readback_rows(&rgba, w, h),
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
struct PlatformCtx {
    egl_display: *mut c_void,
    egl_surface: *mut c_void,
    egl_context: *mut c_void,
    egl_config: *mut c_void,
    width: u32,
    height: u32,
    egl_make_current:
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> c_int,
    egl_create_pbuffer: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_int) -> *mut c_void,
    egl_destroy_surface: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    gl: GlFns,
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
unsafe impl Send for PlatformCtx {}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl PlatformCtx {
    /// A context current on a surface of `w` x `h`, the size of the first picture.
    fn init(w: u32, h: u32) -> Option<Self> {
        const RTLD_LAZY: c_int = 1;
        unsafe extern "C" {
            fn dlopen(name: *const c_char, mode: c_int) -> *mut c_void;
            fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        }
        unsafe {
            let egl = dlopen(c"libEGL.so.1".as_ptr(), RTLD_LAZY);
            let gl_lib = dlopen(c"libGL.so.1".as_ptr(), RTLD_LAZY);
            if egl.is_null() || gl_lib.is_null() {
                return None;
            }
            let get_egl = |name: &[u8]| -> Option<*mut c_void> {
                let p = dlsym(egl, name.as_ptr().cast::<c_char>());
                (!p.is_null()).then_some(p)
            };
            let egl_get_display: unsafe extern "C" fn(*mut c_void) -> *mut c_void =
                std::mem::transmute(get_egl(b"eglGetDisplay\0")?);
            let egl_initialize: unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int =
                std::mem::transmute(get_egl(b"eglInitialize\0")?);
            let egl_bind_api: unsafe extern "C" fn(c_uint) -> c_int =
                std::mem::transmute(get_egl(b"eglBindAPI\0")?);
            let egl_choose_config: unsafe extern "C" fn(
                *mut c_void,
                *const c_int,
                *mut *mut c_void,
                c_int,
                *mut c_int,
            ) -> c_int = std::mem::transmute(get_egl(b"eglChooseConfig\0")?);
            let egl_create_pbuffer: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                *const c_int,
            ) -> *mut c_void = std::mem::transmute(get_egl(b"eglCreatePbufferSurface\0")?);
            let egl_create_ctx: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *const c_int,
            ) -> *mut c_void = std::mem::transmute(get_egl(b"eglCreateContext\0")?);
            let egl_make_current: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *mut c_void,
            ) -> c_int = std::mem::transmute(get_egl(b"eglMakeCurrent\0")?);
            let egl_get_proc: unsafe extern "C" fn(*const c_char) -> *mut c_void =
                std::mem::transmute(get_egl(b"eglGetProcAddress\0")?);
            let egl_destroy_surface: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int =
                std::mem::transmute(get_egl(b"eglDestroySurface\0")?);

            let try_display = |dpy: *mut c_void| -> Option<Self> {
                if dpy.is_null() {
                    return None;
                }
                let (mut maj, mut min) = (0, 0);
                if egl_initialize(dpy, &mut maj, &mut min) == 0 {
                    return None;
                }
                if egl_bind_api(0x30A2 /* EGL_OPENGL_API */) == 0 {
                    return None;
                }
                let cfg_attrs: [c_int; 15] = [
                    0x3033, 0x0001, // EGL_SURFACE_TYPE, EGL_PBUFFER_BIT
                    0x3040, 0x0008, // EGL_RENDERABLE_TYPE, EGL_OPENGL_BIT
                    0x3024, 8, // RED
                    0x3023, 8, // GREEN
                    0x3022, 8, // BLUE
                    0x3021, 8, // ALPHA
                    0x3025, 16,     // DEPTH
                    0x3038, // EGL_NONE
                ];
                let mut cfg: *mut c_void = std::ptr::null_mut();
                let mut ncfg: c_int = 0;
                if egl_choose_config(dpy, cfg_attrs.as_ptr(), &mut cfg, 1, &mut ncfg) == 0
                    || ncfg < 1
                    || cfg.is_null()
                {
                    return None;
                }
                let pb_attrs: [c_int; 5] = [0x3057, w as c_int, 0x3056, h as c_int, 0x3038];
                let surf = egl_create_pbuffer(dpy, cfg, pb_attrs.as_ptr());
                if surf.is_null() {
                    return None;
                }
                let ctx = egl_create_ctx(dpy, cfg, std::ptr::null_mut(), std::ptr::null());
                if ctx.is_null() {
                    let _ = egl_destroy_surface(dpy, surf);
                    return None;
                }
                if egl_make_current(dpy, surf, surf, ctx) == 0 {
                    let _ = egl_destroy_surface(dpy, surf);
                    return None;
                }
                let gl = GlFns::load(|sym| {
                    let p = dlsym(gl_lib, sym.as_ptr().cast::<c_char>());
                    if !p.is_null() {
                        p
                    } else {
                        egl_get_proc(sym.as_ptr().cast::<c_char>())
                    }
                })?;
                if !gl.renderer_is_hardware() {
                    let _ = egl_make_current(
                        dpy,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                    let _ = egl_destroy_surface(dpy, surf);
                    return None;
                }
                Some(Self {
                    egl_display: dpy,
                    egl_surface: surf,
                    egl_context: ctx,
                    egl_config: cfg,
                    width: w,
                    height: h,
                    egl_make_current,
                    egl_create_pbuffer,
                    egl_destroy_surface,
                    gl,
                })
            };

            // Try EGL_DEFAULT_DISPLAY first; on Wayland / headless Mesa where it fails
            // or falls back to llvmpipe, enumerate DRM/EGL devices directly.
            if let Some(ctx) = try_display(egl_get_display(std::ptr::null_mut())) {
                return Some(ctx);
            }
            let qdevs_p = egl_get_proc(c"eglQueryDevicesEXT".as_ptr());
            let gpd_p = egl_get_proc(c"eglGetPlatformDisplayEXT".as_ptr());
            if !qdevs_p.is_null() && !gpd_p.is_null() {
                let egl_query_devices: unsafe extern "C" fn(
                    c_int,
                    *mut *mut c_void,
                    *mut c_int,
                ) -> c_int = std::mem::transmute(qdevs_p);
                let egl_get_platform_display: unsafe extern "C" fn(
                    c_uint,
                    *mut c_void,
                    *const c_int,
                ) -> *mut c_void = std::mem::transmute(gpd_p);
                let mut devs = [std::ptr::null_mut::<c_void>(); 8];
                let mut ndev: c_int = 0;
                if egl_query_devices(devs.len() as c_int, devs.as_mut_ptr(), &mut ndev) != 0 {
                    for &dev in &devs[..(ndev.max(0) as usize).min(devs.len())] {
                        let dpy = egl_get_platform_display(
                            0x313F, /* EGL_PLATFORM_DEVICE_EXT */
                            dev,
                            std::ptr::null(),
                        );
                        if let Some(ctx) = try_display(dpy) {
                            return Some(ctx);
                        }
                    }
                }
            }
            None
        }
    }

    /// Makes the surface at least `w` x `h`.
    fn ensure_size(&mut self, w: u32, h: u32) -> bool {
        if w <= self.width && h <= self.height {
            return true;
        }
        let (new_w, new_h) = (w.max(self.width), h.max(self.height));
        let attrs: [c_int; 5] = [0x3057, new_w as c_int, 0x3056, new_h as c_int, 0x3038];
        unsafe {
            let fresh =
                (self.egl_create_pbuffer)(self.egl_display, self.egl_config, attrs.as_ptr());
            if fresh.is_null() {
                return false;
            }
            if (self.egl_make_current)(self.egl_display, fresh, fresh, self.egl_context) == 0 {
                (self.egl_destroy_surface)(self.egl_display, fresh);
                return false;
            }
            (self.egl_destroy_surface)(self.egl_display, self.egl_surface);
            self.egl_surface = fresh;
            self.width = new_w;
            self.height = new_h;
            true
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        plot: &CalcPlot,
        view: PlotViewState,
        palette: PlotPalette,
        w: u32,
        h: u32,
        stroke_scale: f32,
        snap: Option<&PlotSnap>,
    ) -> Option<PlotCanvas> {
        unsafe {
            if (self.egl_make_current)(
                self.egl_display,
                self.egl_surface,
                self.egl_surface,
                self.egl_context,
            ) == 0
            {
                return None;
            }
            draw_scene_gl(&self.gl, plot, view, palette, w, h, stroke_scale, snap);
            Some(readback_canvas(&self.gl, w, h))
        }
    }
}

#[cfg(windows)]
struct PlatformCtx {
    hwnd: *mut c_void,
    hdc: *mut c_void,
    hglrc: *mut c_void,
    width: u32,
    height: u32,
    wgl_make_current: unsafe extern "system" fn(*mut c_void, *mut c_void) -> c_int,
    gl: GlFns,
}

#[cfg(windows)]
unsafe impl Send for PlatformCtx {}

#[cfg(windows)]
#[repr(C)]
struct PixelFormatDescriptor {
    n_size: u16,
    n_version: u16,
    dw_flags: u32,
    i_pixel_type: u8,
    c_color_bits: u8,
    c_red_bits: u8,
    c_red_shift: u8,
    c_green_bits: u8,
    c_green_shift: u8,
    c_blue_bits: u8,
    c_blue_shift: u8,
    c_alpha_bits: u8,
    c_alpha_shift: u8,
    c_accum_bits: u8,
    c_accum_red_bits: u8,
    c_accum_green_bits: u8,
    c_accum_blue_bits: u8,
    c_accum_alpha_bits: u8,
    c_depth_bits: u8,
    c_stencil_bits: u8,
    c_aux_buffers: u8,
    i_layer_type: u8,
    b_reserved: u8,
    dw_layer_mask: u32,
    dw_visible_mask: u32,
    dw_damage_mask: u32,
}

#[cfg(windows)]
impl PlatformCtx {
    /// A context current on a hidden window the size of the first picture.
    fn init(w: u32, h: u32) -> Option<Self> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryA(name: *const c_char) -> *mut c_void;
            fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn CreateWindowExA(
                ex_style: u32,
                class_name: *const c_char,
                window_name: *const c_char,
                style: u32,
                x: c_int,
                y: c_int,
                width: c_int,
                height: c_int,
                parent: *mut c_void,
                menu: *mut c_void,
                instance: *mut c_void,
                param: *mut c_void,
            ) -> *mut c_void;
            fn GetDC(hwnd: *mut c_void) -> *mut c_void;
            fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> c_int;
            fn DestroyWindow(hwnd: *mut c_void) -> c_int;
        }
        #[link(name = "gdi32")]
        unsafe extern "system" {
            fn ChoosePixelFormat(hdc: *mut c_void, pfd: *const PixelFormatDescriptor) -> c_int;
            fn SetPixelFormat(
                hdc: *mut c_void,
                format: c_int,
                pfd: *const PixelFormatDescriptor,
            ) -> c_int;
        }
        unsafe {
            let gl_lib = LoadLibraryA(c"opengl32.dll".as_ptr());
            if gl_lib.is_null() {
                return None;
            }
            let hwnd = CreateWindowExA(
                0,
                c"STATIC".as_ptr(),
                c"rgy-plot-gl".as_ptr(),
                0x8000_0000, // WS_POPUP (hidden)
                0,
                0,
                w as c_int,
                h as c_int,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if hwnd.is_null() {
                return None;
            }
            let hdc = GetDC(hwnd);
            if hdc.is_null() {
                DestroyWindow(hwnd);
                return None;
            }
            // The cleanup entry points are fetched before anything can fail past the DC.
            let wgl_make_current: unsafe extern "system" fn(*mut c_void, *mut c_void) -> c_int = {
                let p = GetProcAddress(gl_lib, c"wglMakeCurrent".as_ptr());
                if p.is_null() {
                    ReleaseDC(hwnd, hdc);
                    DestroyWindow(hwnd);
                    return None;
                }
                std::mem::transmute(p)
            };
            let wgl_delete_ctx: Option<unsafe extern "system" fn(*mut c_void) -> c_int> = {
                let p = GetProcAddress(gl_lib, c"wglDeleteContext".as_ptr());
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            // Undo everything acquired so far, in reverse order; only the failure paths below run it.
            let release = |hglrc: *mut c_void| {
                let _ = wgl_make_current(std::ptr::null_mut(), std::ptr::null_mut());
                if !hglrc.is_null()
                    && let Some(delete_ctx) = wgl_delete_ctx
                {
                    let _ = delete_ctx(hglrc);
                }
                ReleaseDC(hwnd, hdc);
                DestroyWindow(hwnd);
            };
            let pfd = PixelFormatDescriptor {
                n_size: std::mem::size_of::<PixelFormatDescriptor>() as u16,
                n_version: 1,
                dw_flags: 0x0000_0004 | 0x0000_0020 | 0x0000_0001, // DRAW_TO_WINDOW | SUPPORT_OPENGL | DOUBLEBUFFER
                i_pixel_type: 0,
                c_color_bits: 32,
                c_red_bits: 0,
                c_red_shift: 0,
                c_green_bits: 0,
                c_green_shift: 0,
                c_blue_bits: 0,
                c_blue_shift: 0,
                c_alpha_bits: 8,
                c_alpha_shift: 0,
                c_accum_bits: 0,
                c_accum_red_bits: 0,
                c_accum_green_bits: 0,
                c_accum_blue_bits: 0,
                c_accum_alpha_bits: 0,
                c_depth_bits: 24,
                c_stencil_bits: 0,
                c_aux_buffers: 0,
                i_layer_type: 0,
                b_reserved: 0,
                dw_layer_mask: 0,
                dw_visible_mask: 0,
                dw_damage_mask: 0,
            };
            let fmt = ChoosePixelFormat(hdc, &pfd);
            if fmt == 0 || SetPixelFormat(hdc, fmt, &pfd) == 0 {
                release(std::ptr::null_mut());
                return None;
            }
            let wgl_create_ctx: unsafe extern "system" fn(*mut c_void) -> *mut c_void = {
                let p = GetProcAddress(gl_lib, c"wglCreateContext".as_ptr());
                if p.is_null() {
                    release(std::ptr::null_mut());
                    return None;
                }
                std::mem::transmute(p)
            };
            let hglrc = wgl_create_ctx(hdc);
            if hglrc.is_null() || wgl_make_current(hdc, hglrc) == 0 {
                release(hglrc);
                return None;
            }
            let Some(gl) = GlFns::load(|sym| GetProcAddress(gl_lib, sym.as_ptr().cast::<c_char>()))
            else {
                release(hglrc);
                return None;
            };
            if !gl.renderer_is_hardware() {
                release(hglrc);
                return None;
            }
            Some(Self {
                hwnd,
                hdc,
                hglrc,
                width: w,
                height: h,
                wgl_make_current,
                gl,
            })
        }
    }

    /// Makes the window behind the picture at least `w` x `h`.
    fn ensure_size(&mut self, w: u32, h: u32) -> bool {
        if w <= self.width && h <= self.height {
            return true;
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SetWindowPos(
                hwnd: *mut c_void,
                after: *mut c_void,
                x: c_int,
                y: c_int,
                width: c_int,
                height: c_int,
                flags: u32,
            ) -> c_int;
        }
        const SWP_NOMOVE: u32 = 0x0002;
        const SWP_NOZORDER: u32 = 0x0004;
        const SWP_NOACTIVATE: u32 = 0x0010;
        let (new_w, new_h) = (w.max(self.width), h.max(self.height));
        let moved = unsafe {
            SetWindowPos(
                self.hwnd,
                std::ptr::null_mut(),
                0,
                0,
                new_w as c_int,
                new_h as c_int,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        if moved == 0 {
            return false;
        }
        self.width = new_w;
        self.height = new_h;
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        plot: &CalcPlot,
        view: PlotViewState,
        palette: PlotPalette,
        w: u32,
        h: u32,
        stroke_scale: f32,
        snap: Option<&PlotSnap>,
    ) -> Option<PlotCanvas> {
        unsafe {
            if (self.wgl_make_current)(self.hdc, self.hglrc) == 0 {
                return None;
            }
            draw_scene_gl(&self.gl, plot, view, palette, w, h, stroke_scale, snap);
            Some(readback_canvas(&self.gl, w, h))
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd", windows)))]
struct PlatformCtx;

#[cfg(not(any(target_os = "linux", target_os = "freebsd", windows)))]
impl PlatformCtx {
    fn init(_w: u32, _h: u32) -> Option<Self> {
        None
    }

    fn ensure_size(&mut self, _w: u32, _h: u32) -> bool {
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        _plot: &CalcPlot,
        _view: PlotViewState,
        _palette: PlotPalette,
        _w: u32,
        _h: u32,
        _stroke_scale: f32,
        _snap: Option<&PlotSnap>,
    ) -> Option<PlotCanvas> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_rows_are_flipped_from_bottom_up_to_top_down_with_each_pixel_untouched() {
        // A 2x3 GL readback: row 0 is the BOTTOM canvas row, each row carries two pixels with distinct R/G/B and a per-pixel alpha the flip...
        let gl_rows_bottom_to_top: [&[u8]; 3] = [
            &[0x70, 0x80, 0x90, 0xAB, 0x71, 0x73, 0x74, 0xCD], // canvas row 2
            &[0x40, 0x50, 0x60, 0xEF, 0x41, 0x43, 0x44, 0x01], // canvas row 1
            &[0x10, 0x20, 0x30, 0x9C, 0x11, 0x13, 0x14, 0x77], // canvas row 0
        ];
        let rgba: Vec<u8> = gl_rows_bottom_to_top.concat();
        assert_eq!(
            flip_readback_rows(&rgba, 2, 3),
            vec![
                0xFF10_2030,
                0xFF11_1314, // top canvas row came from the last GL row
                0xFF40_5060,
                0xFF41_4344, // middle row is its own
                0xFF70_8090,
                0xFF71_7374, // bottom canvas row came from the first GL row
            ]
        );
    }

    #[test]
    fn an_empty_readback_flips_to_an_empty_canvas() {
        assert!(flip_readback_rows(&[], 0, 0).is_empty());
        assert!(flip_readback_rows(&[], 0, 4).is_empty());
        assert!(flip_readback_rows(&[], 4, 0).is_empty());
    }

    #[test]
    fn software_renderer_names_are_refused_and_hardware_names_are_accepted() {
        assert!(!renderer_name_is_hardware("GDI Generic"));
        assert!(!renderer_name_is_hardware("Microsoft Basic Render Driver"));
        assert!(!renderer_name_is_hardware(
            "llvmpipe (LLVM 15.0.7, 256 bits)"
        ));
        assert!(!renderer_name_is_hardware("softpipe"));
        assert!(!renderer_name_is_hardware("Mesa X11 swrast"));
        assert!(renderer_name_is_hardware("NVIDIA GeForce RTX 3080"));
        assert!(renderer_name_is_hardware("AMD Radeon RX 6800 XT"));
        assert!(renderer_name_is_hardware("Intel(R) Iris(R) Xe Graphics"));
    }

    #[test]
    fn rgb_f32_splits_a_colour_into_unit_channels() {
        let (r, g, b) = rgb_f32(0x10_273C);
        assert_eq!(r, 0x10 as f32 / 255.0);
        assert_eq!(g, 0x27 as f32 / 255.0);
        assert_eq!(b, 0x3C as f32 / 255.0);
        assert_eq!(rgb_f32(0x000000), (0.0, 0.0, 0.0));
        assert_eq!(rgb_f32(0xFF_FFFF), (1.0, 1.0, 1.0));
    }

    #[test]
    fn render_if_enabled_without_the_flag_answers_nothing_and_loads_nothing() {
        let plot = CalcPlot {
            kind: CalcPlotKind::Cartesian,
            var: "x".to_string(),
            x_min: -1.0,
            x_max: 1.0,
            y_min: -1.0,
            y_max: 1.0,
            series: Vec::new(),
            surface: None,
            prefer_pi_ticks: false,
        };
        assert_eq!(
            render_if_enabled(
                false,
                &plot,
                PlotViewState::default(),
                PlotPalette::default(),
                64,
                64,
                1.0,
                None,
            ),
            (None, None)
        );
    }

    #[test]
    fn the_picture_is_the_canvas_s_size_or_there_is_no_picture() {
        // The painter places a GPU frame only in the size of the canvas it painted, so the size asked for is the size answered and nothing...
        assert_eq!(gpu_size(8, 8), Some((8, 8)));
        assert_eq!(gpu_size(1024, 640), Some((1024, 640)));
        assert_eq!(
            gpu_size(1800, 960),
            Some((1800, 960)),
            "the canvas a window on a 200 % monitor asks for"
        );
        assert_eq!(gpu_size(MAX_GPU_W, MAX_GPU_H), Some((MAX_GPU_W, MAX_GPU_H)));
        assert_eq!(gpu_size(7, 100), None, "too small to draw in");
        assert_eq!(gpu_size(100, 0), None);
        assert_eq!(
            gpu_size(MAX_GPU_W + 1, 100),
            None,
            "past what the GPU draws for"
        );
        assert_eq!(gpu_size(100, MAX_GPU_H + 1), None);
    }

    /// The frame's border reaches its far edges and its far corner: the picture was drawn across the whole canvas, not in a corner of a...
    fn border_reaches_the_far_edges(frame: &PlotCanvas, palette: &PlotPalette) -> bool {
        let (w, h) = (frame.width as usize, frame.height as usize);
        let background = 0xFF00_0000 | (palette.bg & 0x00FF_FFFF);
        let at = |x: usize, y: usize| frame.pixels.get(y * w + x) == Some(&background);
        !at(w - 1, 0) && !at(0, h - 1) && !at(w - 1, h - 1)
    }

    #[test]
    #[ignore = "needs a hardware GL renderer; --ignored --nocapture says what this machine has"]
    fn a_hardware_gpu_answers_a_picture_in_the_size_it_was_asked_for() {
        let sheet = rgy_launcher::evaluate_calc_sheet("plot(sin(x))").expect("sheet");
        let plot = sheet.plot.expect("the sheet carries a plot");
        let palette = PlotPalette::default();
        let ask = |w: u32, h: u32| {
            render_if_enabled(
                true,
                &plot,
                PlotViewState::default(),
                palette,
                w,
                h,
                1.0,
                None,
            )
        };
        let (first, said) = ask(1200, 700);
        let Some(frame) = first else {
            eprintln!("no hardware GL renderer on this machine: {said:?}");
            return;
        };
        assert_eq!(said, Some("GPU"));
        assert_eq!((frame.width, frame.height), (1200, 700));
        assert!(border_reaches_the_far_edges(&frame, &palette));
        #[cfg(any(target_os = "linux", target_os = "freebsd", windows))]
        let renderer = match &*GPU.lock().expect("the GPU's lock") {
            GpuState::Ready(ctx) => ctx.gl.renderer_name(),
            _ => None,
        };
        #[cfg(not(any(target_os = "linux", target_os = "freebsd", windows)))]
        let renderer: Option<String> = None;
        eprintln!("GL renderer: {renderer:?}; drew 1200x700");

        // A larger picture grows the surface behind it, and is whole.
        let (grown, _) = ask(1400, 900);
        let grown = grown.expect("the GPU answered before and answers again");
        assert_eq!((grown.width, grown.height), (1400, 900));
        assert!(border_reaches_the_far_edges(&grown, &palette));

        // A smaller one is its own size, still.
        let (small, _) = ask(300, 200);
        let small = small.expect("the GPU answers");
        assert_eq!((small.width, small.height), (300, 200));
        assert!(border_reaches_the_far_edges(&small, &palette));

        // And what the GPU will not draw for is nobody's picture.
        let (none, said) = ask(MAX_GPU_W + 1, 100);
        assert!(none.is_none());
        assert_eq!(said, Some("CPU"));
    }
}
