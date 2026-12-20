//! Natural inline rendering of artifacts directly inside the TUI conversation stream.

use crate::artifacts::render_diagram::{
    render_ascii_diagram, render_chart_ascii, render_math_unicode, render_mermaid_ascii,
    render_sdoc_reader, render_svg_summary,
};
use crate::artifacts::render_html::{
    render_html_reader, render_markdown_document, render_source_lines,
};
use crate::artifacts::render_pixel::{render_pixel_canvas, PixelCanvasView};
use crate::artifacts::term_gfx::fit_image_cells;
use crate::artifacts::{
    artifact_stable_id, extract_path_from_effect_detail, extract_title_tag, html_prefers_pixel,
    load_artifact_from_path, ArtifactItem, ArtifactKind, ArtifactViewMode, PixelStatus,
};
use crate::{display_width, sanitize_single_line, truncate_to_width, AppState, Message, Palette};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::collections::HashSet;
use std::path::Path;

/// Maximum terminal rows occupied by an inline pixel preview in HalfBlock fallback mode.
const INLINE_HALFBLOCK_MAX_ROWS: usize = 22;
/// Maximum terminal rows occupied by a standard inline native Sixel/Kitty preview.
const INLINE_NATIVE_MAX_ROWS: usize = 28;
/// Maximum terminal rows for full-page scrollable HTML documents in native Sixel/Kitty mode.
const INLINE_HTML_FULLPAGE_MAX_ROWS: usize = 120;

/// Placeholder region inside `build_conversation_lines` reserved for a native Sixel/Kitty image.
#[derive(Debug, Clone)]
pub(crate) struct InlineImageSlot {
    pub(crate) artifact_id: String,
    pub(crate) start_line_idx: usize,
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    pub(crate) left_indent: usize,
    pub(crate) img_w: u32,
    pub(crate) img_h: u32,
    pub(crate) target_px_w: u32,
    pub(crate) target_px_h: u32,
}

/// Clickable target recorded during conversation layout for mouse interactivity.
#[derive(Debug, Clone)]
pub(crate) enum LineHitAction {
    ToggleTurn(usize),
    ToggleEffect(usize, usize),
    ToggleArtifactMode(String, ArtifactKind),
    OpenUrl(String),
    ViewFile(std::path::PathBuf),
}

#[derive(Debug, Clone)]
pub(crate) struct LineHitTag {
    pub(crate) line_idx: usize,
    pub(crate) action: LineHitAction,
}

pub(crate) struct InlineRenderOut<'a> {
    pub(crate) lines: &'a mut Vec<Line<'static>>,
    pub(crate) slots: &'a mut Vec<InlineImageSlot>,
    pub(crate) hits: &'a mut Vec<LineHitTag>,
}

pub(crate) struct InlineRenderCtx<'a> {
    pub(crate) state: &'a AppState,
    pub(crate) pal: Palette,
    pub(crate) pane_width: usize,
    pub(crate) cont_indent: &'static str,
    pub(crate) spinner: Option<&'static str>,
}

/// Push a framed inline artifact directly into the conversation stream.
pub(crate) fn push_inline_artifact_block(
    out: &mut InlineRenderOut<'_>,
    first_prefix: Option<Span<'static>>,
    kind: ArtifactKind,
    title: &str,
    code: &str,
    file_path: Option<&Path>,
    ctx: &InlineRenderCtx<'_>,
) {
    let lines = &mut *out.lines;
    let slots = &mut *out.slots;
    let pal = ctx.pal;
    let indent_w = display_width(ctx.cont_indent);
    let inner_w = ctx.pane_width.saturating_sub(indent_w + 2).max(16);
    let rule_w = inner_w.min(72);

    let key = match file_path {
        Some(p) => format!("file:{}", p.display()),
        None => code.to_string(),
    };
    let id = artifact_stable_id(kind, &key);

    let badge = kind.badge();
    let clean_title = sanitize_single_line(title);
    let hdr_label = if clean_title.is_empty() {
        format!("╭─ {badge} ")
    } else {
        format!(
            "╭─ {badge} · {} ",
            truncate_to_width(&clean_title, rule_w.saturating_sub(14))
        )
    };
    let prefix = first_prefix.unwrap_or_else(|| Span::raw(ctx.cont_indent));
    let mode_override = ctx.state.inline_mode_overrides.get(&id).copied();
    let mode_hint = match mode_override {
        Some(ArtifactViewMode::Source) => " [Source]",
        Some(ArtifactViewMode::Reader) => " [Text]",
        Some(ArtifactViewMode::Pixel) => " [Pixel]",
        None => "",
    };
    let header_line_idx = lines.len();
    if let Some(p) = file_path.filter(|p| p.is_file()) {
        out.hits.push(LineHitTag {
            line_idx: header_line_idx,
            action: LineHitAction::ViewFile(p.to_path_buf()),
        });
    }
    out.hits.push(LineHitTag {
        line_idx: header_line_idx,
        action: LineHitAction::ToggleArtifactMode(id.clone(), kind),
    });
    let fill = rule_w.saturating_sub(display_width(&hdr_label) + display_width(mode_hint));
    let mut hdr_spans = vec![
        prefix,
        Span::styled(
            hdr_label,
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ),
    ];
    if !mode_hint.is_empty() {
        hdr_spans.push(Span::styled(
            mode_hint.to_string(),
            Style::default().fg(pal.tir),
        ));
    }
    hdr_spans.push(Span::styled(
        "─".repeat(fill),
        Style::default().fg(pal.border),
    ));
    lines.push(Line::from(hdr_spans));

    let mut body_lines: Vec<Line<'static>> = Vec::new();
    let mut rendered_pixels = false;

    let native = ctx.state.gfx_protocol.is_native() && !ctx.state.no_color;
    let default_wants_pixel = match kind {
        ArtifactKind::Svg | ArtifactKind::Image => true,
        ArtifactKind::Html => html_prefers_pixel(code),
        ArtifactKind::Mermaid | ArtifactKind::Chart | ArtifactKind::Math => native,
        _ => false,
    };
    let effective_mode = match mode_override {
        Some(m) => m,
        None if default_wants_pixel => ArtifactViewMode::Pixel,
        None => ArtifactViewMode::Reader,
    };
    let wants_pixel = effective_mode == ArtifactViewMode::Pixel && kind.supports_pixel();

    if wants_pixel {
        let px_cols = ctx
            .pane_width
            .saturating_sub(indent_w + 2)
            .clamp(12, if native { 140 } else { 108 });
        let max_rows = if kind == ArtifactKind::Html {
            INLINE_HTML_FULLPAGE_MAX_ROWS
        } else {
            INLINE_NATIVE_MAX_ROWS
        };
        match ctx.state.inline_pixels.get(&id) {
            Some(PixelStatus::Ready(img)) if native => {
                let (cols, rows, target_px_w, target_px_h) = fit_image_cells(
                    img.width,
                    img.height,
                    px_cols,
                    max_rows,
                    ctx.state.cell_metrics,
                );
                let start_line_idx = lines.len();
                for _ in 0..rows {
                    lines.push(Line::from(""));
                }
                slots.push(InlineImageSlot {
                    artifact_id: id.clone(),
                    start_line_idx,
                    rows,
                    cols,
                    left_indent: indent_w,
                    img_w: img.width,
                    img_h: img.height,
                    target_px_w,
                    target_px_h,
                });
                body_lines.push(Line::from(Span::styled(
                    format!(
                        " {}x{} px · {} · {} · click header to cycle view",
                        img.width,
                        img.height,
                        img.backend_label,
                        ctx.state.gfx_protocol.label()
                    ),
                    Style::default().fg(pal.dim),
                )));
                rendered_pixels = true;
            }
            Some(PixelStatus::Ready(img)) => {
                let (px_lines, _, _) = render_pixel_canvas(
                    img,
                    PixelCanvasView {
                        view_cols: px_cols,
                        view_rows: INLINE_HALFBLOCK_MAX_ROWS,
                        zoom_pct: 0,
                        scroll_x: 0,
                        scroll_y: 0,
                        pal,
                        no_color: ctx.state.no_color,
                    },
                );
                body_lines.extend(px_lines);
                body_lines.push(Line::from(Span::styled(
                    format!(" {}x{} px · {}", img.width, img.height, img.backend_label),
                    Style::default().fg(pal.dim),
                )));
                rendered_pixels = true;
            }
            Some(PixelStatus::Loading) => {
                let spin = ctx.spinner.unwrap_or("⠋");
                body_lines.push(Line::from(vec![
                    Span::styled(format!(" {spin} "), Style::default().fg(pal.accent)),
                    Span::styled(
                        format!("Rendering {badge} preview..."),
                        Style::default().fg(pal.tir).add_modifier(Modifier::ITALIC),
                    ),
                ]));
            }
            Some(PixelStatus::Failed(_)) | None => {}
        }
    }

    if !rendered_pixels {
        if effective_mode == ArtifactViewMode::Source {
            body_lines.extend(render_source_lines(code, Some(kind.label()), pal));
        } else {
            match kind {
                ArtifactKind::Html => {
                    body_lines.extend(render_html_reader(code, inner_w, pal));
                }
                ArtifactKind::Svg => {
                    body_lines.extend(render_svg_summary(code, pal));
                }
                ArtifactKind::Mermaid => {
                    body_lines.extend(render_mermaid_ascii(code, inner_w, pal));
                }
                ArtifactKind::Chart => {
                    body_lines.extend(render_chart_ascii(code, inner_w, pal));
                }
                ArtifactKind::Math => {
                    body_lines.extend(render_math_unicode(code, pal));
                }
                ArtifactKind::Diagram => {
                    body_lines.extend(render_ascii_diagram(code, pal));
                }
                ArtifactKind::Sdoc => {
                    body_lines.extend(render_sdoc_reader(code, inner_w, pal));
                }
                ArtifactKind::Markdown => {
                    body_lines.extend(render_markdown_document(code, inner_w, pal));
                }
                ArtifactKind::Image => {
                    let path_disp = file_path
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| clean_title.clone());
                    body_lines.push(Line::from(Span::styled(
                        format!(" [Image: {}]", sanitize_single_line(&path_disp)),
                        Style::default().fg(pal.muted),
                    )));
                }
                ArtifactKind::File | ArtifactKind::Code => {
                    body_lines.extend(render_source_lines(code, None, pal));
                }
            }
        }
    }

    for mut bl in body_lines {
        let mut prefixed = Vec::with_capacity(bl.spans.len() + 1);
        prefixed.push(Span::raw(ctx.cont_indent));
        prefixed.append(&mut bl.spans);
        lines.push(Line::from(prefixed));
    }

    lines.push(Line::from(vec![
        Span::raw(ctx.cont_indent),
        Span::styled(
            format!("╰{}", "─".repeat(rule_w.saturating_sub(1))),
            Style::default().fg(pal.border),
        ),
    ]));
}

/// Push inline artifact previews for files attached (`FileAttached`) or created (`write_file`)
/// by a message, deduplicated per message.
pub(crate) fn push_inline_message_file_artifacts(
    out: &mut InlineRenderOut<'_>,
    msg: &Message,
    ctx: &InlineRenderCtx<'_>,
) {
    let mut rendered_ids: HashSet<String> = HashSet::new();
    let mut items: Vec<ArtifactItem> = Vec::new();

    for att in &msg.attached_files {
        if let Ok(item) = load_artifact_from_path(&att.path, Some(&att.label), None) {
            if is_inline_file_kind(item.kind) && rendered_ids.insert(item.id.clone()) {
                items.push(item);
            }
        }
    }

    for eff in &msg.effects {
        if !eff.ok || eff.running {
            continue;
        }
        if matches!(
            eff.tool.as_str(),
            "write_file" | "create_file" | "write" | "file_attach" | "save_artifact"
        ) {
            if let Some(detail) = eff.detail.as_deref() {
                if let Some(p) = extract_path_from_effect_detail(detail) {
                    if let Ok(item) = load_artifact_from_path(&p, None, None) {
                        if is_inline_file_kind(item.kind) && rendered_ids.insert(item.id.clone()) {
                            items.push(item);
                        }
                    }
                }
            }
        }
    }

    for item in items {
        push_inline_artifact_block(
            out,
            None,
            item.kind,
            &item.title,
            &item.content,
            item.file_path.as_deref(),
            ctx,
        );
    }
}

fn is_inline_file_kind(kind: ArtifactKind) -> bool {
    matches!(
        kind,
        ArtifactKind::Html
            | ArtifactKind::Svg
            | ArtifactKind::Mermaid
            | ArtifactKind::Diagram
            | ArtifactKind::Sdoc
            | ArtifactKind::Markdown
            | ArtifactKind::Image
    )
}

/// Helper to infer a clean display title for an inline HTML/SVG/Mermaid/sdoc block.
pub(crate) fn inline_block_title(kind: ArtifactKind, code: &str) -> String {
    match kind {
        ArtifactKind::Html => extract_title_tag(code).unwrap_or_else(|| "HTML".to_string()),
        ArtifactKind::Svg => extract_title_tag(code).unwrap_or_else(|| "SVG".to_string()),
        ArtifactKind::Mermaid => {
            let first = code
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("%%"))
                .unwrap_or("")
                .to_ascii_lowercase();
            if first.starts_with("sequencediagram") {
                "Sequence".to_string()
            } else if first.starts_with("pie") {
                "Pie Chart".to_string()
            } else if first.starts_with("statediagram") {
                "State".to_string()
            } else {
                "Flowchart".to_string()
            }
        }
        ArtifactKind::Sdoc => "Structured Doc".to_string(),
        ArtifactKind::Chart => "Data Chart".to_string(),
        ArtifactKind::Math => "Math".to_string(),
        ArtifactKind::Diagram => "Diagram".to_string(),
        _ => kind.badge().to_string(),
    }
}
