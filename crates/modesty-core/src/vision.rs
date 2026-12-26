//! Pictures on disk: what kind they are, and making them small enough for a model.

use std::path::Path;

/// The largest picture that is opened at all. The engine has the same limit.
const MAX_PICTURE_BYTES: u64 = 20 * 1024 * 1024;
/// Up to this size a picture is sent as it is.
const MAX_INLINE_BYTES: usize = 700_000;

/// The Python that runs small helper scripts.
pub fn resolve_python_binary() -> String {
    if cfg!(windows) {
        "python".to_string()
    } else if Path::new("/usr/bin/python3").is_file() {
        "/usr/bin/python3".to_string()
    } else {
        "python3".to_string()
    }
}

/// What kind of picture a file is, going by its first bytes and not by its name.
pub(crate) fn picture_kind(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if head.starts_with(b"\xff\xd8\xff") {
        Some("jpeg")
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("gif")
    } else if head.starts_with(b"BM") && head.get(6..10) == Some(&[0; 4]) {
        Some("bmp")
    } else {
        None
    }
}

/// [`picture_kind`] of the regular file at `path`, and its size.
pub(crate) fn picture_file(path: &Path) -> std::io::Result<(Option<&'static str>, u64)> {
    use std::io::Read as _;
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut head = Vec::with_capacity(16);
    std::fs::File::open(path)?.take(16).read_to_end(&mut head)?;
    Ok((picture_kind(&head), meta.len()))
}

/// Check that `path` is a picture that can be shown, and return its kind and size.
pub(crate) fn check_picture(path: &Path) -> Result<(&'static str, u64), String> {
    let shown = path.display();
    let (kind, len) = picture_file(path).map_err(|e| format!("cannot open {shown}: {e}"))?;
    let kind =
        kind.ok_or_else(|| format!("{shown} is not a png, jpeg, webp, gif or bmp picture"))?;
    if len > MAX_PICTURE_BYTES {
        return Err(format!(
            "{shown} is larger than {} MB",
            MAX_PICTURE_BYTES / (1024 * 1024)
        ));
    }
    Ok((kind, len))
}

/// The picture at `path` as a data URL. Large ones, and kinds that not every model reads, are
/// turned into a smaller JPEG if Pillow is there to do it.
pub(crate) fn load_picture(path: &Path) -> Result<String, String> {
    use base64::Engine as _;
    let (kind, _) = check_picture(path)?;
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let common = matches!(kind, "png" | "jpeg" | "webp");
    let small = common && bytes.len() <= MAX_INLINE_BYTES;
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let original = format!("data:image/{kind};base64,{encoded}");
    if small {
        return Ok(original);
    }
    Ok(match shrink_picture(path) {
        Some(smaller) if !common || smaller.len() < original.len() => smaller,
        _ => original,
    })
}

/// Scale the picture at `path` down to at most 1568 pixels a side with Pillow, and return it as
/// a JPEG data URL. `None` if Python or Pillow is missing, or the picture cannot be read.
pub fn shrink_picture(path: &Path) -> Option<String> {
    let py_script = r#"
import base64, io, sys
from PIL import Image, ImageOps
Image.MAX_IMAGE_PIXELS = 40_000_000
p = sys.argv[1]
with Image.open(p) as im:
    im = ImageOps.exif_transpose(im)
    if im.mode not in ("RGB", "L"):
        im = im.convert("RGB")
    im.thumbnail((1568, 1568), Image.Resampling.LANCZOS)
    buf = io.BytesIO()
    im.save(buf, format="JPEG", quality=82, optimize=True)
    sys.stdout.write("data:image/jpeg;base64," + base64.b64encode(buf.getvalue()).decode("ascii"))
"#;
    let Ok(mut child) = std::process::Command::new(resolve_python_binary())
        .arg("-I")
        .arg("-c")
        .arg(py_script)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return None;
    };
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || -> Vec<u8> {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(s) = stdout {
            let _ = s.take(10 * 1024 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut succeeded = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                succeeded = status.success();
                break;
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let out_bytes = reader.join().unwrap_or_default();
    if succeeded {
        if let Ok(s) = String::from_utf8(out_bytes) {
            let trimmed = s.trim();
            if trimmed.starts_with("data:image/") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_known_by_its_content() {
        for (head, want) in [
            (&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], Some("png")),
            (b"\xff\xd8\xff\xe0\0\x10JFIF", Some("jpeg")),
            (b"RIFF\x24\0\0\0WEBPVP8 ", Some("webp")),
            (b"GIF89a\x01\0\x01\0", Some("gif")),
            (b"BM\x46\0\0\0\0\0\0\0\x36\0\0\0", Some("bmp")),
            // Text that only starts like one.
            (b"BMW drives past.", None),
            (b"RIFF\x24\0\0\0WAVEfmt ", None),
            (b"<svg xmlns=", None),
            (b"", None),
        ] {
            assert_eq!(picture_kind(head), want, "{head:?}");
        }
    }

    #[test]
    fn only_pictures_within_the_size_limit_are_opened() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let png = file("no_extension", b"\x89PNG\r\n\x1a\n1234");
        assert_eq!(check_picture(&png), Ok(("png", 12)));
        assert!(load_picture(&png)
            .unwrap()
            .starts_with("data:image/png;base64,iVBOR"));
        let text = check_picture(&file("fake.png", b"hello")).unwrap_err();
        assert!(text.contains("is not a png"), "{text}");
        let folder = check_picture(dir.path()).unwrap_err();
        assert!(folder.contains("not a regular file"), "{folder}");
        assert!(check_picture(&dir.path().join("gone.png")).is_err());

        let big = dir.path().join("big.png");
        std::fs::write(&big, b"\x89PNG\r\n\x1a\n").unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&big).unwrap();
        f.set_len(MAX_PICTURE_BYTES + 1).unwrap();
        assert!(check_picture(&big).unwrap_err().contains("larger than 20"));
    }

    /// A broken picture cannot be made smaller, so it is sent as it is.
    #[test]
    fn a_large_picture_that_cannot_be_shrunk_is_still_sent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.png");
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(MAX_INLINE_BYTES + 1, 7);
        std::fs::write(&path, &bytes).unwrap();
        let url = load_picture(&path).unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(url.len() > MAX_INLINE_BYTES);
    }
}
