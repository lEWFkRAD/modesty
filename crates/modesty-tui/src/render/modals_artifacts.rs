//! Ratatui rendering for the in-terminal Artifact Viewer modal (`Ctrl+O` / `/artifacts` / `/view`).

use super::modals::{centered_modal_rect, pct_of_dim, prepare_glass_modal};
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
    ArtifactItem, ArtifactKind, ArtifactModalState, ArtifactViewMode, PixelStatus,
};
use crate::{
    display_width, rgb_of, sanitize_single_line, truncate_to_width, AppState, Palette,
    SPINNER_FRAMES,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph},
    Frame,
};

pub(crate) fn render_artifacts_modal(
    f: &mut Frame,
    area: Rect,
    art: &mut ArtifactModalState,
    state: &mut AppState,
    pal: Palette,
) {
    let modal_rect = if art.fullscreen {
        area
    } else {
        let Some(r) = centered_modal_rect(area, 94, 58, 168, pct_of_dim(area.height, 90), 14, 62)
        else {
            return;
        };
        r
    };
    if modal_rect.width < 12 || modal_rect.height < 6 {
        return;
    }

    if !art.fullscreen {
        prepare_glass_modal(f, area, modal_rect, pal);
    } else {
        f.render_widget(Clear, modal_rect);
        if pal.bg != Color::Reset {
            f.render_widget(
                Block::default().style(Style::default().bg(pal.bg)),
                modal_rect,
            );
        }
    }

    art.clamp_selection();
    let filtered = art.filtered_indices();
    let scope_tag = if art.scope_all {
        "All Sessions"
    } else {
        "Session"
    };
    let title = format!(
        " Artifact Viewer · {} ({} items · Filter: {}) ",
        scope_tag,
        filtered.len(),
        art.filter.label()
    );
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent));
    let inner = block.inner(modal_rect);
    f.render_widget(block, modal_rect);

    if inner.width < 8 || inner.height < 4 {
        return;
    }

    // Reserve bottom 1-row footer bar for keybinding hints
    let v_chunks = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).split(inner);
    let body_area = v_chunks[0];
    let footer_area = v_chunks[1];

    render_footer_bar(f, footer_area, art, pal);

    if filtered.is_empty() {
        let empty = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No artifacts found in this view.",
                Style::default().fg(pal.muted).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Supported artifacts: HTML pages, SVG graphics, Mermaid & ASCII diagrams, .sdoc, Markdown, images, and written/attached files.",
                Style::default().fg(pal.dim),
            )),
            Line::from(Span::styled(
                "  Tip: Press [a] to scan all sessions, [f] to change filter, or run `/view <path>` to inspect any local file.",
                Style::default().fg(pal.tir),
            )),
        ];
        f.render_widget(Paragraph::new(empty), body_area);
        return;
    }

    let show_list = !art.fullscreen && body_area.width >= 76;
    if show_list {
        let list_w = (body_area.width / 3).clamp(24, 34);
        let cols = Layout::horizontal([
            Constraint::Length(list_w),
            Constraint::Length(1),
            Constraint::Min(24),
        ])
        .split(body_area);

        render_artifact_list(f, cols[0], art, &filtered, pal);

        // Vertical separator
        let sep_lines: Vec<Line<'static>> = (0..cols[1].height)
            .map(|_| Line::from(Span::styled("│", Style::default().fg(pal.border))))
            .collect();
        f.render_widget(Paragraph::new(sep_lines), cols[1]);

        render_artifact_preview(f, cols[2], art, state, pal);
    } else {
        render_artifact_preview(f, body_area, art, state, pal);
    }
}

fn render_artifact_list(
    f: &mut Frame,
    area: Rect,
    art: &ArtifactModalState,
    filtered: &[usize],
    pal: Palette,
) {
    if area.height == 0 || area.width < 6 {
        return;
    }
    let chunks = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(area);
    let header = Line::from(vec![
        Span::styled(
            " Items ",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("({}/{})", art.selected + 1, filtered.len()),
            Style::default().fg(pal.dim),
        ),
    ]);
    f.render_widget(Paragraph::new(header), chunks[0]);

    let list_h = (chunks[1].height as usize).max(1);
    let rows_per_item = 2usize;
    let max_visible = (list_h / rows_per_item).max(1);
    let start = art
        .selected
        .saturating_sub(max_visible.saturating_sub(1))
        .min(filtered.len().saturating_sub(max_visible));
    let avail_w = area.width.saturating_sub(2) as usize;

    let items: Vec<ListItem<'static>> = filtered
        .iter()
        .enumerate()
        .skip(start)
        .take(max_visible)
        .filter_map(|(pos, &idx)| {
            let item = art.all_items.get(idx)?;
            let is_sel = pos == art.selected;
            let badge_color = kind_badge_color(item.kind, pal);
            let badge = format!(" {:<4} ", item.kind.badge());
            let title_budget = avail_w.saturating_sub(display_width(&badge) + 2);
            let title = truncate_to_width(&item.title, title_budget);
            let sub = truncate_to_width(&item.subtitle, avail_w.saturating_sub(2));

            let line1 = if is_sel {
                Line::from(vec![
                    Span::styled(
                        badge,
                        Style::default()
                            .fg(pal.accent_fg)
                            .bg(pal.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" {title}"),
                        Style::default()
                            .fg(pal.accent_fg)
                            .bg(pal.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                ])
            } else {
                Line::from(vec![
                    Span::styled(
                        badge,
                        Style::default()
                            .fg(badge_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!(" {title}"), Style::default().fg(pal.text)),
                ])
            };
            let line2 = Line::from(Span::styled(
                format!("  {sub}"),
                Style::default().fg(if is_sel { pal.accent } else { pal.dim }),
            ));
            Some(ListItem::new(vec![line1, line2]))
        })
        .collect();

    f.render_widget(List::new(items), chunks[1]);
}

fn kind_badge_color(kind: ArtifactKind, pal: Palette) -> Color {
    match kind {
        ArtifactKind::Html => pal.accent,
        ArtifactKind::Svg | ArtifactKind::Image | ArtifactKind::Chart => pal.tir,
        ArtifactKind::Mermaid | ArtifactKind::Math | ArtifactKind::Diagram => pal.secondary,
        ArtifactKind::Sdoc | ArtifactKind::Markdown => pal.ok,
        ArtifactKind::File | ArtifactKind::Code => pal.muted,
    }
}

fn render_artifact_preview(
    f: &mut Frame,
    area: Rect,
    art: &mut ArtifactModalState,
    state: &mut AppState,
    pal: Palette,
) {
    let spinner_tick = state.spinner_tick;
    let no_color = state.no_color;
    let Some(item) = art.current_item().cloned() else {
        return;
    };
    if area.height < 3 || area.width < 8 {
        return;
    }

    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .split(area);

    render_preview_toolbar(f, chunks[0], &item, art, pal);
    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(chunks[1].width as usize),
            Style::default().fg(pal.border),
        )),
        chunks[1],
    );

    let view_area = chunks[2];
    let view_w = view_area.width as usize;
    let view_h = view_area.height as usize;

    if item.file_path.is_some() && matches!(item.language.as_deref(), Some("csv" | "pdf")) {
        let (header, rows) = if item.language.as_deref() == Some("pdf") {
            let pages: Vec<_> = item.content.split('\x0c').collect();
            art.page = art.page.min(pages.len() - 1);
            (
                format!(
                    " PDF   {}/{}   b previous · n next",
                    art.page + 1,
                    pages.len()
                ),
                pages[art.page]
                    .lines()
                    .map(String::from)
                    .collect::<Vec<_>>(),
            )
        } else {
            (
                String::from(" CSV   preview · 1,000 rows × 64 cols · ← → pan"),
                crate::artifacts::drawer::table(&item.content),
            )
        };
        let parts = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(view_area);
        f.render_widget(
            Paragraph::new(header).style(Style::default().fg(pal.dim)),
            parts[0],
        );
        render_scrollable_lines(
            f,
            parts[1],
            rows.into_iter().map(Line::from).collect(),
            &mut art.scroll_y,
            &mut art.scroll_x,
        );
        return;
    }
    match art.view_mode {
        ArtifactViewMode::Pixel if item.kind.supports_pixel() => {
            let status = art.pixel_cache.get(&item.id).cloned();
            match status {
                Some(PixelStatus::Ready(img)) if state.gfx_protocol.is_native() && !no_color => {
                    let canvas_h = view_h.saturating_sub(1).max(1);
                    let metrics = state.cell_metrics;
                    let (base_cols, base_rows, base_px_w, base_px_h) =
                        fit_image_cells(img.width, img.height, view_w, canvas_h, metrics);
                    let zoom = if art.zoom_pct == 0 {
                        100u32
                    } else {
                        art.zoom_pct as u32
                    };
                    let zoomed_cols = ((base_cols as u32 * zoom) / 100).max(1) as usize;
                    let zoomed_rows = ((base_rows as u32 * zoom) / 100).max(1) as usize;
                    let max_sx = zoomed_cols.saturating_sub(view_w);
                    let max_sy = zoomed_rows.saturating_sub(canvas_h);
                    art.scroll_x = art.scroll_x.min(max_sx);
                    art.scroll_y = art.scroll_y.min(max_sy);

                    let draw_cols = zoomed_cols.min(view_w);
                    let draw_rows = zoomed_rows.min(canvas_h);
                    let x_off = view_w.saturating_sub(draw_cols) / 2;
                    let y_off = canvas_h.saturating_sub(draw_rows) / 2;

                    let crop_x = (art.scroll_x as u64 * img.width as u64 / zoomed_cols as u64)
                        .min(img.width.saturating_sub(1) as u64)
                        as u32;
                    let crop_y = (art.scroll_y as u64 * img.height as u64 / zoomed_rows as u64)
                        .min(img.height.saturating_sub(1) as u64)
                        as u32;
                    let crop_w = ((draw_cols as u64 * img.width as u64 / zoomed_cols as u64)
                        as u32)
                        .max(1)
                        .min(img.width.saturating_sub(crop_x).max(1));
                    let crop_h = ((draw_rows as u64 * img.height as u64 / zoomed_rows as u64)
                        as u32)
                        .max(1)
                        .min(img.height.saturating_sub(crop_y).max(1));
                    let target_px_w = ((draw_cols as u64 * (base_px_w as u64 * zoom as u64 / 100)
                        / zoomed_cols as u64) as u32)
                        .max(1)
                        .min((draw_cols as u32) * (metrics.cell_w as u32));
                    let target_px_h = ((draw_rows as u64 * (base_px_h as u64 * zoom as u64 / 100)
                        / zoomed_rows as u64) as u32)
                        .max(1)
                        .min((draw_rows as u32) * (metrics.cell_h as u32));

                    let bg_rgb = rgb_of(pal.bg).unwrap_or((24, 24, 28));
                    state.frame_overlays.push(ImageOverlay {
                        artifact_id: item.id.clone(),
                        rect: Rect::new(
                            view_area.x.saturating_add(x_off as u16),
                            view_area.y.saturating_add(y_off as u16),
                            draw_cols as u16,
                            draw_rows as u16,
                        ),
                        crop: PixelCrop {
                            x: crop_x,
                            y: crop_y,
                            w: crop_w,
                            h: crop_h,
                        },
                        target_px_w,
                        target_px_h,
                        bg_rgb,
                    });

                    let zoom_label = if art.zoom_pct == 0 {
                        "Fit".to_string()
                    } else {
                        format!("{}%", art.zoom_pct)
                    };
                    let pan_note = if max_sx > 0 || max_sy > 0 {
                        format!(
                            " · pan ({}/{}, {}/{})",
                            art.scroll_x, max_sx, art.scroll_y, max_sy
                        )
                    } else {
                        String::new()
                    };
                    let meta_line = Line::from(Span::styled(
                        format!(
                            " {}x{} px · {} · {} · Zoom {}{}",
                            img.width,
                            img.height,
                            img.backend_label,
                            state.gfx_protocol.label(),
                            zoom_label,
                            pan_note
                        ),
                        Style::default().fg(pal.dim),
                    ));
                    if view_h > 1 {
                        let meta_rect = Rect::new(
                            view_area.x,
                            view_area.y.saturating_add(canvas_h as u16),
                            view_area.width,
                            1,
                        );
                        f.render_widget(Paragraph::new(meta_line), meta_rect);
                    }
                }
                Some(PixelStatus::Ready(img)) => {
                    let canvas_h = view_h.saturating_sub(1).max(1);
                    let (mut lines, max_sx, max_sy) = render_pixel_canvas(
                        &img,
                        PixelCanvasView {
                            view_cols: view_w,
                            view_rows: canvas_h,
                            zoom_pct: art.zoom_pct,
                            scroll_x: art.scroll_x,
                            scroll_y: art.scroll_y,
                            pal,
                            no_color,
                        },
                    );
                    art.scroll_x = art.scroll_x.min(max_sx);
                    art.scroll_y = art.scroll_y.min(max_sy);

                    let zoom_label = if art.zoom_pct == 0 {
                        "Fit".to_string()
                    } else {
                        format!("{}%", art.zoom_pct)
                    };
                    let pan_note = if max_sx > 0 || max_sy > 0 {
                        format!(
                            " · pan ({}/{}, {}/{})",
                            art.scroll_x, max_sx, art.scroll_y, max_sy
                        )
                    } else {
                        String::new()
                    };
                    let meta_line = Line::from(Span::styled(
                        format!(
                            " {}x{} px · {} · Zoom {}{}",
                            img.width, img.height, img.backend_label, zoom_label, pan_note
                        ),
                        Style::default().fg(pal.dim),
                    ));
                    let canvas_rect =
                        Rect::new(view_area.x, view_area.y, view_area.width, canvas_h as u16);
                    f.render_widget(Paragraph::new(std::mem::take(&mut lines)), canvas_rect);
                    if view_h > 1 {
                        let meta_rect = Rect::new(
                            view_area.x,
                            view_area.y.saturating_add(canvas_h as u16),
                            view_area.width,
                            1,
                        );
                        f.render_widget(Paragraph::new(meta_line), meta_rect);
                    }
                }
                Some(PixelStatus::Loading) | None => {
                    let spin = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];
                    let mut lines = vec![
                        Line::from(vec![
                            Span::styled(
                                format!(" {spin} "),
                                Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!(
                                    "Rendering {} pixel preview in background (instant text preview below)...",
                                    item.kind.badge()
                                ),
                                Style::default().fg(pal.tir),
                            ),
                        ]),
                        Line::from(""),
                    ];
                    lines.extend(render_instant_reader(&item, view_w, pal));
                    render_scrollable_lines(
                        f,
                        view_area,
                        lines,
                        &mut art.scroll_y,
                        &mut art.scroll_x,
                    );
                }
                Some(PixelStatus::Failed(err)) => {
                    let mut lines = vec![
                        Line::from(vec![
                            Span::styled(" ⚠ ", Style::default().fg(pal.warn)),
                            Span::styled(sanitize_single_line(&err), Style::default().fg(pal.warn)),
                        ]),
                        Line::from(""),
                    ];
                    lines.extend(render_instant_reader(&item, view_w, pal));
                    render_scrollable_lines(
                        f,
                        view_area,
                        lines,
                        &mut art.scroll_y,
                        &mut art.scroll_x,
                    );
                }
            }
        }
        ArtifactViewMode::Reader | ArtifactViewMode::Pixel => {
            let lines = render_instant_reader(&item, view_w, pal);
            render_scrollable_lines(f, view_area, lines, &mut art.scroll_y, &mut art.scroll_x);
        }
        ArtifactViewMode::Source => {
            let lines = render_source_lines(&item.content, item.language.as_deref(), pal);
            render_scrollable_lines(f, view_area, lines, &mut art.scroll_y, &mut art.scroll_x);
        }
    }
}

fn render_instant_reader(item: &ArtifactItem, width: usize, pal: Palette) -> Vec<Line<'static>> {
    match item.kind {
        ArtifactKind::Html => render_html_reader(&item.content, width, pal),
        ArtifactKind::Mermaid => render_mermaid_ascii(&item.content, width, pal),
        ArtifactKind::Chart => render_chart_ascii(&item.content, width, pal),
        ArtifactKind::Math => render_math_unicode(&item.content, pal),
        ArtifactKind::Diagram => render_ascii_diagram(&item.content, pal),
        ArtifactKind::Svg => render_svg_summary(&item.content, pal),
        ArtifactKind::Sdoc => render_sdoc_reader(&item.content, width, pal),
        ArtifactKind::Markdown => render_markdown_document(&item.content, width, pal),
        ArtifactKind::Image => {
            let path_str = item
                .file_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(inline)".to_string());
            vec![
                Line::from(vec![
                    Span::styled(" ◆ Image: ", Style::default().fg(pal.accent)),
                    Span::styled(
                        item.title.clone(),
                        Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("   Path:  ", Style::default().fg(pal.dim)),
                    Span::styled(
                        sanitize_single_line(&path_str),
                        Style::default().fg(pal.muted),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("   Info:  ", Style::default().fg(pal.dim)),
                    Span::styled(item.subtitle.clone(), Style::default().fg(pal.muted)),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "   Press [1] for true-color half-block Pixel view.",
                    Style::default().fg(pal.tir),
                )),
            ]
        }
        ArtifactKind::File | ArtifactKind::Code => {
            render_source_lines(&item.content, item.language.as_deref(), pal)
        }
    }
}

fn render_preview_toolbar(
    f: &mut Frame,
    area: Rect,
    item: &ArtifactItem,
    art: &ArtifactModalState,
    pal: Palette,
) {
    let pill = |label: &str, active: bool| -> Span<'static> {
        if active {
            Span::styled(
                format!(" {label} "),
                Style::default()
                    .fg(pal.accent_fg)
                    .bg(pal.accent)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(format!(" {label} "), Style::default().fg(pal.muted))
        }
    };

    let mut spans: Vec<Span<'static>> = vec![
        Span::styled(
            format!(" [{}] ", item.kind.badge()),
            Style::default()
                .fg(kind_badge_color(item.kind, pal))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            truncate_to_width(&item.title, (area.width as usize / 3).max(14)),
            Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ", Style::default()),
    ];

    if item.kind.supports_pixel() {
        spans.push(pill("1:Pixel", art.view_mode == ArtifactViewMode::Pixel));
    }
    if !matches!(item.kind, ArtifactKind::File | ArtifactKind::Code) {
        spans.push(pill(
            "2:Rendered",
            art.view_mode == ArtifactViewMode::Reader,
        ));
    }
    if item.kind != ArtifactKind::Image {
        spans.push(pill("3:Source", art.view_mode == ArtifactViewMode::Source));
    }

    if art.fullscreen {
        spans.push(Span::styled(
            "  [FULL]",
            Style::default().fg(pal.tir).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(st) = item.session_title.as_deref() {
        spans.push(Span::styled(
            format!("  · {}", truncate_to_width(st, 22)),
            Style::default().fg(pal.dim),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_scrollable_lines(
    f: &mut Frame,
    area: Rect,
    lines: Vec<Line<'static>>,
    scroll_y: &mut usize,
    scroll_x: &mut usize,
) {
    let view_h = area.height as usize;
    let max_y = lines.len().saturating_sub(view_h);
    *scroll_y = (*scroll_y).min(max_y);
    let max_line_w = lines
        .iter()
        .map(|l| {
            let txt: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            display_width(&txt)
        })
        .max()
        .unwrap_or(0);
    let max_x = max_line_w.saturating_sub(area.width as usize);
    *scroll_x = (*scroll_x).min(max_x);

    let sy = (*scroll_y).min(u16::MAX as usize) as u16;
    let sx = (*scroll_x).min(u16::MAX as usize) as u16;
    f.render_widget(Paragraph::new(lines).scroll((sy, sx)), area);
}

fn render_footer_bar(f: &mut Frame, area: Rect, art: &ArtifactModalState, pal: Palette) {
    let hint = if art.view_mode == ArtifactViewMode::Pixel {
        " c copy · p path · o open · X ZIP · ↑/↓ item · Tab/1-3 mode · +/-/0 zoom · ←↑↓→/hjkl pan · z full · a scope · f filter · r reload · Esc close"
    } else {
        " c copy · p path · o open · X ZIP · ↑/↓ item · Tab/1-3 mode · PgUp/Dn/J/K scroll · ←/→ pan · z full · a scope · f filter · r reload · Esc close"
    };
    f.render_widget(
        Paragraph::new(Span::styled(
            truncate_to_width(hint, area.width as usize),
            Style::default().fg(pal.dim),
        )),
        area,
    );
}
