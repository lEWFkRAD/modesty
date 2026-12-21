use super::*;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

// Walk pinned directories, never resolving a user-controlled symlink.
#[cfg(target_os = "linux")]
fn snapshot(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    };
    let mut dir = std::fs::File::open(if path.is_absolute() { "/" } else { "." }).ok()?;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        let name = match part {
            std::path::Component::Normal(n) => n,
            std::path::Component::RootDir | std::path::Component::CurDir => continue,
            _ => return None,
        };
        let lower = name.to_str()?.to_ascii_lowercase();
        if lower.starts_with('.')
            || lower.contains(['\\', ':'])
            || lower.chars().any(char::is_control)
            || [
                "secret",
                "token",
                "password",
                "credential",
                "id_rsa",
                "private",
                "apikey",
                "api_key",
                "vault",
                "cookie",
                ".pem",
                ".key",
            ]
            .iter()
            .any(|p| lower.contains(p))
        {
            return None;
        }
        let flags = if parts.peek().is_some() {
            libc::O_DIRECTORY
        } else {
            libc::O_NONBLOCK | libc::O_NOCTTY
        };
        dir = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags | libc::O_NOFOLLOW)
            .open(PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(name))
            .ok()?;
    }
    let meta = dir.metadata().ok()?;
    const LIMIT: u64 = 8 << 20;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > LIMIT {
        return None;
    }
    let mut data = Vec::new();
    dir.take(LIMIT + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 != meta.len() {
        return None;
    }
    let lower = String::from_utf8_lossy(&data).to_ascii_lowercase();
    if [
        "private key",
        "password",
        "api_key",
        "apikey",
        "api-key",
        "secret",
        "bearer ",
        "token=",
        "sk-",
        "ghp_",
        "akia",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return None;
    }
    Some(data)
}
#[cfg(not(target_os = "linux"))]
fn snapshot(_: &Path) -> Option<Vec<u8>> {
    None
}

fn outputs(state: &AppState) -> impl Iterator<Item = PathBuf> + '_ {
    state
        .messages
        .iter()
        .flat_map(|m| m.effects.iter())
        .filter(|e| {
            e.ok && matches!(
                e.tool.as_str(),
                "write_file"
                    | "create_file"
                    | "write"
                    | "save_artifact"
                    | "file_attach"
                    | "export_file"
                    | "generate_image"
            )
        })
        .filter_map(|e| {
            let raw = e.detail.as_deref()?.trim();
            let json = serde_json::from_str::<Value>(raw).ok();
            let p = if let Some(obj) = &json {
                obj.get("path")
                    .or_else(|| obj.get("output_path"))?
                    .as_str()?
            } else {
                raw.trim_matches('"')
            };
            Some(expand_tilde_path(Path::new(p)))
        })
}

pub(super) fn discover(state: &AppState) -> impl Iterator<Item = PathBuf> + '_ {
    outputs(state).take(128)
}

// Only successful session effects confer export authority, never assistant prose,
// historical tool requests, arbitrary /view paths or an all-session selection.
pub(crate) fn export(state: &AppState, art: &ArtifactModalState) -> Option<PathBuf> {
    if art.scope_all || state.active_scope.as_ref().is_some_and(|s| s.no_rsi_export) {
        return None;
    }
    let allowed: HashSet<_> = discover(state).collect();
    let mut entries = Vec::new();
    let mut total = 0;
    for path in art
        .all_items
        .iter()
        .filter_map(|it| it.file_path.as_ref())
        .filter(|p| allowed.contains(*p))
    {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "txt"
                | "md"
                | "csv"
                | "pdf"
                | "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "rs"
                | "py"
                | "diff"
                | "svg"
                | "html"
        ) {
            continue;
        }
        let data = snapshot(path)?;
        total += data.len();
        if total > 16 << 20 || entries.len() >= 32 {
            return None;
        }
        let name: String = path
            .file_name()?
            .to_str()?
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || ".-_".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        entries.push((format!("{:02}-{name}", entries.len() + 1), data));
    }
    archive(entries)
}
fn archive(entries: Vec<(String, Vec<u8>)>) -> Option<PathBuf> {
    if entries.is_empty() {
        return None;
    }
    let mut dest = tempfile::Builder::new()
        .prefix("session-")
        .suffix(".zip")
        .tempfile_in(".")
        .ok()?;
    // ZIP32 STORE. Inputs are already bounded and use flat ASCII names.
    use std::io::Seek;
    let mut central = Vec::new();
    let count = u16::try_from(entries.len()).ok()?;
    for (name, data) in entries {
        let pos = u32::try_from(dest.stream_position().ok()?).ok()?;
        let len = u32::try_from(data.len()).ok()?;
        let n = u16::try_from(name.len()).ok()?;
        let mut header = vec![20, 0, 0, 0, 0, 0, 0, 0, 33, 0];
        header.extend(crc32fast::hash(&data).to_le_bytes());
        header.extend(len.to_le_bytes());
        header.extend(len.to_le_bytes());
        header.extend(n.to_le_bytes());
        header.extend([0, 0]);
        dest.write_all(b"PK\x03\x04").ok()?;
        dest.write_all(&header).ok()?;
        dest.write_all(name.as_bytes()).ok()?;
        dest.write_all(&data).ok()?;
        central.extend_from_slice(b"PK\x01\x02\x14\x00");
        central.extend(header);
        central.extend([0; 10]);
        central.extend(pos.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let start = u32::try_from(dest.stream_position().ok()?).ok()?;
    let size = u32::try_from(central.len()).ok()?;
    central.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    central.extend(count.to_le_bytes());
    central.extend(count.to_le_bytes());
    central.extend(size.to_le_bytes());
    central.extend(start.to_le_bytes());
    central.extend([0, 0]);
    dest.write_all(&central).ok()?;
    dest.flush().ok()?;
    Some(dest.keep().ok()?.1)
}

pub(crate) fn pdf(path: &Path) -> Option<String> {
    let data = snapshot(path)?;
    if !data.starts_with(b"%PDF-") {
        return None;
    }
    let mut input = tempfile::tempfile().ok()?;
    input.write_all(&data).ok()?;
    std::io::Seek::rewind(&mut input).ok()?;
    let mut out = tempfile::tempfile().ok()?;
    let status = Command::new("/usr/bin/prlimit")
        .args([
            "--as=536870912",
            "--cpu=2",
            "--fsize=1048576",
            "--",
            "/usr/bin/pdftotext",
            "-layout",
            "-l",
            "64",
            "-",
            "-",
        ])
        .stdin(input)
        .stdout(out.try_clone().ok()?)
        .stderr(Stdio::null())
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    std::io::Seek::rewind(&mut out).ok()?;
    let mut text = String::new();
    out.take(1048576).read_to_string(&mut text).ok()?;
    Some(
        text.trim_end_matches('\x0c')
            .split('\x0c')
            .map(sanitize_terminal_text)
            .collect::<Vec<_>>()
            .join("\x0c"),
    )
}

pub(crate) fn table(text: &str) -> Vec<String> {
    let mut rows = vec![];
    let mut fields = vec![];
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"')
            }
            '"' => quoted = !quoted,
            ',' | '\n' if !quoted => {
                if fields.len() < 64 {
                    fields.push(format!("{field:18}"))
                }
                field.clear();
                if c == '\n' {
                    rows.push(format!("{:>4} │ {}", rows.len() + 1, fields.join(" │ ")));
                    fields.clear();
                    if rows.len() == 1000 {
                        break;
                    }
                }
            }
            '\r' => (),
            _ if field.len() < 18 => field.push(if c == '\n' { '↵' } else { c }),
            _ => (),
        }
    }
    if !fields.is_empty() || !field.is_empty() {
        fields.push(field);
        rows.push(format!("{:>4} │ {}", rows.len() + 1, fields.join(" │ ")))
    }
    rows
}
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn quoted_rows() {
        let rows = table("a,b\n\"x,y\",\"a\nline\"");
        assert_eq!(rows.len(), 2);
        assert!(rows[1].contains("x,y") && rows[1].contains("a↵line"));
    }
    #[test]
    fn guarded_files() {
        let dir = tempfile::Builder::new()
            .prefix("drawer")
            .tempdir_in(".")
            .unwrap();
        let p = dir.path().join("ok.csv");
        std::fs::write(&p, "abc").unwrap();
        assert_eq!(snapshot(&p).unwrap(), b"abc");
        let link = dir.path().join("alias.csv");
        std::os::unix::fs::symlink("ok.csv", &link).unwrap();
        assert!(snapshot(&link).is_none());
        assert!(snapshot(&dir.path().join("../ok.csv")).is_none());
        std::fs::write(&p, "password=bad").unwrap();
        assert!(snapshot(&p).is_none());
    }
    #[test]
    fn zip_roundtrip() {
        let p = archive(vec![("01-data.csv".into(), b"abc".to_vec())]).unwrap();
        let data = std::fs::read(&p).unwrap();
        assert_eq!(&data[0..4], b"PK\x03\x04");
        assert_eq!(&data[41..44], b"abc");
        assert_eq!(&data[44..48], b"PK\x01\x02");
        assert_eq!(&data[data.len() - 22..data.len() - 18], b"PK\x05\x06");
        if cfg!(target_os = "linux") && Path::new("/usr/bin/unzip").exists() {
            let out = Command::new("/usr/bin/unzip")
                .arg("-p")
                .arg(&p)
                .arg("01-data.csv")
                .output()
                .unwrap();
            assert!(out.status.success());
            assert_eq!(out.stdout, b"abc");
        }
        std::fs::remove_file(p).unwrap();
    }
}
