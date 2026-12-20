//! Lightweight pure-Rust token syntax highlighter and unified diff renderer for `modesty-tui`.

use crate::{lerp_rgb, sanitize_single_line, AppState, Palette, Role};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

/// Highlight a single line of source code according to `lang`, adapting cleanly to `pal`.
pub(crate) fn highlight_code_line(line: &str, lang: &str, pal: Palette) -> Vec<Span<'static>> {
    let l = lang.trim().to_ascii_lowercase();
    if matches!(l.as_str(), "diff" | "patch") {
        return highlight_diff_spans(line, pal);
    }
    if matches!(l.as_str(), "html" | "htm" | "svg" | "xml") {
        return highlight_markup_line(line, pal);
    }
    if l == "json" {
        return highlight_json_line(line, pal);
    }

    let (comment_prefix, keywords) = match l.as_str() {
        "rust" | "rs" => (
            "//",
            &[
                "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "where", "for",
                "while", "loop", "if", "else", "match", "return", "use", "mod", "const", "static",
                "type", "async", "await", "move", "ref", "crate", "super", "self", "Self", "in",
                "as", "break", "continue", "unsafe", "extern", "true", "false", "Some", "None",
                "Ok", "Err",
            ][..],
        ),
        "python" | "py" => (
            "#",
            &[
                "def", "class", "import", "from", "as", "if", "elif", "else", "for", "while",
                "try", "except", "finally", "with", "return", "yield", "async", "await", "lambda",
                "pass", "break", "continue", "raise", "in", "not", "and", "or", "is", "None",
                "True", "False", "self",
            ][..],
        ),
        "js" | "javascript" | "ts" | "typescript" | "jsx" | "tsx" | "mjs" => (
            "//",
            &[
                "function",
                "const",
                "let",
                "var",
                "class",
                "extends",
                "import",
                "export",
                "from",
                "default",
                "return",
                "if",
                "else",
                "for",
                "while",
                "switch",
                "case",
                "break",
                "continue",
                "try",
                "catch",
                "finally",
                "throw",
                "new",
                "async",
                "await",
                "typeof",
                "interface",
                "type",
                "enum",
                "true",
                "false",
                "null",
                "undefined",
            ][..],
        ),
        "bash" | "sh" | "zsh" | "shell" => (
            "#",
            &[
                "if", "then", "else", "elif", "fi", "for", "while", "do", "done", "case", "esac",
                "in", "function", "local", "export", "return", "exit", "set", "echo", "cd", "true",
                "false",
            ][..],
        ),
        "toml" | "yaml" | "yml" => ("#", &["true", "false", "null"][..]),
        "sql" => (
            "--",
            &[
                "SELECT", "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE",
                "CREATE", "TABLE", "INDEX", "DROP", "ALTER", "JOIN", "LEFT", "RIGHT", "INNER",
                "ON", "GROUP", "BY", "ORDER", "LIMIT", "AS", "AND", "OR", "NOT", "NULL", "PRIMARY",
                "KEY", "select", "from", "where", "insert", "update", "delete", "create", "table",
                "join", "order", "group", "limit",
            ][..],
        ),
        "c" | "h" | "cpp" | "cc" | "cxx" | "go" | "java" | "swift" => (
            "//",
            &[
                "fn", "func", "int", "void", "char", "bool", "float", "double", "struct", "enum",
                "class", "public", "private", "const", "static", "return", "if", "else", "for",
                "while", "switch", "case", "break", "continue", "package", "import", "defer", "go",
                "let", "var", "true", "false", "null", "nil", "nullptr",
            ][..],
        ),
        "css" => (
            "/*",
            &[
                "display",
                "flex",
                "grid",
                "color",
                "background",
                "border",
                "margin",
                "padding",
                "position",
                "width",
                "height",
                "font",
                "none",
                "auto",
                "important",
            ][..],
        ),
        _ => {
            return vec![Span::styled(
                line.to_string(),
                Style::default().fg(pal.code_fg).bg(pal.code_bg),
            )];
        }
    };

    let base = Style::default().fg(pal.code_fg).bg(pal.code_bg);
    let st_kw = Style::default()
        .fg(pal.accent)
        .bg(pal.code_bg)
        .add_modifier(Modifier::BOLD);
    let st_type = Style::default().fg(pal.tir).bg(pal.code_bg);
    let st_str = Style::default().fg(pal.ok).bg(pal.code_bg);
    let st_num = Style::default().fg(pal.secondary).bg(pal.code_bg);
    let st_com = Style::default()
        .fg(pal.dim)
        .bg(pal.code_bg)
        .add_modifier(Modifier::ITALIC);

    let mut spans: Vec<Span<'static>> = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let rest = &line[i..];

        // Line comment
        if !comment_prefix.is_empty() && rest.starts_with(comment_prefix) {
            spans.push(Span::styled(rest.to_string(), st_com));
            break;
        }

        // Quoted string (`"..."` or `'...'` or `` `...` ``)
        let b = bytes[i];
        if b == b'"' || b == b'\'' || b == b'`' {
            // Avoid mistaking Rust lifetime `'a` for a char literal
            let is_rust_lifetime = b == b'\''
                && matches!(l.as_str(), "rust" | "rs")
                && bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic())
                && bytes.get(i + 2) != Some(&b'\'');
            if !is_rust_lifetime {
                let quote = b;
                let mut j = i + 1;
                while j < bytes.len() {
                    if bytes[j] == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == quote {
                        j += 1;
                        break;
                    }
                    j += 1;
                }
                spans.push(Span::styled(line[i..j].to_string(), st_str));
                i = j;
                continue;
            }
        }

        // Numeric literal
        if b.is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_')
        {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.' || bytes[j] == b'_')
            {
                j += 1;
            }
            spans.push(Span::styled(line[i..j].to_string(), st_num));
            i = j;
            continue;
        }

        // Identifier / keyword / PascalCase type / macro! / @decorator
        if b.is_ascii_alphabetic()
            || b == b'_'
            || (b == b'@' && matches!(l.as_str(), "python" | "py" | "ts" | "typescript" | "css"))
        {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            if bytes.get(j) == Some(&b'!') && matches!(l.as_str(), "rust" | "rs") {
                j += 1;
                spans.push(Span::styled(line[i..j].to_string(), st_type));
                i = j;
                continue;
            }
            let word = &line[i..j];
            let style = if b == b'@' || keywords.contains(&word) {
                st_kw
            } else if word.bytes().next().is_some_and(|c| c.is_ascii_uppercase()) && word.len() >= 2
            {
                st_type
            } else {
                base
            };
            spans.push(Span::styled(word.to_string(), style));
            i = j;
            continue;
        }

        // Non-identifier run (operators, whitespace, punctuation)
        let start = i;
        if let Some(ch) = rest.chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
        while i < bytes.len() {
            let nb = bytes[i];
            if nb.is_ascii_alphanumeric()
                || nb == b'_'
                || nb == b'"'
                || nb == b'\''
                || nb == b'`'
                || nb == b'@'
                || line[i..].starts_with(comment_prefix)
            {
                break;
            }
            if let Some(ch) = line[i..].chars().next() {
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        spans.push(Span::styled(line[start..i].to_string(), base));
    }

    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base));
    }
    spans
}

fn highlight_json_line(line: &str, pal: Palette) -> Vec<Span<'static>> {
    let base = Style::default().fg(pal.code_fg).bg(pal.code_bg);
    let st_key = Style::default().fg(pal.tir).bg(pal.code_bg);
    let st_str = Style::default().fg(pal.ok).bg(pal.code_bg);
    let st_num = Style::default().fg(pal.secondary).bg(pal.code_bg);
    let st_kw = Style::default()
        .fg(pal.accent)
        .bg(pal.code_bg)
        .add_modifier(Modifier::BOLD);

    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'"' {
                    j += 1;
                    break;
                }
                j += 1;
            }
            let after_ws = line[j..].trim_start();
            let style = if after_ws.starts_with(':') {
                st_key
            } else {
                st_str
            };
            spans.push(Span::styled(line[i..j].to_string(), style));
            i = j;
            continue;
        }
        if bytes[i].is_ascii_digit()
            || (bytes[i] == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_digit()
                    || matches!(bytes[j], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                j += 1;
            }
            spans.push(Span::styled(line[i..j].to_string(), st_num));
            i = j;
            continue;
        }
        if line[i..].starts_with("true") {
            spans.push(Span::styled("true", st_kw));
            i += 4;
            continue;
        }
        if line[i..].starts_with("false") {
            spans.push(Span::styled("false", st_kw));
            i += 5;
            continue;
        }
        if line[i..].starts_with("null") {
            spans.push(Span::styled("null", st_kw));
            i += 4;
            continue;
        }
        if let Some(ch) = line[i..].chars().next() {
            spans.push(Span::styled(ch.to_string(), base));
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    spans
}

pub(crate) fn highlight_markup_line(line: &str, pal: Palette) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < line.len() {
        let rest = &line[i..];
        if let Some(lt) = rest.find('<') {
            if lt > 0 {
                spans.push(Span::styled(
                    rest[..lt].to_string(),
                    Style::default().fg(pal.text).bg(pal.code_bg),
                ));
            }
            let after_lt = &rest[lt..];
            if let Some(gt) = after_lt.find('>') {
                let tag = &after_lt[..=gt];
                let style = if tag.starts_with("<!--") {
                    Style::default()
                        .fg(pal.dim)
                        .bg(pal.code_bg)
                        .add_modifier(Modifier::ITALIC)
                } else {
                    Style::default().fg(pal.tir).bg(pal.code_bg)
                };
                spans.push(Span::styled(tag.to_string(), style));
                i += lt + gt + 1;
            } else {
                spans.push(Span::styled(
                    after_lt.to_string(),
                    Style::default().fg(pal.tir).bg(pal.code_bg),
                ));
                break;
            }
        } else {
            spans.push(Span::styled(
                rest.to_string(),
                Style::default().fg(pal.text).bg(pal.code_bg),
            ));
            break;
        }
    }
    spans
}

fn diff_tint_bg(base: Color, accent: Color, amount: f32) -> Color {
    if base == Color::Reset {
        Color::Reset
    } else {
        lerp_rgb(base, accent, amount)
    }
}

/// Highlight a single unified diff line (`+`, `-`, `@@`, `+++`/`---`, context).
pub(crate) fn highlight_diff_spans(line: &str, pal: Palette) -> Vec<Span<'static>> {
    let bg_base = if pal.code_bg != Color::Reset {
        pal.code_bg
    } else {
        pal.bg
    };
    let style = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") {
        Style::default()
            .fg(pal.accent)
            .bg(bg_base)
            .add_modifier(Modifier::BOLD)
    } else if line.starts_with("@@") {
        Style::default()
            .fg(pal.tir)
            .bg(bg_base)
            .add_modifier(Modifier::ITALIC)
    } else if line.starts_with('+') {
        Style::default()
            .fg(pal.ok)
            .bg(diff_tint_bg(bg_base, pal.ok, 0.14))
    } else if line.starts_with('-') {
        Style::default()
            .fg(pal.err)
            .bg(diff_tint_bg(bg_base, pal.err, 0.14))
    } else {
        Style::default().fg(pal.muted).bg(bg_base)
    };
    vec![Span::styled(sanitize_single_line(line), style)]
}

/// Render a full unified diff string into colored lines for the split inspector or inline view.
pub(crate) fn render_diff_lines(diff_text: &str, pal: Palette) -> Vec<Line<'static>> {
    diff_text
        .replace("\r\n", "\n")
        .split('\n')
        .map(|l| {
            let mut spans = vec![Span::raw(" ")];
            spans.extend(highlight_diff_spans(l, pal));
            Line::from(spans)
        })
        .collect()
}

/// Extract all fenced code blocks from the conversation (newest first) for `/copy-code` and Diff tab.
pub(crate) fn extract_code_blocks_from_state(state: &AppState) -> Vec<(String, String)> {
    let mut blocks: Vec<(String, String)> = Vec::new();
    for msg in &state.messages {
        if msg.role != Some(Role::Assistant) || msg.text.is_empty() {
            continue;
        }
        let norm = msg.text.replace("\r\n", "\n");
        let lines: Vec<&str> = norm.split('\n').collect();
        let mut i = 0usize;
        while i < lines.len() {
            if let Some(rest) = lines[i].trim().strip_prefix("```") {
                let lang = rest.trim().to_ascii_lowercase();
                let mut body = Vec::new();
                i += 1;
                while i < lines.len() && !lines[i].trim().starts_with("```") {
                    body.push(lines[i]);
                    i += 1;
                }
                if !body.is_empty() {
                    blocks.push((lang, body.join("\n")));
                }
            }
            i += 1;
        }
    }
    blocks.reverse();
    blocks
}
