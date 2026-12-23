//! Pinned side-by-side Live Preview Split Pane (`Ctrl+\`).

use crate::artifacts::render_diagram::{
    render_ascii_diagram, render_chart_ascii, render_math_unicode, render_mermaid_ascii,
    render_sdoc_reader, render_svg_summary,
};
use crate::artifacts::render_html::{
    render_html_reader, render_markdown_document, render_source_lines,
};
use crate::artifacts::render_pixel::{render_pixel_canvas, PixelCanvasView};
use crate::artifacts::term_gfx::{fit_image_cells, ImageOverlay, PixelCrop};
use crate::artifacts::{
    extract_artifacts_from_state, ArtifactItem, ArtifactKind, ArtifactViewMode, PixelStatus,
};
use crate::syntax::{extract_code_blocks_from_state, render_diff_lines};
use crate::{rgb_of, sanitize_single_line, truncate_to_width, AppState, Palette, SPINNER_FRAMES};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
    Frame,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SplitTab {
    Preview,
    Diff,
    LiveLog,
}

impl SplitTab {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Preview => "Preview",
            Self::Diff => "Diff",
            Self::LiveLog => "Live Log",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SplitPaneState {
    pub(crate) visible: bool,
    pub(crate) tab: SplitTab,
    pub(crate) view_mode: ArtifactViewMode,
    pub(crate) scroll_y: usize,
    pub(crate) scroll_x: usize,
    pub(crate) area: Option<Rect>,
    pub(crate) tab_rects: Vec<(Rect, SplitTab)>,
}

impl Default for SplitPaneState {
    fn default() -> Self {
        Self {
            visible: false,
            tab: SplitTab::Preview,
            view_mode: ArtifactViewMode::Pixel,
            scroll_y: 0,
            scroll_x: 0,
            area: None,
            tab_rects: Vec::new(),
        }
    }
}

pub(crate) fn render_split_pane(f: &mut Frame, area: Rect, state: &mut AppState) {
    state.split_pane.area = Some(area);
    state.split_pane.tab_rects.clear();
    if area.width < 18 || area.height < 5 {
        return;
    }

    let pal = state.palette();
    let deck_bg = pal.deck_bg();
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(pal.hairline))
        .style(Style::default().bg(deck_bg));
    let raw_inner = block.inner(area);
    f.render_widget(block, area);
    let inner = Rect::new(
        raw_inner.x.saturating_add(1),
        raw_inner.y,
        raw_inner.width.saturating_sub(1).max(1),
        raw_inner.height,
    );

    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(2),
    ])
    .split(inner);

    render_split_header(f, chunks[0], state, pal);
    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(chunks[1].width as usize),
            Style::default().fg(pal.hairline),
        )),
        chunks[1],
    );

    let body = chunks[2];
    match state.split_pane.tab {
        SplitTab::Preview => render_split_preview(f, body, state, pal),
        SplitTab::Diff => render_split_diff(f, body, state, pal),
        SplitTab::LiveLog => render_split_live_log(f, body, state, pal),
    }
}

fn render_split_header(f: &mut Frame, area: Rect, state: &mut AppState, pal: Palette) {
    let tabs = [SplitTab::Preview, SplitTab::Diff, SplitTab::LiveLog];
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = area.x;

    for (idx, tab) in tabs.iter().enumerate() {
        let label = format!(" {}:{} ", idx + 1, tab.label());
        let w = label.len() as u16;
        let is_act = state.split_pane.tab == *tab;
        if x.saturating_add(w) <= area.right() {
            state
                .split_pane
                .tab_rects
                .push((Rect::new(x, area.y, w, 1), *tab));
        }
        x = x.saturating_add(w).saturating_add(1);
        let style = if is_act {
            Style::default()
                .fg(pal.accent_fg)
                .bg(pal.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(pal.muted)
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(
        "· Ctrl+\\ close · Alt+V mode",
        Style::default().fg(pal.dim),
    ));
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn latest_preview_artifact(state: &AppState) -> Option<ArtifactItem> {
    let items = extract_artifacts_from_state(state);
    items
        .iter()
        .find(|a| a.kind.is_visual() || a.kind.is_doc())
        .or_else(|| items.first())
        .cloned()
}

fn render_split_preview(f: &mut Frame, area: Rect, state: &mut AppState, pal: Palette) {
    let Some(item) = latest_preview_artifact(state) else {
        let empty = vec![
            Line::from(""),
            Line::from(Span::styled(
                " Live Preview Split",
                Style::default().fg(pal.muted).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " HTML pages, SVGs, Mermaid diagrams, charts, and written files auto-update here as you chat.",
                Style::default().fg(pal.dim),
            )),
            Line::from(Span::styled(
                " Try `/view <path>` or ask Modesty to generate an HTML page or diagram.",
                Style::default().fg(pal.tir),
            )),
        ];
        f.render_widget(Paragraph::new(empty).wrap(Wrap { trim: false }), area);
        return;
    };

    let chunks = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(area);
    let title_line = Line::from(vec![
        Span::styled(
            format!("[{}] ", item.kind.badge()),
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            truncate_to_width(&item.title, chunks[0].width.saturating_sub(14) as usize),
            Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
        ),
    ]);
    f.render_widget(Paragraph::new(title_line), chunks[0]);

    let canvas = chunks[1];
    let w = canvas.width as usize;
    let h = canvas.height as usize;
    if w == 0 || h == 0 {
        return;
    }

    let modal_or_pending = state.modal.is_some() || state.pending().is_some();
    let wants_pixel =
        state.split_pane.view_mode == ArtifactViewMode::Pixel && item.kind.supports_pixel();

    if wants_pixel {
        let native = state.gfx_protocol.is_native() && !state.no_color && !modal_or_pending;
        match state.inline_pixels.get(&item.id).cloned() {
            Some(PixelStatus::Ready(img)) if native => {
                let metrics = state.cell_metrics;
                let (cols, rows, px_w, px_h) =
                    fit_image_cells(img.width, img.height, w, h, metrics);
                let x_off = w.saturating_sub(cols) / 2;
                let bg_rgb = rgb_of(pal.bg).unwrap_or((24, 24, 28));
                state.frame_overlays.push(ImageOverlay {
                    artifact_id: item.id,
                    rect: Rect::new(
                        canvas.x.saturating_add(x_off as u16),
                        canvas.y,
                        cols as u16,
                        rows as u16,
                    ),
                    crop: PixelCrop {
                        x: 0,
                        y: 0,
                        w: img.width,
                        h: img.height,
                    },
                    target_px_w: px_w,
                    target_px_h: px_h,
                    bg_rgb,
                });
                return;
            }
            Some(PixelStatus::Ready(img)) => {
                let (lines, _, _) = render_pixel_canvas(
                    &img,
                    PixelCanvasView {
                        view_cols: w,
                        view_rows: h,
                        zoom_pct: 0,
                        scroll_x: 0,
                        scroll_y: 0,
                        pal,
                        no_color: state.no_color,
                    },
                );
                f.render_widget(Paragraph::new(lines), canvas);
                return;
            }
            Some(PixelStatus::Loading) => {
                let spin = SPINNER_FRAMES[state.spinner_tick % SPINNER_FRAMES.len()];
                let mut lines = vec![
                    Line::from(Span::styled(
                        format!("{spin} Rendering live preview..."),
                        Style::default().fg(pal.tir),
                    )),
                    Line::from(""),
                ];
                lines.extend(render_split_text_fallback(&item, w, pal));
                render_split_scroll(
                    f,
                    canvas,
                    lines,
                    &mut state.split_pane.scroll_y,
                    &mut state.split_pane.scroll_x,
                );
                return;
            }
            _ => {}
        }
    }

    let lines = if state.split_pane.view_mode == ArtifactViewMode::Source {
        render_source_lines(&item.content, item.language.as_deref(), pal)
    } else {
        render_split_text_fallback(&item, w, pal)
    };
    render_split_scroll(
        f,
        canvas,
        lines,
        &mut state.split_pane.scroll_y,
        &mut state.split_pane.scroll_x,
    );
}

fn render_split_text_fallback(item: &ArtifactItem, w: usize, pal: Palette) -> Vec<Line<'static>> {
    match item.kind {
        ArtifactKind::Html => render_html_reader(&item.content, w, pal),
        ArtifactKind::Mermaid => render_mermaid_ascii(&item.content, w, pal),
        ArtifactKind::Chart => render_chart_ascii(&item.content, w, pal),
        ArtifactKind::Math => render_math_unicode(&item.content, pal),
        ArtifactKind::Svg => render_svg_summary(&item.content, pal),
        ArtifactKind::Sdoc => render_sdoc_reader(&item.content, w, pal),
        ArtifactKind::Markdown => render_markdown_document(&item.content, w, pal),
        ArtifactKind::Diagram => render_ascii_diagram(&item.content, pal),
        _ => render_source_lines(&item.content, item.language.as_deref(), pal),
    }
}

fn render_split_diff(f: &mut Frame, area: Rect, state: &mut AppState, pal: Palette) {
    let diff_text = extract_code_blocks_from_state(state)
        .into_iter()
        .find(|(lang, _)| matches!(lang.as_str(), "diff" | "patch"))
        .map(|(_, body)| body)
        .or_else(|| {
            state
                .open_sentinels
                .iter()
                .find_map(|c| c.diff.clone().filter(|d| !d.trim().is_empty()))
        });

    let Some(diff) = diff_text else {
        let empty = vec![
            Line::from(""),
            Line::from(Span::styled(
                " No diffs recorded in this session yet.",
                Style::default().fg(pal.muted),
            )),
            Line::from(Span::styled(
                " Unified diffs from assistant replies or open Sentinel cases appear here with colored hunks.",
                Style::default().fg(pal.dim),
            )),
        ];
        f.render_widget(Paragraph::new(empty).wrap(Wrap { trim: false }), area);
        return;
    };

    let lines = render_diff_lines(&diff, pal);
    render_split_scroll(
        f,
        area,
        lines,
        &mut state.split_pane.scroll_y,
        &mut state.split_pane.scroll_x,
    );
}

fn render_split_live_log(f: &mut Frame, area: Rect, state: &mut AppState, pal: Palette) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    if !state.session_subagents.is_empty() {
        lines.push(Line::from(Span::styled(
            " ── Subagents ──",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        )));
        for sa in &state.session_subagents {
            lines.push(Line::from(vec![
                Span::styled(format!(" • {} ", sa.role), Style::default().fg(pal.text)),
                Span::styled(format!("[{}] ", sa.status), Style::default().fg(pal.tir)),
                Span::styled(
                    sanitize_single_line(&sa.last_activity),
                    Style::default().fg(pal.muted),
                ),
            ]));
        }
        lines.push(Line::from(""));
    }

    lines.push(Line::from(Span::styled(
        " ── Recent Tool & TIR Trace ──",
        Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
    )));
    for msg in state.messages.iter().rev().take(6) {
        for eff in &msg.effects {
            let mark = if eff.running {
                "●"
            } else if eff.ok {
                "✓"
            } else {
                "✗"
            };
            let fg = if eff.running {
                pal.accent
            } else if eff.ok {
                pal.ok
            } else {
                pal.err
            };
            lines.push(Line::from(vec![
                Span::styled(format!(" {mark} {} ", eff.tool), Style::default().fg(fg)),
                Span::styled(
                    sanitize_single_line(eff.detail.as_deref().unwrap_or(&eff.status)),
                    Style::default().fg(pal.muted),
                ),
            ]));
        }
    }
    if lines.len() <= 1 {
        lines.push(Line::from(Span::styled(
            " (No tool activity yet)",
            Style::default().fg(pal.dim),
        )));
    }
    render_split_scroll(
        f,
        area,
        lines,
        &mut state.split_pane.scroll_y,
        &mut state.split_pane.scroll_x,
    );
}

fn render_split_scroll(
    f: &mut Frame,
    area: Rect,
    lines: Vec<Line<'static>>,
    scroll_y: &mut usize,
    scroll_x: &mut usize,
) {
    let max_y = lines.len().saturating_sub(area.height as usize);
    *scroll_y = (*scroll_y).min(max_y);
    let sy = (*scroll_y).min(u16::MAX as usize) as u16;
    let sx = (*scroll_x).min(u16::MAX as usize) as u16;
    f.render_widget(Paragraph::new(lines).scroll((sy, sx)), area);
}
