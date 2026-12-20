//! Native high-resolution terminal graphics (Sixel for Foot/WezTerm/xterm and
//! Kitty Graphics Protocol for Ghostty/Kitty/WezTerm) with exact cell pixel sizing,
//! adaptive 256-color median-cut Sixel encoding, and flicker-free overlay diffing.

use crate::artifacts::DecodedImage;
use base64::Engine as _;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier},
};
use std::collections::{HashMap, VecDeque};
use std::io::Write as _;

const MAX_ENCODED_CACHE: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum GraphicsProtocol {
    Kitty,
    Sixel,
    HalfBlock,
}

impl GraphicsProtocol {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Kitty => "kitty-gfx",
            Self::Sixel => "sixel",
            Self::HalfBlock => "half-block",
        }
    }

    pub(crate) fn is_native(self) -> bool {
        matches!(self, Self::Kitty | Self::Sixel)
    }
}

/// Physical pixel dimensions of a single terminal character cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CellMetrics {
    pub(crate) cell_w: u16,
    pub(crate) cell_h: u16,
}

impl Default for CellMetrics {
    fn default() -> Self {
        Self {
            cell_w: 9,
            cell_h: 18,
        }
    }
}

/// Query exact terminal cell pixel dimensions via `TIOCGWINSZ` on Unix.
pub(crate) fn query_cell_metrics() -> CellMetrics {
    #[cfg(unix)]
    {
        let mut ws = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `ioctl(STDOUT_FILENO, TIOCGWINSZ, &mut ws)` writes only to `ws`.
        let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
        if rc == 0 && ws.ws_col > 0 && ws.ws_row > 0 && ws.ws_xpixel > 0 && ws.ws_ypixel > 0 {
            let cw = (ws.ws_xpixel / ws.ws_col).clamp(4, 48);
            let ch = (ws.ws_ypixel / ws.ws_row).clamp(8, 96);
            return CellMetrics {
                cell_w: cw,
                cell_h: ch,
            };
        }
    }
    CellMetrics::default()
}

/// Detect the best graphics protocol from environment and optional DA1/Kitty probe.
pub(crate) fn detect_graphics_protocol(no_color: bool) -> GraphicsProtocol {
    if no_color {
        return GraphicsProtocol::HalfBlock;
    }
    if let Ok(override_val) = std::env::var("MODESTY_TUI_GRAPHICS") {
        match override_val.trim().to_ascii_lowercase().as_str() {
            "kitty" => return GraphicsProtocol::Kitty,
            "sixel" => return GraphicsProtocol::Sixel,
            "halfblock" | "half" | "blocks" | "off" => return GraphicsProtocol::HalfBlock,
            _ => {}
        }
    }

    let term = std::env::var("TERM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let term_prog = std::env::var("TERM_PROGRAM")
        .unwrap_or_default()
        .to_ascii_lowercase();

    if std::env::var_os("KITTY_WINDOW_ID").is_some()
        || term.contains("kitty")
        || term.contains("ghostty")
        || term_prog.contains("ghostty")
        || term_prog.contains("wezterm")
    {
        return GraphicsProtocol::Kitty;
    }

    if term.contains("foot")
        || term.contains("sixel")
        || term.contains("mlterm")
        || term.contains("yaft")
        || term.contains("contour")
    {
        return GraphicsProtocol::Sixel;
    }

    // Active terminal capability probe (called before the crossterm input thread starts)
    if let Some(probed) = probe_terminal_capabilities() {
        return probed;
    }

    GraphicsProtocol::HalfBlock
}

/// Send a fast non-blocking Kitty Graphics query + Primary Device Attributes (DA1) query
/// on raw stdout/stdin (80ms timeout) to detect Sixel (attribute 4) or Kitty support even
/// when TERM is generic (e.g., `xterm-256color`).
fn probe_terminal_capabilities() -> Option<GraphicsProtocol> {
    #[cfg(unix)]
    {
        use std::io::Read as _;
        let mut out = std::io::stdout();
        // Query Kitty graphics (id=31) followed by DA1 (`CSI c`)
        let query = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";
        if out.write_all(query).is_err() || out.flush().is_err() {
            return None;
        }

        let mut resp = Vec::with_capacity(128);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(80);
        let mut pfd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut stdin = std::io::stdin();
        let mut tmp = [0u8; 64];

        while std::time::Instant::now() < deadline {
            let rem_ms = deadline
                .saturating_duration_since(std::time::Instant::now())
                .as_millis()
                .min(80) as i32;
            // SAFETY: polling STDIN_FILENO with valid single pollfd struct.
            let ready = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
            if ready <= 0 {
                break;
            }
            match stdin.read(&mut tmp) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    resp.extend_from_slice(&tmp[..n]);
                    // DA1 ends with 'c' after CSI ?
                    if resp.contains(&b'c') && resp.windows(2).any(|w| w == b"\x1b[") {
                        break;
                    }
                }
            }
        }

        let text = String::from_utf8_lossy(&resp);
        if text.contains("_Gi=31;OK") {
            return Some(GraphicsProtocol::Kitty);
        }
        // Check DA1 parameters (`\x1b[?62;4;22c`) for attribute `4` (Sixel).
        if let Some(pos) = text.find("\x1b[?") {
            let tail = &text[pos + 3..];
            if let Some(c_pos) = tail.find('c') {
                let params = &tail[..c_pos];
                if params.split(';').any(|p| p == "4") {
                    return Some(GraphicsProtocol::Sixel);
                }
            }
        }
        None
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Crop rectangle in source image pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PixelCrop {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

/// One native image placement requested for the current frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImageOverlay {
    pub(crate) artifact_id: String,
    pub(crate) rect: Rect,
    pub(crate) crop: PixelCrop,
    pub(crate) target_px_w: u32,
    pub(crate) target_px_h: u32,
    pub(crate) bg_rgb: (u8, u8, u8),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EncodedCacheKey {
    artifact_id: String,
    crop: PixelCrop,
    target_px_w: u32,
    target_px_h: u32,
    bg_rgb: (u8, u8, u8),
    protocol: GraphicsProtocol,
}

/// One OSC 8 terminal hyperlink overlay for a visible URL or file path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HyperlinkOverlay {
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) text: String,
    pub(crate) url: String,
    pub(crate) fg: Color,
    pub(crate) bg: Color,
}

/// Persistent overlay manager owned by the TUI loop to diff image placements,
/// clean up uncovered Foot Sixel pixels without full-screen flicker, emit OSC 8 links,
/// and cache encoded payloads.
pub(crate) struct GraphicsOverlayManager {
    pub(crate) protocol: GraphicsProtocol,
    pub(crate) metrics: CellMetrics,
    last_overlays: Vec<ImageOverlay>,
    last_links: Vec<HyperlinkOverlay>,
    encoded_cache: HashMap<EncodedCacheKey, Vec<u8>>,
    encoded_lru: VecDeque<EncodedCacheKey>,
}

impl GraphicsOverlayManager {
    pub(crate) fn new(protocol: GraphicsProtocol, metrics: CellMetrics) -> Self {
        Self {
            protocol,
            metrics,
            last_overlays: Vec::new(),
            last_links: Vec::new(),
            encoded_cache: HashMap::new(),
            encoded_lru: VecDeque::new(),
        }
    }

    pub(crate) fn refresh_metrics(&mut self) {
        self.metrics = query_cell_metrics();
        self.last_overlays.clear();
        self.last_links.clear();
    }

    /// Emit OSC 8 clickable hyperlinks over visible URLs in the transcript.
    pub(crate) fn flush_hyperlinks(&mut self, desired: Vec<HyperlinkOverlay>) {
        if desired == self.last_links {
            return;
        }
        if !desired.is_empty() {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(b"\x1b7");
            for link in &desired {
                let _ = write!(out, "\x1b[{};{}H\x1b[0m\x1b[4m", link.y + 1, link.x + 1);
                write_ansi_color(&mut out, link.fg, true);
                write_ansi_color(&mut out, link.bg, false);
                let _ = write!(
                    out,
                    "\x1b]8;;{}\x07{}\x1b]8;;\x07\x1b[0m",
                    link.url, link.text
                );
            }
            let _ = out.write_all(b"\x1b8");
            let _ = out.flush();
        }
        self.last_links = desired;
    }

    /// Synchronize native terminal image overlays immediately after `terminal.draw(...)`.
    pub(crate) fn flush_overlays(
        &mut self,
        desired: Vec<ImageOverlay>,
        images: &HashMap<String, crate::artifacts::PixelStatus>,
        modal_images: Option<&HashMap<String, crate::artifacts::PixelStatus>>,
        buf: &Buffer,
    ) {
        if !self.protocol.is_native() {
            return;
        }
        if desired == self.last_overlays {
            return;
        }

        let mut out = std::io::stdout().lock();
        // Save hardware cursor position (DECSC) so prompt cursor stays untouched.
        let _ = out.write_all(b"\x1b7");

        match self.protocol {
            GraphicsProtocol::Kitty => {
                // Delete all previous Kitty placements cleanly, then emit active ones.
                let _ = out.write_all(b"\x1b_Ga=d,d=A,q=2\x1b\\");
                for ov in &desired {
                    if let Some(img) = lookup_ready_image(&ov.artifact_id, images, modal_images) {
                        let payload = self.get_or_encode(ov, img);
                        let _ = write!(out, "\x1b[{};{}H", ov.rect.y + 1, ov.rect.x + 1);
                        let _ = out.write_all(&payload);
                    }
                }
            }
            GraphicsProtocol::Sixel => {
                // Erase stale Sixel pixels ONLY in previously occupied rects that are no longer
                // identically covered, by replaying Ratatui's current buffer cells for those regions.
                let mut erased_any = false;
                for prev in &self.last_overlays {
                    if !desired.contains(prev) {
                        replay_buffer_rect(&mut out, buf, prev.rect, &desired);
                        erased_any = true;
                    }
                }
                for ov in &desired {
                    let unchanged = !erased_any && self.last_overlays.contains(ov);
                    if unchanged {
                        continue;
                    }
                    if let Some(img) = lookup_ready_image(&ov.artifact_id, images, modal_images) {
                        let payload = self.get_or_encode(ov, img);
                        let _ = write!(out, "\x1b[{};{}H", ov.rect.y + 1, ov.rect.x + 1);
                        let _ = out.write_all(&payload);
                    }
                }
            }
            GraphicsProtocol::HalfBlock => {}
        }

        // Restore hardware cursor position (DECRC).
        let _ = out.write_all(b"\x1b8");
        let _ = out.flush();
        self.last_overlays = desired;
    }

    fn get_or_encode(&mut self, ov: &ImageOverlay, img: &DecodedImage) -> Vec<u8> {
        let key = EncodedCacheKey {
            artifact_id: ov.artifact_id.clone(),
            crop: ov.crop,
            target_px_w: ov.target_px_w,
            target_px_h: ov.target_px_h,
            bg_rgb: ov.bg_rgb,
            protocol: self.protocol,
        };
        if let Some(cached) = self.encoded_cache.get(&key) {
            return cached.clone();
        }
        let rgb = resample_crop_rgb(img, ov.crop, ov.target_px_w, ov.target_px_h, ov.bg_rgb);
        let encoded = match self.protocol {
            GraphicsProtocol::Sixel => encode_sixel(&rgb, ov.target_px_w, ov.target_px_h),
            GraphicsProtocol::Kitty => encode_kitty_png(
                &rgb,
                ov.target_px_w,
                ov.target_px_h,
                ov.rect.width,
                ov.rect.height,
            ),
            GraphicsProtocol::HalfBlock => Vec::new(),
        };

        self.encoded_lru.retain(|k| k != &key);
        self.encoded_lru.push_back(key.clone());
        self.encoded_cache.insert(key, encoded.clone());
        while self.encoded_lru.len() > MAX_ENCODED_CACHE {
            if let Some(evicted) = self.encoded_lru.pop_front() {
                self.encoded_cache.remove(&evicted);
            }
        }
        encoded
    }
}

fn lookup_ready_image<'a>(
    id: &str,
    inline: &'a HashMap<String, crate::artifacts::PixelStatus>,
    modal: Option<&'a HashMap<String, crate::artifacts::PixelStatus>>,
) -> Option<&'a DecodedImage> {
    if let Some(m) = modal {
        if let Some(crate::artifacts::PixelStatus::Ready(img)) = m.get(id) {
            return Some(img);
        }
    }
    if let Some(crate::artifacts::PixelStatus::Ready(img)) = inline.get(id) {
        return Some(img);
    }
    None
}

/// Replay Ratatui's buffer cells for `rect` (skipping cells covered by `active_overlays`)
/// to cleanly erase leftover Foot Sixel graphics without full-screen flicker.
fn replay_buffer_rect(
    out: &mut impl std::io::Write,
    buf: &Buffer,
    rect: Rect,
    active_overlays: &[ImageOverlay],
) {
    let bounds = buf.area;
    let clipped = rect.intersection(bounds);
    for y in clipped.top()..clipped.bottom() {
        for x in clipped.left()..clipped.right() {
            let covered = active_overlays.iter().any(|ov| {
                x >= ov.rect.left()
                    && x < ov.rect.right()
                    && y >= ov.rect.top()
                    && y < ov.rect.bottom()
            });
            if covered {
                continue;
            }
            let cell = &buf[(x, y)];
            let _ = write!(out, "\x1b[{};{}H\x1b[0m", y + 1, x + 1);
            write_ansi_color(out, cell.fg, true);
            write_ansi_color(out, cell.bg, false);
            if cell.modifier.contains(Modifier::BOLD) {
                let _ = out.write_all(b"\x1b[1m");
            }
            if cell.modifier.contains(Modifier::ITALIC) {
                let _ = out.write_all(b"\x1b[3m");
            }
            let sym = cell.symbol();
            if sym.is_empty() {
                let _ = out.write_all(b" ");
            } else {
                let _ = out.write_all(sym.as_bytes());
            }
        }
    }
    let _ = out.write_all(b"\x1b[0m");
}

fn write_ansi_color(out: &mut impl std::io::Write, color: Color, fg: bool) {
    match color {
        Color::Rgb(r, g, b) => {
            let code = if fg { 38 } else { 48 };
            let _ = write!(out, "\x1b[{code};2;{r};{g};{b}m");
        }
        Color::Indexed(idx) => {
            let code = if fg { 38 } else { 48 };
            let _ = write!(out, "\x1b[{code};5;{idx}m");
        }
        _ => {}
    }
}

/// Compute cell dimensions `(cols, rows)` and target pixel dimensions `(px_w, px_h)`
/// that fit an image cleanly inside `(max_cols, max_rows)` preserving aspect ratio.
pub(crate) fn fit_image_cells(
    img_w: u32,
    img_h: u32,
    max_cols: usize,
    max_rows: usize,
    metrics: CellMetrics,
) -> (usize, usize, u32, u32) {
    if img_w == 0 || img_h == 0 || max_cols == 0 || max_rows == 0 {
        return (1, 1, 1, 1);
    }
    let cw = metrics.cell_w.max(1) as f64;
    let ch = metrics.cell_h.max(1) as f64;
    let max_px_w = max_cols as f64 * cw;
    let max_px_h = max_rows as f64 * ch;
    let iw = img_w as f64;
    let ih = img_h as f64;
    // Allow scaling up to fit (capped at 2x so tiny icons don't become blurry giants).
    let scale = (max_px_w / iw).min(max_px_h / ih).min(2.0);
    let px_w = ((iw * scale).round() as u32).max(1);
    let px_h = ((ih * scale).round() as u32).max(1);
    let cols = ((px_w as f64 / cw).ceil() as usize).clamp(1, max_cols);
    let rows = ((px_h as f64 / ch).ceil() as usize).clamp(1, max_rows);
    (cols, rows, px_w, px_h)
}

/// Area-averaged box/bilinear resample of `crop` from `img` into tightly packed RGB8
/// of size `dst_w * dst_h * 3`, compositing alpha over `bg`.
pub(crate) fn resample_crop_rgb(
    img: &DecodedImage,
    crop: PixelCrop,
    dst_w: u32,
    dst_h: u32,
    bg: (u8, u8, u8),
) -> Vec<u8> {
    let dw = dst_w.max(1) as usize;
    let dh = dst_h.max(1) as usize;
    let mut out = vec![0u8; dw * dh * 3];
    if img.width == 0 || img.height == 0 || crop.w == 0 || crop.h == 0 {
        return out;
    }

    let stride = img.width as usize;
    let cx = (crop.x as usize).min(img.width.saturating_sub(1) as usize);
    let cy = (crop.y as usize).min(img.height.saturating_sub(1) as usize);
    let cw = (crop.w as usize).min(img.width as usize - cx).max(1);
    let ch = (crop.h as usize).min(img.height as usize - cy).max(1);

    for dy in 0..dh {
        let sy0 = cy + (dy * ch) / dh;
        let sy1 = (cy + ((dy + 1) * ch) / dh).max(sy0 + 1).min(cy + ch);
        let step_y = ((sy1 - sy0) / 3).max(1);

        for dx in 0..dw {
            let sx0 = cx + (dx * cw) / dw;
            let sx1 = (cx + ((dx + 1) * cw) / dw).max(sx0 + 1).min(cx + cw);
            let step_x = ((sx1 - sx0) / 3).max(1);

            let mut r_acc = 0u64;
            let mut g_acc = 0u64;
            let mut b_acc = 0u64;
            let mut count = 0u64;

            let mut y = sy0;
            while y < sy1 {
                let mut x = sx0;
                while x < sx1 {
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

            let oidx = (dy * dw + dx) * 3;
            let (r, g, b) = match (
                r_acc.checked_div(count),
                g_acc.checked_div(count),
                b_acc.checked_div(count),
            ) {
                (Some(r), Some(g), Some(b)) => (r as u8, g as u8, b as u8),
                _ => bg,
            };
            out[oidx] = r;
            out[oidx + 1] = g;
            out[oidx + 2] = b;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Adaptive 256-Color Median-Cut Sixel Encoder (Pure Rust)
// ---------------------------------------------------------------------------

/// Encode tightly packed RGB8 pixels into a standards-compliant RLE Sixel sequence.
pub(crate) fn encode_sixel(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgb.len() < w * h * 3 {
        return Vec::new();
    }

    let palette = build_median_cut_palette(rgb, 256);
    let pal_len = palette.len();
    if pal_len == 0 {
        return Vec::new();
    }

    // 5-bit-per-channel direct lookup table (32x32x32 = 32768 entries) for O(1) pixel mapping.
    let mut lut = vec![u16::MAX; 32 * 32 * 32];
    let mut indices = vec![0u8; w * h];
    for (i, px) in rgb.as_chunks::<3>().0.iter().take(w * h).enumerate() {
        let key = (((px[0] as usize) >> 3) << 10)
            | (((px[1] as usize) >> 3) << 5)
            | ((px[2] as usize) >> 3);
        let mapped = lut[key];
        let pal_idx = if mapped != u16::MAX {
            mapped as u8
        } else {
            let best = nearest_palette_color(&palette, px[0], px[1], px[2]);
            lut[key] = best as u16;
            best
        };
        indices[i] = pal_idx;
    }

    let mut out = Vec::with_capacity(w * h / 2 + 4096);
    // DCS P1=0 (aspect 2:1 ignored when raster attrs given), P2=1 (preserve bg), P3=0
    let _ = write!(out, "\x1bP0;1;0q\"1;1;{w};{h}");

    // Emit color registers (`#<idx>;2;<r%>;<g%>;<b%>`, values 0..=100)
    for (idx, &(r, g, b)) in palette.iter().enumerate() {
        let rp = (r as u32 * 100 + 127) / 255;
        let gp = (g as u32 * 100 + 127) / 255;
        let bp = (b as u32 * 100 + 127) / 255;
        let _ = write!(out, "#{idx};2;{rp};{gp};{bp}");
    }

    // Reusable per-band scratch buffers
    let mut color_used = vec![false; pal_len];
    let mut active_colors: Vec<usize> = Vec::with_capacity(pal_len);
    let mut band_bits = vec![0u8; w];

    let mut y = 0usize;
    while y < h {
        let band_h = (h - y).min(6);
        color_used.fill(false);
        active_colors.clear();

        for row in 0..band_h {
            let row_off = (y + row) * w;
            for &c in &indices[row_off..row_off + w] {
                let ci = c as usize;
                if !color_used[ci] {
                    color_used[ci] = true;
                    active_colors.push(ci);
                }
            }
        }

        for (ci_pos, &color_idx) in active_colors.iter().enumerate() {
            if ci_pos > 0 {
                out.push(b'$'); // graphics carriage return (same band)
            }
            let _ = write!(out, "#{color_idx}");

            band_bits.fill(0);
            let target = color_idx as u8;
            let mut last_nonzero = 0usize;
            for row in 0..band_h {
                let bit = 1u8 << row;
                let row_off = (y + row) * w;
                for x in 0..w {
                    if indices[row_off + x] == target {
                        band_bits[x] |= bit;
                        if x + 1 > last_nonzero {
                            last_nonzero = x + 1;
                        }
                    }
                }
            }

            // RLE encode `band_bits[..last_nonzero]`
            let mut x = 0usize;
            while x < last_nonzero {
                let val = band_bits[x];
                let mut run = 1usize;
                while x + run < last_nonzero && band_bits[x + run] == val {
                    run += 1;
                }
                let ch = val + 63;
                if run >= 4 {
                    let _ = write!(out, "!{run}");
                    out.push(ch);
                } else {
                    for _ in 0..run {
                        out.push(ch);
                    }
                }
                x += run;
            }
        }

        y += 6;
        if y < h {
            out.push(b'-'); // graphics newline (advance 6 pixel rows)
        }
    }

    out.extend_from_slice(b"\x1b\\");
    out
}

fn build_median_cut_palette(rgb: &[u8], max_colors: usize) -> Vec<(u8, u8, u8)> {
    // Quantize pixels into a compact 5-bit RGB histogram so median-cut runs in O(unique buckets).
    let mut hist: HashMap<u16, (u64, u64, u64, u64)> = HashMap::new();
    let total_px = rgb.len() / 3;
    let stride = (total_px / 65_536).max(1);
    for px in rgb.as_chunks::<3>().0.iter().step_by(stride) {
        let key =
            (((px[0] as u16) >> 3) << 10) | (((px[1] as u16) >> 3) << 5) | ((px[2] as u16) >> 3);
        let entry = hist.entry(key).or_insert((0, 0, 0, 0));
        entry.0 += px[0] as u64;
        entry.1 += px[1] as u64;
        entry.2 += px[2] as u64;
        entry.3 += 1;
    }

    let mut samples: Vec<(u8, u8, u8, u64)> = hist
        .into_values()
        .filter_map(|(r, g, b, c)| {
            Some((
                r.checked_div(c)? as u8,
                g.checked_div(c)? as u8,
                b.checked_div(c)? as u8,
                c,
            ))
        })
        .collect();

    if samples.is_empty() {
        return vec![(0, 0, 0)];
    }
    if samples.len() <= max_colors {
        return samples.into_iter().map(|(r, g, b, _)| (r, g, b)).collect();
    }

    let mut boxes: Vec<Vec<(u8, u8, u8, u64)>> = vec![std::mem::take(&mut samples)];
    while boxes.len() < max_colors {
        // Pick the box with the largest channel spread (weighted by having > 1 entries).
        let best_idx = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.len() > 1)
            .max_by_key(|(_, b)| box_spread(b).0)
            .map(|(i, _)| i);
        let Some(idx) = best_idx else {
            break;
        };
        let mut bx = boxes.swap_remove(idx);
        let (spread, channel) = box_spread(&bx);
        if spread == 0 {
            boxes.push(bx);
            break;
        }
        bx.sort_unstable_by_key(|p| match channel {
            0 => p.0,
            1 => p.1,
            _ => p.2,
        });
        let total_w: u64 = bx.iter().map(|p| p.3).sum();
        let half_w = total_w / 2;
        let mut acc = 0u64;
        let mut split = bx.len() / 2;
        for (i, p) in bx.iter().enumerate() {
            acc += p.3;
            if acc >= half_w {
                split = (i + 1).clamp(1, bx.len() - 1);
                break;
            }
        }
        let right = bx.split_off(split);
        boxes.push(bx);
        boxes.push(right);
    }

    boxes
        .into_iter()
        .filter_map(|bx| {
            let mut r = 0u64;
            let mut g = 0u64;
            let mut b = 0u64;
            let mut w = 0u64;
            for (pr, pg, pb, pw) in bx {
                r += pr as u64 * pw;
                g += pg as u64 * pw;
                b += pb as u64 * pw;
                w += pw;
            }
            Some((
                r.checked_div(w)? as u8,
                g.checked_div(w)? as u8,
                b.checked_div(w)? as u8,
            ))
        })
        .collect()
}

fn box_spread(bx: &[(u8, u8, u8, u64)]) -> (u8, u8) {
    let (mut rmin, mut rmax) = (255u8, 0u8);
    let (mut gmin, mut gmax) = (255u8, 0u8);
    let (mut bmin, mut bmax) = (255u8, 0u8);
    for &(r, g, b, _) in bx {
        rmin = rmin.min(r);
        rmax = rmax.max(r);
        gmin = gmin.min(g);
        gmax = gmax.max(g);
        bmin = bmin.min(b);
        bmax = bmax.max(b);
    }
    let dr = rmax - rmin;
    let dg = gmax - gmin;
    let db = bmax - bmin;
    if dg >= dr && dg >= db {
        (dg, 1)
    } else if dr >= db {
        (dr, 0)
    } else {
        (db, 2)
    }
}

fn nearest_palette_color(palette: &[(u8, u8, u8)], r: u8, g: u8, b: u8) -> u8 {
    let mut best_idx = 0usize;
    let mut best_dist = u32::MAX;
    for (i, &(pr, pg, pb)) in palette.iter().enumerate() {
        let dr = r as i32 - pr as i32;
        let dg = g as i32 - pg as i32;
        let db = b as i32 - pb as i32;
        // Perceptually weighted Euclidean distance (green weighted highest)
        let dist = (dr * dr * 2 + dg * dg * 4 + db * db) as u32;
        if dist < best_dist {
            best_dist = dist;
            best_idx = i;
            if dist == 0 {
                break;
            }
        }
    }
    best_idx as u8
}

// ---------------------------------------------------------------------------
// Kitty Graphics Protocol PNG Encoder (Ghostty / Kitty / WezTerm)
// ---------------------------------------------------------------------------

/// Encode tightly packed RGB8 pixels as a chunked Kitty Graphics Protocol PNG transmission.
pub(crate) fn encode_kitty_png(
    rgb: &[u8],
    width: u32,
    height: u32,
    cols: u16,
    rows: u16,
) -> Vec<u8> {
    if width == 0 || height == 0 || cols == 0 || rows == 0 {
        return Vec::new();
    }
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, width, height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let Ok(mut writer) = enc.write_header() else {
            return Vec::new();
        };
        if writer.write_image_data(rgb).is_err() {
            return Vec::new();
        }
    }

    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    let chunk_size = 4096usize;
    let mut out = Vec::with_capacity(b64.len() + 256);
    let bytes = b64.as_bytes();
    let mut offset = 0usize;
    let mut first = true;
    while offset < bytes.len() {
        let end = (offset + chunk_size).min(bytes.len());
        let more = usize::from(end < bytes.len());
        if first {
            let _ = write!(out, "\x1b_Ga=T,f=100,c={cols},r={rows},C=1,q=2,m={more};");
            first = false;
        } else {
            let _ = write!(out, "\x1b_Gm={more},q=2;");
        }
        out.extend_from_slice(&bytes[offset..end]);
        out.extend_from_slice(b"\x1b\\");
        offset = end;
    }
    out
}
