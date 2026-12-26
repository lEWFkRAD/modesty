use crate::store::ChatMessage;

pub(crate) fn strip_attached_image_markers(prompt: &str) -> String {
    let base = match prompt.find("[Attached image") {
        Some(idx) => &prompt[..idx],
        None => prompt,
    };
    base.trim().to_string()
}
pub(crate) fn phatic_fast_path_disabled() -> bool {
    std::env::var("MODESTY_PHATIC_FAST_PATH")
        .ok()
        .is_some_and(|v| {
            let t = v.trim();
            t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off")
        })
}
pub(crate) fn is_trivial_greeting_or_phatic(clean_prompt: &str) -> bool {
    let trimmed = clean_prompt.trim();
    if trimmed.is_empty() || trimmed.len() > 40 || trimmed.contains('\n') {
        return false;
    }
    let norm = trimmed
        .to_ascii_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'");
    let stripped = norm
        .trim_matches(|c: char| matches!(c, '!' | '.' | '?' | ',' | ' ' | '\t'))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    matches!(
        stripped.as_str(),
        "hi" | "hey"
            | "hello"
            | "heya"
            | "hiya"
            | "yo"
            | "sup"
            | "howdy"
            | "gm"
            | "morning"
            | "good morning"
            | "good afternoon"
            | "good evening"
            | "hi there"
            | "hey there"
            | "hello there"
            | "hi modesty"
            | "hey modesty"
            | "hello modesty"
            | "whats up"
            | "what's up"
            | "thanks"
            | "thank you"
            | "thx"
            | "ty"
            | "appreciate it"
            | "bye"
            | "goodbye"
            | "good night"
            | "goodnight"
            | "gn"
            | "see ya"
            | "see you"
            | "later"
    )
}
pub(crate) fn is_direct_vision_inspect_prompt(clean_prompt: &str) -> bool {
    let trimmed = clean_prompt.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().count() > 160 {
        return false;
    }
    let norm = trimmed
        .to_ascii_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'");
    const DEEP_KEYWORDS: &[&str] = &[
        "fix",
        "debug",
        "refactor",
        "implement",
        "edit",
        "patch",
        "deploy",
        "commit",
        "push",
        "build",
        "compile",
        "test",
        "run ",
        "execute",
        "delete",
        "remove",
        "search",
        "grep",
        "repo",
        "codebase",
        "server",
        "service",
        "systemd",
        "config",
        "compare with",
        "check disk",
        "check git",
        "why is it failing",
        "stack trace",
        "traceback",
        "error log",
        "write a script",
        "write code",
    ];
    if DEEP_KEYWORDS.iter().any(|k| norm.contains(k)) {
        return false;
    }
    const INSPECT_PHRASES: &[&str] = &[
        "what is this",
        "what's this",
        "whats this",
        "what is that",
        "what's that",
        "whats that",
        "what is in",
        "what's in",
        "what do you see",
        "what does this say",
        "what does it say",
        "what color",
        "what shape",
        "what number",
        "what brand",
        "what model",
        "what kind of",
        "what type of",
        "describe",
        "identify",
        "recognize",
        "read this",
        "read the",
        "transcribe",
        "translate",
        "caption",
        "summarize this",
        "ocr",
        "who is this",
        "who's this",
        "where is this",
        "look at this",
        "tell me about this",
        "explain this image",
        "explain this photo",
        "explain this picture",
        "explain this screenshot",
        "is this",
    ];
    INSPECT_PHRASES.iter().any(|p| norm.contains(p))
}
/// Fold earlier in-turn image attachments down to a brief text digest so only the newest
/// frame, or all pictures that the newest reply asked for, remain real images. Barbatos never snapshots image tokens, so leaving an early
/// screenshot in the prompt pins the KV cache at the first image token and forces a full
/// re-prefill every subsequent round of the turn. Mirrors the `6def350b` reflex-loop fix.
///
/// Idempotent: messages whose images were already folded have `images = None` and are not
/// touched again. Returns the number of messages folded.
pub(crate) fn fold_earlier_in_turn_images(msgs: &mut [ChatMessage]) -> usize {
    let Some(newest_idx) = msgs
        .iter()
        .rposition(|m| m.images.as_ref().is_some_and(|v| !v.is_empty()))
    else {
        return 0;
    };
    // The results of one reply follow each other. The model has seen none of them yet.
    let mut first_kept = newest_idx;
    while msgs[newest_idx].role == "tool" && first_kept > 0 && msgs[first_kept - 1].role == "tool" {
        first_kept -= 1;
    }
    let mut folded = 0usize;
    for (idx, msg) in msgs.iter_mut().enumerate() {
        if (first_kept..=newest_idx).contains(&idx) {
            continue;
        }
        let Some(imgs) = msg.images.take() else {
            continue;
        };
        if imgs.is_empty() {
            continue;
        }
        let digest = format!(
            "[earlier image folded: {} image(s) removed from hot prefix to keep KV cache warm]",
            imgs.len()
        );
        if msg.content.trim().is_empty() {
            msg.content = digest;
        } else {
            msg.content.push_str("\n\n");
            msg.content.push_str(&digest);
        }
        folded += 1;
    }
    folded
}

/// The picture that a successful `view_image` call names, ready for the message. The path was
/// checked by the tool, so unlike in [`extract_tool_result_images`] any folder is fine.
/// `output` becomes an error if there is no picture to go with it.
pub(crate) async fn attach_viewed_picture(output: &mut String) -> Option<Vec<String>> {
    let path = output
        .lines()
        .last()
        .and_then(|l| l.strip_prefix("[tool_image_path: ")?.strip_suffix(']'))
        .map(std::path::PathBuf::from);
    let loaded = match path {
        Some(path) => tokio::task::spawn_blocking(move || crate::vision::load_picture(&path))
            .await
            .unwrap_or_else(|e| Err(e.to_string())),
        None => Err("no picture in the result".to_string()),
    };
    match loaded {
        Ok(picture) => Some(vec![picture]),
        Err(e) => {
            *output = format!("view_image error: the picture could not be shown: {e}");
            None
        }
    }
}

pub(crate) fn extract_tool_result_images(
    output: &str,
    data_dir: &std::path::Path,
) -> Option<Vec<String>> {
    use base64::Engine as _;
    const MAX_IMAGES: usize = 2;
    const MAX_IMAGE_BYTES: u64 = 6 * 1024 * 1024;
    let mut candidate_paths: Vec<String> = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("[tool_image_path:") {
            if let Some(raw) = rest.strip_suffix(']') {
                let p = raw.trim();
                if !p.is_empty() {
                    candidate_paths.push(p.to_string());
                }
            }
        }
    }
    if candidate_paths.is_empty() {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(output.trim()) {
            for key in ["screenshot_path", "image_path", "path"] {
                if let Some(p) = val.get(key).and_then(|v| v.as_str()) {
                    let lower = p.to_ascii_lowercase();
                    if lower.ends_with(".png")
                        || lower.ends_with(".jpg")
                        || lower.ends_with(".jpeg")
                        || lower.ends_with(".webp")
                    {
                        candidate_paths.push(p.to_string());
                    }
                }
            }
        }
    }
    if candidate_paths.is_empty() {
        return None;
    }
    let mut allowed_roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(c) = std::fs::canonicalize(data_dir.join("scratch")) {
        allowed_roots.push(c);
    }
    if let Some(home) = dirs::home_dir() {
        if let Ok(c) = std::fs::canonicalize(home.join(".modesty").join("scratch")) {
            if !allowed_roots.contains(&c) {
                allowed_roots.push(c);
            }
        }
    }
    if let Ok(c) = std::fs::canonicalize(std::env::temp_dir()) {
        if !allowed_roots.contains(&c) {
            allowed_roots.push(c);
        }
    }
    let mut data_urls: Vec<String> = Vec::new();
    for raw in candidate_paths {
        if data_urls.len() >= MAX_IMAGES {
            break;
        }
        let Ok(canon) = std::fs::canonicalize(&raw) else {
            continue;
        };
        if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES {
            continue;
        }
        let mime = match canon
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("jpg") | Some("jpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("png") => "image/png",
            _ => continue,
        };
        let Ok(bytes) = std::fs::read(&canon) else {
            continue;
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        data_urls.push(format!("data:{mime};base64,{encoded}"));
    }
    if data_urls.is_empty() {
        None
    } else {
        Some(data_urls)
    }
}
