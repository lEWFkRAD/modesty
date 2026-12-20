//! Clipboard image paste (`Ctrl+V`) and local image attachments for multimodal turns.

use crate::artifacts::render_pixel::decode_png_bytes;
use crate::artifacts::{
    artifact_stable_id, classify_path_kind, expand_tilde_path, ArtifactKind, DecodedImage,
};
use base64::Engine as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAX_CLIPBOARD_IMAGE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct PendingImageAttachment {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) data_url: String,
    pub(crate) decoded: DecodedImage,
    pub(crate) saved_path: Option<PathBuf>,
}

/// Capture an image from the system clipboard (`wl-paste` on Wayland, `xclip` on X11, `pngpaste` on macOS).
pub(crate) fn paste_image_from_clipboard(seq: u32) -> Result<PendingImageAttachment, String> {
    let raw_png = read_clipboard_png_bytes()?;
    if raw_png.is_empty() {
        return Err("Clipboard does not contain an image".to_string());
    }
    if raw_png.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err("Clipboard image exceeds 16 MiB limit".to_string());
    }
    let decoded = decode_png_bytes(&raw_png, "clipboard")?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw_png);
    let data_url = format!("data:image/png;base64,{b64}");

    // Save a temp file so the sent message can also display the thumbnail cleanly inline.
    let saved_path = save_clipboard_png(&raw_png, seq);
    let key = saved_path
        .as_ref()
        .map(|p| format!("file:{}", p.display()))
        .unwrap_or_else(|| format!("clip:{seq}:{}", raw_png.len()));
    let id = artifact_stable_id(ArtifactKind::Image, &key);

    Ok(PendingImageAttachment {
        id,
        label: format!("Image #{seq} ({}x{})", decoded.width, decoded.height),
        data_url,
        decoded,
        saved_path,
    })
}

/// Load a local image file (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`, `.bmp`) as a vision attachment.
pub(crate) fn load_image_attachment_from_path(
    raw_path: &Path,
) -> Result<PendingImageAttachment, String> {
    let path = expand_tilde_path(raw_path);
    if !path.is_file() {
        return Err(format!("Image file not found: {}", path.display()));
    }
    if classify_path_kind(&path) != ArtifactKind::Image {
        return Err(format!("Not a supported image file: {}", path.display()));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let png_bytes = if ext == "png" {
        std::fs::read(&path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?
    } else {
        convert_file_to_png_sync(&path)?
    };
    if png_bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err("Image exceeds 16 MiB attachment limit".to_string());
    }
    let decoded = decode_png_bytes(&png_bytes, "local-image")?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    let data_url = format!("data:image/png;base64,{b64}");
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image.png")
        .to_string();
    let id = artifact_stable_id(ArtifactKind::Image, &format!("file:{}", path.display()));

    Ok(PendingImageAttachment {
        id,
        label: format!("{fname} ({}x{})", decoded.width, decoded.height),
        data_url,
        decoded,
        saved_path: Some(path),
    })
}

fn read_clipboard_png_bytes() -> Result<Vec<u8>, String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(bytes) = run_capture("pngpaste", &["-"]) {
            return Ok(bytes);
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            if let Some(bytes) = run_capture("wl-paste", &["--no-newline", "--type", "image/png"]) {
                return Ok(bytes);
            }
        }
        if let Some(bytes) = run_capture(
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        ) {
            return Ok(bytes);
        }
    }
    Err("No PNG image in clipboard (copy a screenshot first, or use /attach <path>)".to_string())
}

fn run_capture(bin: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

fn convert_file_to_png_sync(path: &Path) -> Result<Vec<u8>, String> {
    let tmp = tempfile::tempdir().map_err(|e| format!("Temp dir error: {e}"))?;
    let out_png = tmp.path().join("attach.png");
    let src = format!("{}[0]", path.display());
    let dst = format!("png:{}", out_png.display());
    for bin in ["magick", "convert"] {
        let ok = Command::new(bin)
            .args([&src, &dst])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok && out_png.is_file() {
            return std::fs::read(&out_png).map_err(|e| format!("Read converted PNG failed: {e}"));
        }
    }
    Err("Install ImageMagick `magick` to attach non-PNG images".to_string())
}

fn save_clipboard_png(bytes: &[u8], seq: u32) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("modesty-tui-clips");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("clip-{}-{seq}.png", std::process::id()));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

/// Detect whether pasted text is a single local image file path (e.g. from drag-and-drop).
pub(crate) fn detect_dropped_image_path(text: &str) -> Option<PathBuf> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    let unquoted = trimmed
        .strip_prefix("file://")
        .unwrap_or(trimmed)
        .trim_matches(|c| c == '\'' || c == '"');
    let p = expand_tilde_path(Path::new(unquoted));
    (p.is_file() && classify_path_kind(&p) == ArtifactKind::Image).then_some(p)
}
