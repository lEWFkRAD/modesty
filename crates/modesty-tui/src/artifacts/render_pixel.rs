//! Async rasterization (HTML -> headless Chromium, SVG/Mermaid -> rsvg-convert, Images -> PNG)
//! and crisp 24-bit half-block (`▀`) terminal pixel canvas rendering with zoom and pan.

use crate::artifacts::render_diagram::{chart_to_svg, math_to_svg, mermaid_to_svg};
use crate::artifacts::{ArtifactItem, ArtifactKind, DecodedImage};
use crate::{rgb_of, Palette};
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use std::io::Cursor;
use std::time::Duration;
use tokio::process::Command;

const MAX_DECODED_PIXELS: u64 = 4096 * 4096;
const RASTER_TIMEOUT: Duration = Duration::from_secs(12);

/// Decode PNG bytes into a normalized RGBA8 `DecodedImage`.
pub(crate) fn decode_png_bytes(bytes: &[u8], backend_label: &str) -> Result<DecodedImage, String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG header decode failed: {e}"))?;
    let info = reader.info();
    let width = info.width;
    let height = info.height;
    if width == 0 || height == 0 {
        return Err("PNG has zero dimensions".to_string());
    }
    if (width as u64).saturating_mul(height as u64) > MAX_DECODED_PIXELS {
        return Err(format!(
            "PNG dimensions {width}x{height} exceed safety limit"
        ));
    }
    let buf_size = reader.output_buffer_size();
    let mut buf = vec![0u8; buf_size];
    let out_info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG frame decode failed: {e}"))?;
    let raw = &buf[..out_info.buffer_size()];
    let expected_pixels = (out_info.width as usize).saturating_mul(out_info.height as usize);
    let mut rgba = Vec::with_capacity(expected_pixels.saturating_mul(4));

    match out_info.color_type {
        png::ColorType::Rgba => {
            rgba.extend_from_slice(raw);
        }
        png::ColorType::Rgb => {
            for px in raw.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        other => {
            return Err(format!("Unsupported decoded PNG color type: {other:?}"));
        }
    }

    if rgba.len() < expected_pixels.saturating_mul(4) {
        return Err("Decoded PNG buffer shorter than expected dimensions".to_string());
    }

    Ok(DecodedImage {
        width: out_info.width,
        height: out_info.height,
        rgba,
        backend_label: backend_label.to_string(),
    })
}

/// Rasterize an artifact into a `DecodedImage` asynchronously off the UI thread.
pub(crate) async fn rasterize_artifact(item: ArtifactItem) -> Result<DecodedImage, String> {
    match item.kind {
        ArtifactKind::Image => rasterize_image_file(&item).await,
        ArtifactKind::Svg => rasterize_svg(&item).await,
        ArtifactKind::Mermaid => {
            let svg = mermaid_to_svg(&item.content);
            rasterize_svg_content(&svg, "mermaid+rsvg").await
        }
        ArtifactKind::Chart => {
            let svg = chart_to_svg(&item.content);
            rasterize_svg_content(&svg, "chart+rsvg").await
        }
        ArtifactKind::Math => {
            let svg = math_to_svg(&item.content);
            rasterize_svg_content(&svg, "math+rsvg").await
        }
        ArtifactKind::Html => rasterize_html(&item).await,
        other => Err(format!(
            "Pixel rendering is not used for {} artifacts; use Rendered or Source mode.",
            other.badge()
        )),
    }
}

async fn rasterize_image_file(item: &ArtifactItem) -> Result<DecodedImage, String> {
    let Some(path) = item.file_path.as_deref() else {
        return Err("Image artifact has no file path on disk".to_string());
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "png" {
        let p = path.to_path_buf();
        return tokio::task::spawn_blocking(move || {
            let bytes = std::fs::read(&p).map_err(|e| format!("Failed to read image: {e}"))?;
            decode_png_bytes(&bytes, "native-png")
        })
        .await
        .map_err(|e| format!("PNG decode task failed: {e}"))?;
    }

    let tmp = tempfile::tempdir().map_err(|e| format!("Temp dir error: {e}"))?;
    let out_png = tmp.path().join("converted.png");
    let src_spec = format!("{}[0]", path.display());
    let dst_spec = format!("png:{}", out_png.display());

    // Try ImageMagick `magick`, then legacy `convert`, then Python Pillow.
    let mut converted_by: Option<&str> = None;
    for bin in ["magick", "convert"] {
        if run_tool_with_timeout(bin, &[&src_spec, &dst_spec], &[])
            .await
            .is_ok()
            && out_png.is_file()
        {
            converted_by = Some(bin);
            break;
        }
    }
    if converted_by.is_none() {
        let py_script = "import sys; from PIL import Image; Image.open(sys.argv[1]).convert('RGBA').save(sys.argv[2], 'PNG')";
        let src_s = path.to_string_lossy().to_string();
        let dst_s = out_png.to_string_lossy().to_string();
        if run_tool_with_timeout("python3", &["-c", py_script, &src_s, &dst_s], &[])
            .await
            .is_ok()
            && out_png.is_file()
        {
            converted_by = Some("pillow");
        }
    }

    let Some(backend) = converted_by else {
        return Err(
            "Could not convert image to PNG (install ImageMagick `magick` or Python `Pillow`)."
                .to_string(),
        );
    };
    let bytes = tokio::fs::read(&out_png)
        .await
        .map_err(|e| format!("Failed to read converted PNG: {e}"))?;
    let backend_owned = backend.to_string();
    tokio::task::spawn_blocking(move || decode_png_bytes(&bytes, &backend_owned))
        .await
        .map_err(|e| format!("PNG decode task failed: {e}"))?
}

async fn rasterize_svg(item: &ArtifactItem) -> Result<DecodedImage, String> {
    if !item.content.trim().is_empty() {
        return rasterize_svg_content(&item.content, "rsvg-convert").await;
    }
    if let Some(path) = item.file_path.as_deref() {
        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| format!("Failed to read SVG file: {e}"))?;
        return rasterize_svg_content(&content, "rsvg-convert").await;
    }
    Err("SVG artifact is empty".to_string())
}

async fn rasterize_svg_content(svg: &str, preferred_label: &str) -> Result<DecodedImage, String> {
    let tmp = tempfile::tempdir().map_err(|e| format!("Temp dir error: {e}"))?;
    let in_svg = tmp.path().join("input.svg");
    let out_png = tmp.path().join("output.png");
    tokio::fs::write(&in_svg, svg.as_bytes())
        .await
        .map_err(|e| format!("Failed to stage SVG: {e}"))?;

    let in_s = in_svg.to_string_lossy().to_string();
    let out_s = out_png.to_string_lossy().to_string();

    let mut used_backend = preferred_label.to_string();
    if run_tool_with_timeout("rsvg-convert", &["-w", "1200", &in_s, "-o", &out_s], &[])
        .await
        .is_err()
        || !out_png.is_file()
    {
        let dst_spec = format!("png:{out_s}");
        if run_tool_with_timeout("magick", &["-background", "none", &in_s, &dst_spec], &[])
            .await
            .is_ok()
            && out_png.is_file()
        {
            used_backend = "magick".to_string();
        } else {
            return Err(
                "Could not rasterize SVG (install `rsvg-convert` or `magick`). Press [2] for outline or [3] for source."
                    .to_string(),
            );
        }
    }

    let bytes = tokio::fs::read(&out_png)
        .await
        .map_err(|e| format!("Failed to read rasterized SVG PNG: {e}"))?;
    tokio::task::spawn_blocking(move || decode_png_bytes(&bytes, &used_backend))
        .await
        .map_err(|e| format!("PNG decode task failed: {e}"))?
}

async fn rasterize_html(item: &ArtifactItem) -> Result<DecodedImage, String> {
    let tmp = tempfile::tempdir().map_err(|e| format!("Temp dir error: {e}"))?;
    let cfg_dir = tmp.path().join("xdg-cfg");
    let cache_dir = tmp.path().join("xdg-cache");
    let data_dir = tmp.path().join("chrome-profile");
    tokio::fs::create_dir_all(&cfg_dir)
        .await
        .map_err(|e| format!("Temp dir error: {e}"))?;
    tokio::fs::create_dir_all(&cache_dir)
        .await
        .map_err(|e| format!("Temp dir error: {e}"))?;
    tokio::fs::create_dir_all(&data_dir)
        .await
        .map_err(|e| format!("Temp dir error: {e}"))?;

    let target_html = if let Some(path) = item.file_path.as_deref() {
        if path.is_file() {
            path.to_path_buf()
        } else {
            let p = tmp.path().join("artifact.html");
            tokio::fs::write(&p, wrap_html_for_headless(&item.content))
                .await
                .map_err(|e| format!("Failed to stage HTML: {e}"))?;
            p
        }
    } else {
        let p = tmp.path().join("artifact.html");
        tokio::fs::write(&p, wrap_html_for_headless(&item.content))
            .await
            .map_err(|e| format!("Failed to stage HTML: {e}"))?;
        p
    };

    let out_png = tmp.path().join("screenshot.png");
    let abs_html = target_html.canonicalize().unwrap_or(target_html);
    let file_url = format!("file://{}", abs_html.display());
    let screenshot_arg = format!("--screenshot={}", out_png.display());
    let user_data_arg = format!("--user-data-dir={}", data_dir.display());
    let cfg_s = cfg_dir.to_string_lossy().to_string();
    let cache_s = cache_dir.to_string_lossy().to_string();

    let args = [
        "--headless=new",
        "--disable-gpu",
        "--no-sandbox",
        "--disable-crash-reporter",
        "--disable-breakpad",
        "--disable-dev-shm-usage",
        "--disable-background-networking",
        "--hide-scrollbars",
        "--virtual-time-budget=1500",
        "--window-size=1280,2800",
        &user_data_arg,
        &screenshot_arg,
        &file_url,
    ];
    let envs = [
        ("XDG_CONFIG_HOME", cfg_s.as_str()),
        ("XDG_CACHE_HOME", cache_s.as_str()),
    ];

    let mut used_bin: Option<&str> = None;
    for bin in [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
    ] {
        if run_tool_with_timeout(bin, &args, &envs).await.is_ok() && out_png.is_file() {
            used_bin = Some(bin);
            break;
        }
    }

    let Some(bin_name) = used_bin else {
        return Err(
            "Headless Chromium is unavailable to rasterize HTML. Press [2] for instant HTML Reader or [3] for Source."
                .to_string(),
        );
    };

    let bytes = tokio::fs::read(&out_png)
        .await
        .map_err(|e| format!("Failed to read HTML screenshot: {e}"))?;
    let label = format!("headless-{bin_name}");
    tokio::task::spawn_blocking(move || {
        let img = decode_png_bytes(&bytes, &label)?;
        Ok(trim_trailing_uniform_rows(img, 420, 28))
    })
    .await
    .map_err(|e| format!("PNG decode task failed: {e}"))?
}

/// Trim blank uniform trailing rows from tall headless HTML captures so compact widgets stay
/// tight while long full-page reports keep all of their vertical content.
fn trim_trailing_uniform_rows(
    mut img: DecodedImage,
    min_height: u32,
    bottom_pad: u32,
) -> DecodedImage {
    let w = img.width as usize;
    let h = img.height as usize;
    if w == 0 || h <= min_height as usize || img.rgba.len() < w * h * 4 {
        return img;
    }
    // Sample the bottom-right corner as the page background color.
    let bg_off = ((h - 1) * w + (w - 1)) * 4;
    let bg = [img.rgba[bg_off], img.rgba[bg_off + 1], img.rgba[bg_off + 2]];
    let mut last_content_row = min_height as usize;
    for y in (min_height as usize..h).rev() {
        let row_off = y * w * 4;
        let mut differs = false;
        // Sample every 4th pixel across the row for speed
        let mut x = 0usize;
        while x < w {
            let p = row_off + x * 4;
            let dr = (img.rgba[p] as i16 - bg[0] as i16).abs();
            let dg = (img.rgba[p + 1] as i16 - bg[1] as i16).abs();
            let db = (img.rgba[p + 2] as i16 - bg[2] as i16).abs();
            if dr + dg + db > 14 {
                differs = true;
                break;
            }
            x += 4;
        }
        if differs {
            last_content_row = y + 1;
            break;
        }
    }
    let new_h = (last_content_row as u32)
        .saturating_add(bottom_pad)
        .clamp(min_height, img.height);
    if new_h < img.height {
        img.rgba.truncate((new_h as usize) * w * 4);
        img.height = new_h;
    }
    img
}

fn wrap_html_for_headless(raw: &str) -> Vec<u8> {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("<!doctype") || low.starts_with("<html") {
        trimmed.as_bytes().to_vec()
    } else {
        format!(
            r##"<!doctype html><html><head><meta charset="utf-8"><style>
html,body{{margin:0;padding:24px;background:#16171b;color:#e9e6dd;font-family:system-ui,-apple-system,sans-serif;line-height:1.5;}}
a{{color:#3fbdb6;}}table{{border-collapse:collapse;width:100%;}}th,td{{border:1px solid #3c404d;padding:8px 12px;text-align:left;}}
svg,img,canvas{{max-width:100%;height:auto;}}
</style></head><body>{trimmed}</body></html>"##
        )
        .into_bytes()
    }
}

async fn run_tool_with_timeout(
    bin: &str,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Result<(), String> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("spawn {bin} failed: {e}"))?;
    let output = tokio::time::timeout(RASTER_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("{bin} timed out"))?
        .map_err(|e| format!("{bin} wait failed: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("{bin} exited with {}", output.status))
    }
}

// ---------------------------------------------------------------------------
// Half-Block (`▀`) True-Color Canvas Renderer with Zoom & Pan
// ---------------------------------------------------------------------------

/// Viewport and rendering options for [`render_pixel_canvas`].
pub(crate) struct PixelCanvasView {
    pub(crate) view_cols: usize,
    pub(crate) view_rows: usize,
    pub(crate) zoom_pct: u16,
    pub(crate) scroll_x: usize,
    pub(crate) scroll_y: usize,
    pub(crate) pal: Palette,
    pub(crate) no_color: bool,
}

/// Render a `DecodedImage` into `Vec<Line<'static>>` using Unicode upper half-blocks (`▀`),
/// packing 2 vertical pixels per terminal row with area-averaged sampling and alpha compositing.
///
/// Returns `(lines, max_scroll_x, max_scroll_y)` in cell coordinates.
pub(crate) fn render_pixel_canvas(
    img: &DecodedImage,
    view: PixelCanvasView,
) -> (Vec<Line<'static>>, usize, usize) {
    let PixelCanvasView {
        view_cols,
        view_rows,
        zoom_pct,
        scroll_x,
        scroll_y,
        pal,
        no_color,
    } = view;
    if img.width == 0 || img.height == 0 || view_cols == 0 || view_rows == 0 {
        return (Vec::new(), 0, 0);
    }
    let bg_rgb = rgb_of(pal.bg).unwrap_or((24, 24, 28));

    // Compute target canvas size in pixel-cells (1 col = 1 pixel wide, 1 row = 2 pixels tall).
    let max_px_w = view_cols as f64;
    let max_px_h = (view_rows * 2) as f64;
    let img_w = img.width as f64;
    let img_h = img.height as f64;

    let fit_scale = (max_px_w / img_w).min(max_px_h / img_h);
    let scale = if zoom_pct == 0 {
        fit_scale
    } else {
        fit_scale * (zoom_pct as f64 / 100.0)
    };
    let target_w = ((img_w * scale).round() as usize).max(1);
    let target_h = ((img_h * scale).round() as usize).max(2);
    let target_rows = target_h.div_ceil(2);

    let max_sx = target_w.saturating_sub(view_cols);
    let max_sy = target_rows.saturating_sub(view_rows);
    let sx = scroll_x.min(max_sx);
    let sy = scroll_y.min(max_sy);

    let draw_w = target_w.min(view_cols);
    let draw_rows = target_rows.min(view_rows);
    let left_pad = view_cols.saturating_sub(draw_w) / 2;

    let mut lines = Vec::with_capacity(draw_rows);
    let ascii_ramp = b" .:-=+*#%@";

    for r in 0..draw_rows {
        let mut spans: Vec<Span<'static>> = Vec::with_capacity(draw_w + 1);
        if left_pad > 0 {
            spans.push(Span::raw(" ".repeat(left_pad)));
        }
        let py_top = (sy + r) * 2;
        let py_bot = py_top + 1;

        for c in 0..draw_w {
            let px = sx + c;
            let top = sample_box(img, px, py_top, target_w, target_h, bg_rgb);
            let bot = if py_bot < target_h {
                sample_box(img, px, py_bot, target_w, target_h, bg_rgb)
            } else {
                bg_rgb
            };

            if no_color {
                let lum = ((top.0 as u32 * 299
                    + top.1 as u32 * 587
                    + top.2 as u32 * 114
                    + bot.0 as u32 * 299
                    + bot.1 as u32 * 587
                    + bot.2 as u32 * 114)
                    / 2000) as usize;
                let idx = (lum * (ascii_ramp.len() - 1) / 255).min(ascii_ramp.len() - 1);
                let ch = ascii_ramp[idx] as char;
                spans.push(Span::raw(ch.to_string()));
            } else {
                spans.push(Span::styled(
                    "▀",
                    Style::default()
                        .fg(Color::Rgb(top.0, top.1, top.2))
                        .bg(Color::Rgb(bot.0, bot.1, bot.2)),
                ));
            }
        }
        lines.push(Line::from(spans));
    }

    (lines, max_sx, max_sy)
}

/// Area-averaged box sampler with alpha compositing against `bg`.
fn sample_box(
    img: &DecodedImage,
    tx: usize,
    ty: usize,
    target_w: usize,
    target_h: usize,
    bg: (u8, u8, u8),
) -> (u8, u8, u8) {
    let x0 = (tx * img.width as usize) / target_w;
    let x1 = (((tx + 1) * img.width as usize) / target_w)
        .max(x0 + 1)
        .min(img.width as usize);
    let y0 = (ty * img.height as usize) / target_h;
    let y1 = (((ty + 1) * img.height as usize) / target_h)
        .max(y0 + 1)
        .min(img.height as usize);

    // Cap per-cell sample grid to 4x4 subsamples so huge images stay blazing fast
    let step_x = ((x1 - x0) / 4).max(1);
    let step_y = ((y1 - y0) / 4).max(1);

    let mut r_acc = 0u64;
    let mut g_acc = 0u64;
    let mut b_acc = 0u64;
    let mut count = 0u64;
    let stride = img.width as usize;

    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let idx = (y * stride + x) * 4;
            if idx + 3 < img.rgba.len() {
                let pr = img.rgba[idx] as u64;
                let pg = img.rgba[idx + 1] as u64;
                let pb = img.rgba[idx + 2] as u64;
                let pa = img.rgba[idx + 3] as u64;
                let inv = 255 - pa;
                r_acc += (pr * pa + bg.0 as u64 * inv) / 255;
                g_acc += (pg * pa + bg.1 as u64 * inv) / 255;
                b_acc += (pb * pa + bg.2 as u64 * inv) / 255;
                count += 1;
            }
            x += step_x;
        }
        y += step_y;
    }

    match (
        r_acc.checked_div(count),
        g_acc.checked_div(count),
        b_acc.checked_div(count),
    ) {
        (Some(r), Some(g), Some(b)) => (r as u8, g as u8, b as u8),
        _ => bg,
    }
}
