/// Telegram rich-format modes for outgoing text.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) enum TgMode {
    /// Markdown-ish text converted to Telegram HTML (rich, default).
    #[default]
    Html,
    /// Legacy Telegram Markdown mode.
    Markdown,
    /// No formatting.
    Plain,
    /// Raw global parse_mode string (e.g. "MarkdownV2"), passed through as-is.
    Raw(String),
}

impl TgMode {
    pub(super) fn parse(s: &str) -> Option<Self> {
        let t = s.trim();
        if t.is_empty() {
            return None;
        }
        match t.to_lowercase().as_str() {
            "html" | "rich" => Some(Self::Html),
            "markdown" | "md" | "mark" => Some(Self::Markdown),
            "plain" | "none" => Some(Self::Plain),
            _ => Some(Self::Raw(t.to_string())),
        }
    }
    pub(super) fn parse_mode_str(&self) -> Option<&str> {
        match self {
            Self::Html => Some("HTML"),
            Self::Markdown => Some("Markdown"),
            Self::Plain => None,
            Self::Raw(s) => Some(s.as_str()),
        }
    }
    pub(super) fn label(&self) -> String {
        match self {
            Self::Html => "html (rich)".to_string(),
            Self::Markdown => "markdown".to_string(),
            Self::Plain => "plain".to_string(),
            Self::Raw(s) => format!("raw:{s}"),
        }
    }
}

pub(crate) fn esc_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Replace `marker`-delimited pairs with `<open>..</open>` wrapping.
pub(crate) fn wrap_pairs(s: &str, marker: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        if let Some(i) = rest.find(marker) {
            let after = &rest[i + marker.len()..];
            if let Some(j) = after.find(marker) {
                out.push_str(&rest[..i]);
                out.push_str(open);
                out.push_str(&after[..j]);
                out.push_str(close);
                rest = &after[j + marker.len()..];
                continue;
            }
        }
        out.push_str(rest);
        break;
    }
    out
}

/// Apply links + bold + italic to an already-escaped line.
pub(crate) fn fmt_emphasis(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    // [text](url) links: require `(` immediately after `]` so `[INFO] ok (3.2s)` is never corrupted.
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        let after_l = &rest[i + 1..];
        let mut matched = false;
        if let Some(j) = after_l.find("](") {
            let link_text = &after_l[..j];
            let after_mid = &after_l[j + 2..];
            if let Some(k) = after_mid.find(')') {
                let url = &after_mid[..k];
                if !url.is_empty()
                    && !url.contains(' ')
                    && !link_text.is_empty()
                    && !link_text.contains('[')
                {
                    out.push_str(&format!("<a href=\"{url}\">{link_text}</a>"));
                    rest = &after_mid[k + 1..];
                    matched = true;
                }
            }
        }
        if !matched {
            out.push('[');
            rest = after_l;
        }
    }
    out.push_str(rest);
    let mut s = wrap_pairs(&out, "**", "<b>", "</b>");
    s = wrap_pairs(&s, "__", "<b>", "</b>");
    s = wrap_pairs(&s, "*", "<i>", "</i>");
    s
}

/// Inline formatting: code spans (backticks) first, then emphasis.
pub(crate) fn fmt_inline(escaped_line: &str) -> String {
    let mut out = String::with_capacity(escaped_line.len());
    let mut rest = escaped_line;
    loop {
        if let Some(i) = rest.find('`') {
            out.push_str(&fmt_emphasis(&rest[..i]));
            let after = &rest[i + 1..];
            if let Some(j) = after.find('`') {
                let inner = &after[..j];
                out.push_str(&format!("<code>{inner}</code>"));
                rest = &after[j + 1..];
                continue;
            } else {
                out.push('`');
                rest = &rest[i + 1..];
                continue;
            }
        } else {
            out.push_str(&fmt_emphasis(rest));
            break;
        }
    }
    out
}

/// Convert markdown-ish text into Telegram-compatible HTML.
/// Handles: fenced code, tables (as <pre>), headers, lists, bold/italic/code/links.
pub(crate) fn rich_format_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut table_buf: Vec<String> = Vec::new();
    let mut in_pre = false;
    let mut pre_buf = String::new();

    macro_rules! flush_table {
        () => {
            if !table_buf.is_empty() {
                out.push_str("<pre>");
                out.push_str(&esc_html(&table_buf.join("\n")));
                out.push_str("</pre>\n");
                table_buf.clear();
            }
        };
    }

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            flush_table!();
            if in_pre {
                out.push_str("<pre>");
                out.push_str(&esc_html(&pre_buf));
                out.push_str("</pre>\n");
                pre_buf.clear();
                in_pre = false;
            } else {
                in_pre = true;
                pre_buf.clear();
            }
            continue;
        }
        if in_pre {
            pre_buf.push_str(line);
            pre_buf.push('\n');
            continue;
        }
        let t = line.trim();
        if t.starts_with('|') && t.ends_with('|') {
            table_buf.push(line.to_string());
            continue;
        }
        flush_table!();
        // header?
        let header_match = {
            let stripped = trimmed.trim_start_matches('#');
            if stripped.len() < trimmed.len() && !stripped.is_empty() && trimmed.starts_with('#') {
                let rest = stripped.trim_start();
                if !rest.is_empty() {
                    Some(rest)
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(h) = header_match {
            out.push_str(&format!("<b>{}</b>\n", fmt_inline(&esc_html(h))));
            continue;
        }
        // list item?
        let list_rest = {
            let rest = trimmed;
            let mut found = None;
            for prefix in ["- ", "* ", "+ "] {
                if let Some(r) = rest.strip_prefix(prefix) {
                    found = Some(r);
                    break;
                }
            }
            if found.is_none() {
                if let Some(dot) = rest.find(". ") {
                    let head = &rest[..dot];
                    if !head.is_empty() && head.chars().all(|c| c.is_ascii_digit()) {
                        found = Some(&rest[dot + 2..]);
                    }
                }
            }
            found
        };
        if let Some(item) = list_rest {
            out.push_str(&format!("• {}\n", fmt_inline(&esc_html(item))));
            continue;
        }
        out.push_str(&fmt_inline(&esc_html(line)));
        out.push('\n');
    }
    flush_table!();
    if in_pre {
        out.push_str("<pre>");
        out.push_str(&esc_html(&pre_buf));
        out.push_str("</pre>\n");
    }
    out.trim_end().to_string()
}
