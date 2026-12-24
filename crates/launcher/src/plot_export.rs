// SPDX-License-Identifier: AGPL-3.0-only

//! Zero-dependency `#![no_std]` SVG and PNG exporters for CAS plots.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::calc::math;
use crate::cas_extras::{CalcPlot, CalcPlotKind, PlotViewState, nice_ticks};
use crate::cas_skin::{crc32, deflate_raw};
use crate::plot_render::{PlotPalette, lerp_rgb, project_3d, render_plot_canvas, shade_rgb};

#[inline]
fn hex_rgb(c: u32) -> String {
    format!("#{:06x}", c & 0x00FF_FFFF)
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Export a [`CalcPlot`] as standalone vector SVG using the active CAS theme palette.
pub fn export_plot_svg(
    plot: &CalcPlot,
    view: PlotViewState,
    palette: PlotPalette,
    width: u32,
    height: u32,
) -> String {
    let w = width.max(160);
    let h = height.max(120);
    let pad_l = 48.0f64;
    let pad_r = 18.0f64;
    let pad_t = 32.0f64;
    let pad_b = 28.0f64;
    let pw = (w as f64 - pad_l - pad_r).max(40.0);
    let ph = (h as f64 - pad_t - pad_b).max(40.0);

    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n\
         <rect width=\"{w}\" height=\"{h}\" fill=\"{}\" rx=\"6\"/>\n\
         <defs><clipPath id=\"plotClip\"><rect x=\"{pad_l:.1}\" y=\"{pad_t:.1}\" width=\"{pw:.1}\" height=\"{ph:.1}\"/></clipPath></defs>\n",
        hex_rgb(palette.bg)
    );

    if plot.kind == CalcPlotKind::Surface3D
        && let Some(surf) = &plot.surface
    {
        svg.push_str(&format!(
            "<text x=\"{pad_l:.1}\" y=\"20\" fill=\"{}\" font-family=\"monospace\" font-size=\"12\">plot3d({})</text>\n",
            hex_rgb(palette.text),
            xml_escape(&surf.label)
        ));
        let z_span = (surf.z_max - surf.z_min).max(1e-9);
        struct Poly {
            depth: f32,
            body: String,
        }
        let mut polys = Vec::new();
        for r in 0..surf.rows.saturating_sub(1) {
            let ny0 = (r as f64 / (surf.rows - 1) as f64) * 2.0 - 1.0;
            let ny1 = ((r + 1) as f64 / (surf.rows - 1) as f64) * 2.0 - 1.0;
            for c in 0..surf.cols.saturating_sub(1) {
                let (Some(z00), Some(z10), Some(z11), Some(z01)) = (
                    surf.heights[r * surf.cols + c],
                    surf.heights[r * surf.cols + c + 1],
                    surf.heights[(r + 1) * surf.cols + c + 1],
                    surf.heights[(r + 1) * surf.cols + c],
                ) else {
                    continue;
                };
                let nx0 = (c as f64 / (surf.cols - 1) as f64) * 2.0 - 1.0;
                let nx1 = ((c + 1) as f64 / (surf.cols - 1) as f64) * 2.0 - 1.0;
                let nz = |z: f64| ((z - surf.z_min) / z_span * 1.8 - 0.9).clamp(-1.05, 1.05);
                let vz = [nz(z00), nz(z10), nz(z11), nz(z01)];
                let p0 = project_3d(nx0, ny0, vz[0], view, pw as f32, ph as f32);
                let p1 = project_3d(nx1, ny0, vz[1], view, pw as f32, ph as f32);
                let p2 = project_3d(nx1, ny1, vz[2], view, pw as f32, ph as f32);
                let p3 = project_3d(nx0, ny1, vz[3], view, pw as f32, ph as f32);
                let ux = nx1 - nx0;
                let uz = vz[1] - vz[0];
                let vy = ny1 - ny0;
                let vz_d = vz[3] - vz[0];
                let nnx = -uz * vy;
                let nny = uz * 0.0 - ux * vz_d;
                let nnz = ux * vy;
                let nlen = math::sqrt(nnx * nnx + nny * nny + nnz * nnz).max(1e-9);
                let dot = ((nnx * 0.48 + nny * -0.36 + nnz * 0.80) / nlen).abs();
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
                let body = format!(
                    "<polygon points=\"{:.1},{:.1} {:.1},{:.1} {:.1},{:.1} {:.1},{:.1}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"0.6\"/>\n",
                    p0.x as f64 + pad_l,
                    p0.y as f64 + pad_t,
                    p1.x as f64 + pad_l,
                    p1.y as f64 + pad_t,
                    p2.x as f64 + pad_l,
                    p2.y as f64 + pad_t,
                    p3.x as f64 + pad_l,
                    p3.y as f64 + pad_t,
                    hex_rgb(fill),
                    hex_rgb(wire)
                );
                polys.push(Poly {
                    depth: (p0.depth + p1.depth + p2.depth + p3.depth) * 0.25,
                    body,
                });
            }
        }
        polys.sort_by(|a, b| {
            a.depth
                .partial_cmp(&b.depth)
                .unwrap_or(core::cmp::Ordering::Equal)
        });
        svg.push_str("<g clip-path=\"url(#plotClip)\">\n");
        for poly in polys {
            svg.push_str(&poly.body);
        }
        svg.push_str("</g>\n");
        svg.push_str(&format!(
            "<rect x=\"{pad_l:.1}\" y=\"{pad_t:.1}\" width=\"{pw:.1}\" height=\"{ph:.1}\" fill=\"none\" stroke=\"{}\"/>\n</svg>\n",
            hex_rgb(palette.border)
        ));
        return svg;
    }

    // Legend strip above the plot box (zero overlap with curves).
    let mut lx = pad_l;
    for (si, series) in plot.series.iter().enumerate() {
        let col = hex_rgb(palette.series[si % palette.series.len()]);
        svg.push_str(&format!(
            "<line x1=\"{lx:.1}\" y1=\"16\" x2=\"{:.1}\" y2=\"16\" stroke=\"{col}\" stroke-width=\"2.2\" stroke-linecap=\"round\"/>\n\
             <text x=\"{:.1}\" y=\"20\" fill=\"{col}\" font-family=\"monospace\" font-size=\"11\">{}</text>\n",
            lx + 14.0,
            lx + 19.0,
            xml_escape(&series.label)
        ));
        lx += 28.0 + (series.label.chars().count() as f64) * 7.2;
    }

    let (x_min, x_max, y_min, y_max) = plot.view_bounds(view);
    if x_min < x_max && y_min < y_max {
        let sx = |x: f64| pad_l + ((x - x_min) / (x_max - x_min)) * pw;
        let sy = |y: f64| pad_t + ((y_max - y) / (y_max - y_min)) * ph;

        for (xv, lbl) in nice_ticks(x_min, x_max, 7, plot.prefer_pi_ticks) {
            let x = sx(xv);
            svg.push_str(&format!(
                "<line x1=\"{x:.1}\" y1=\"{pad_t:.1}\" x2=\"{x:.1}\" y2=\"{:.1}\" stroke=\"{}\" stroke-width=\"1\"/>\n\
                 <text x=\"{x:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{}\" font-family=\"monospace\" font-size=\"10\">{}</text>\n",
                pad_t + ph,
                hex_rgb(palette.grid),
                pad_t + ph + 16.0,
                hex_rgb(palette.dim),
                xml_escape(&lbl)
            ));
        }
        for (yv, lbl) in nice_ticks(y_min, y_max, 5, false) {
            let y = sy(yv);
            svg.push_str(&format!(
                "<line x1=\"{pad_l:.1}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\" stroke=\"{}\" stroke-width=\"1\"/>\n\
                 <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"{}\" font-family=\"monospace\" font-size=\"10\">{}</text>\n",
                pad_l + pw,
                hex_rgb(palette.grid),
                pad_l - 6.0,
                y + 3.5,
                hex_rgb(palette.dim),
                xml_escape(&lbl)
            ));
        }
        if y_min <= 0.0 && y_max >= 0.0 {
            let ay = sy(0.0);
            svg.push_str(&format!(
                "<line x1=\"{pad_l:.1}\" y1=\"{ay:.1}\" x2=\"{:.1}\" y2=\"{ay:.1}\" stroke=\"{}\" stroke-width=\"1.2\"/>\n",
                pad_l + pw,
                hex_rgb(palette.axis)
            ));
        }
        if x_min <= 0.0 && x_max >= 0.0 {
            let ax = sx(0.0);
            svg.push_str(&format!(
                "<line x1=\"{ax:.1}\" y1=\"{pad_t:.1}\" x2=\"{ax:.1}\" y2=\"{:.1}\" stroke=\"{}\" stroke-width=\"1.2\"/>\n",
                pad_t + ph,
                hex_rgb(palette.axis)
            ));
        }

        svg.push_str("<g clip-path=\"url(#plotClip)\">\n");
        for (si, series) in plot.series.iter().enumerate() {
            let col = hex_rgb(palette.series[si % palette.series.len()]);
            let mut d = String::new();
            let mut prev: Option<(f64, f64)> = None;
            for pt in &series.points {
                let Some((x, y)) = *pt else {
                    prev = None;
                    continue;
                };
                if !x.is_finite() || !y.is_finite() {
                    prev = None;
                    continue;
                }
                let broken = prev.is_none_or(|lp| {
                    plot.kind == CalcPlotKind::Cartesian
                        && CalcPlot::is_asymptote_break(lp, (x, y), y_min, y_max)
                });
                let cmd = if broken { 'M' } else { 'L' };
                d.push_str(&format!("{cmd}{:.2},{:.2} ", sx(x), sy(y)));
                prev = Some((x, y));
            }
            if !d.is_empty() {
                svg.push_str(&format!(
                    "<path d=\"{}\" fill=\"none\" stroke=\"{col}\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>\n",
                    d.trim()
                ));
            }
        }
        svg.push_str("</g>\n");
    }

    svg.push_str(&format!(
        "<rect x=\"{pad_l:.1}\" y=\"{pad_t:.1}\" width=\"{pw:.1}\" height=\"{ph:.1}\" fill=\"none\" stroke=\"{}\"/>\n</svg>\n",
        hex_rgb(palette.border)
    ));
    svg
}

/// Export a [`CalcPlot`] as a valid RGBA8 PNG encoded with pure `#![no_std]` DEFLATE.
pub fn export_plot_png(
    plot: &CalcPlot,
    view: PlotViewState,
    palette: PlotPalette,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let w = width.max(16);
    let h = height.max(16);
    let canvas = render_plot_canvas(plot, view, palette, w, h, 1.35, None);
    encode_argb_png(&canvas.pixels, w, h)
}

/// Encode `0xAARRGGBB` pixel rows into a Windows `CF_DIB` block (`BITMAPINFOHEADER` + bottom-up BGRA).
pub fn encode_dib_bottom_up(pixels: &[u32], width: u32, height: u32) -> Vec<u8> {
    let pixel_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    let mut out = Vec::with_capacity(40 + pixel_bytes);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(height as i32).to_le_bytes()); // positive = bottom-up DIB
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    for y in (0..height as usize).rev() {
        let row = &pixels[y * width as usize..(y + 1) * width as usize];
        for &argb in row {
            out.extend_from_slice(&argb.to_le_bytes()); // [B, G, R, A]
        }
    }
    out
}

/// Encode `0xAARRGGBB` pixel rows into a valid RGBA8 PNG stream.
pub fn encode_argb_png(pixels: &[u32], width: u32, height: u32) -> Vec<u8> {
    let mut raw = Vec::with_capacity((height as usize) * (1 + width as usize * 4));
    for y in 0..height {
        raw.push(0u8);
        let row = &pixels[(y * width) as usize..((y + 1) * width) as usize];
        for &argb in row {
            raw.push(((argb >> 16) & 0xFF) as u8);
            raw.push(((argb >> 8) & 0xFF) as u8);
            raw.push((argb & 0xFF) as u8);
            raw.push(((argb >> 24) & 0xFF) as u8);
        }
    }
    let deflated = deflate_raw(&raw);
    let mut zlib = Vec::with_capacity(deflated.len() + 6);
    zlib.extend_from_slice(&[0x78, 0x9c]);
    zlib.extend_from_slice(&deflated);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = Vec::with_capacity(zlib.len() + 64);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    write_chunk(&mut out, b"IHDR", &ihdr);
    write_chunk(&mut out, b"IDAT", &zlib);
    write_chunk(&mut out, b"IEND", &[]);
    out
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in bytes {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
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
    fn svg_and_png_exporters_emit_valid_formats() {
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
        let (plot, _) = plotted_call("plot(tan(x), -3, 3)", &env);
        let svg = export_plot_svg(
            &plot,
            PlotViewState::default(),
            PlotPalette::default(),
            640,
            320,
        );
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("<path d="));
        assert!(svg.trim_end().ends_with("</svg>"));

        let png = export_plot_png(
            &plot,
            PlotViewState::default(),
            PlotPalette::default(),
            120,
            80,
        );
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        assert!(png.windows(4).any(|w| w == b"IHDR"));
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert!(png.windows(4).any(|w| w == b"IEND"));

        let canvas = render_plot_canvas(
            &plot,
            PlotViewState::default(),
            PlotPalette::default(),
            8,
            6,
            1.0,
            None,
        );
        let dib = encode_dib_bottom_up(&canvas.pixels, 8, 6);
        assert_eq!(dib.len(), 40 + 8 * 6 * 4);
        assert_eq!(u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]), 40);
        assert_eq!(i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]), 8);
        assert_eq!(i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]), 6);
    }

    #[test]
    fn the_png_the_exporter_writes_is_the_picture_the_loader_reads_back() {
        use crate::icons::decode_png_rgba;
        let rgba = |pixels: &[u32]| -> Vec<u8> {
            pixels
                .iter()
                .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8])
                .collect()
        };
        // A picture whose channels differ from one another and from their neighbours, with an alpha that is not opaque.
        let (width, height) = (40u32, 24u32);
        let pixels: Vec<u32> = (0..width * height)
            .map(|i| {
                let x = i % width;
                let y = i / width;
                ((x * 7 % 256) << 24)
                    | ((y * 10 + 3) << 16)
                    | ((x * 6 + 1) << 8)
                    | ((x + y) * 3 % 256)
            })
            .collect();
        let png = encode_argb_png(&pixels, width, height);
        let read = decode_png_rgba(&png).expect("the loader reads what the exporter wrote");
        assert_eq!((read.width, read.height), (width, height));
        assert_eq!(read.bytes, rgba(&pixels));
        // A file cut off inside its image data is not a picture.
        assert!(decode_png_rgba(&png[..png.len() / 2]).is_none());

        // And the export of a plot is the picture the painter paints for it.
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
        let (plot, _) = plotted_call("plot(tan(x), -3, 3)", &env);
        let view = PlotViewState::default();
        let palette = PlotPalette::default();
        let png = export_plot_png(&plot, view, palette, 120, 80);
        let read = decode_png_rgba(&png).expect("the loader reads the export");
        assert_eq!((read.width, read.height), (120, 80));
        let canvas = render_plot_canvas(&plot, view, palette, 120, 80, 1.35, None);
        assert_eq!(read.bytes, rgba(&canvas.pixels));
    }
}
