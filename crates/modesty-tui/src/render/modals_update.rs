use super::modals::{centered_modal_rect, pct_of_dim, prepare_glass_modal};
use crate::*;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
    Frame,
};

pub(crate) fn format_bytes_human(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn render_update_modal(
    f: &mut Frame,
    area: Rect,
    upd: &mut UpdateModalState,
    spinner_tick: usize,
    pal: Palette,
) {
    let Some(rect) = centered_modal_rect(area, 82, 50, 96, pct_of_dim(area.height, 78), 14, 30)
    else {
        return;
    };
    prepare_glass_modal(f, area, rect, pal);

    let border_col = match upd.phase {
        UpdatePhase::Completed => pal.ok,
        UpdatePhase::Failed => pal.err,
        _ => pal.accent,
    };
    let title = format!(" Modesty Update · github.com/{} ", upd.repo);
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_col))
        .style(Style::default().bg(pal.modal_bg()));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    if inner.width < 10 || inner.height < 6 {
        return;
    }

    let spin = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];

    let chunks = Layout::vertical([
        Constraint::Length(7),
        Constraint::Min(3),
        Constraint::Length(2),
    ])
    .split(inner);

    // Top summary header
    let target_label = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let mut header_lines: Vec<Line<'static>> = vec![
        Line::from(vec![
            Span::styled("  Current : ", Style::default().fg(pal.muted)),
            Span::styled(
                format!("v{}", upd.current_version),
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  ({target_label})"), Style::default().fg(pal.dim)),
        ]),
        Line::from(vec![
            Span::styled("  Binary  : ", Style::default().fg(pal.muted)),
            Span::styled(
                truncate_to_width(
                    &upd.executable_path,
                    inner.width.saturating_sub(14) as usize,
                ),
                Style::default().fg(pal.dim),
            ),
        ]),
    ];

    if let Some(check) = &upd.check {
        let asset_summary = match &check.asset {
            Some(a) => format!("{} ({})", a.name, format_bytes_human(a.size)),
            None => format!("no prebuilt binary for {target_label}"),
        };
        let pre_tag = if check.prerelease {
            " [prerelease]"
        } else {
            ""
        };
        header_lines.push(Line::from(vec![
            Span::styled("  Latest  : ", Style::default().fg(pal.muted)),
            Span::styled(
                format!("{}{pre_tag}", check.tag_name),
                Style::default()
                    .fg(if check.update_available {
                        pal.accent
                    } else {
                        pal.ok
                    })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  ·  {asset_summary}"),
                Style::default().fg(pal.dim),
            ),
        ]));
        let desktop_line_text = match (
            check.desktop_binary_asset.as_ref(),
            check.desktop_assets_archive.as_ref(),
        ) {
            (Some(b), Some(a)) => format!(
                "{} ({}) + {} ({})",
                b.name,
                format_bytes_human(b.size),
                a.name,
                format_bytes_human(a.size)
            ),
            (Some(b), None) => format!("{} ({})", b.name, format_bytes_human(b.size)),
            (None, Some(a)) => format!("{} ({})", a.name, format_bytes_human(a.size)),
            (None, None) => format!("not included in {}", check.tag_name),
        };
        let has_desktop =
            check.desktop_binary_asset.is_some() || check.desktop_assets_archive.is_some();
        header_lines.push(Line::from(vec![
            Span::styled("  Desktop : ", Style::default().fg(pal.muted)),
            Span::styled(
                truncate_to_width(&desktop_line_text, inner.width.saturating_sub(14) as usize),
                Style::default().fg(if has_desktop { pal.ok } else { pal.dim }),
            ),
        ]));
    } else {
        header_lines.push(Line::from(vec![
            Span::styled("  Latest  : ", Style::default().fg(pal.muted)),
            Span::styled("querying GitHub Releases…", Style::default().fg(pal.dim)),
        ]));
        header_lines.push(Line::from(vec![
            Span::styled("  Desktop : ", Style::default().fg(pal.muted)),
            Span::styled(
                "included automatically when published",
                Style::default().fg(pal.dim),
            ),
        ]));
    }

    header_lines.push(Line::from(""));

    // Status / progress line
    let status_line: Line<'static> = match &upd.phase {
        UpdatePhase::Checking => Line::from(vec![
            Span::styled(format!("  {spin} "), Style::default().fg(pal.accent)),
            Span::styled(
                format!("Checking github.com/{}/releases/latest…", upd.repo),
                Style::default().fg(pal.text),
            ),
        ]),
        UpdatePhase::Ready => {
            if let Some(check) = &upd.check {
                if check.asset.is_none() {
                    Line::from(vec![
                        Span::styled("  ⚠ ", Style::default().fg(pal.warn)),
                        Span::styled(
                            format!(
                                "Release {} has no asset for {}-{}",
                                check.tag_name, check.target_os, check.target_arch
                            ),
                            Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
                        ),
                    ])
                } else if check.update_available {
                    Line::from(vec![
                        Span::styled("  ✦ ", Style::default().fg(pal.accent)),
                        Span::styled(
                            format!(
                                "Update available: v{} → {} — press [Enter] or [i] to install",
                                check.current_version, check.tag_name
                            ),
                            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                        ),
                    ])
                } else {
                    Line::from(vec![
                        Span::styled("  ✓ ", Style::default().fg(pal.ok)),
                        Span::styled(
                            format!(
                                "Up to date (v{} == {}) — press [f] to force reinstall",
                                check.current_version, check.tag_name
                            ),
                            Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
                        ),
                    ])
                }
            } else {
                Line::from(Span::styled("  Ready", Style::default().fg(pal.dim)))
            }
        }
        UpdatePhase::Downloading {
            asset_name,
            downloaded_bytes,
            total_bytes,
        } => {
            let bar_w = 22usize;
            if let Some(tot) = total_bytes.filter(|&t| t > 0) {
                let pct = ((*downloaded_bytes as f64 / tot as f64) * 100.0).clamp(0.0, 100.0);
                let filled = ((pct / 100.0) * bar_w as f64).round() as usize;
                let empty = bar_w.saturating_sub(filled);
                Line::from(vec![
                    Span::styled(format!("  {spin} "), Style::default().fg(pal.accent)),
                    Span::styled("█".repeat(filled), Style::default().fg(pal.accent)),
                    Span::styled("░".repeat(empty), Style::default().fg(pal.border)),
                    Span::styled(
                        format!(
                            " {:3.0}% · {} / {} ({})",
                            pct,
                            format_bytes_human(*downloaded_bytes),
                            format_bytes_human(tot),
                            asset_name
                        ),
                        Style::default().fg(pal.text),
                    ),
                ])
            } else {
                Line::from(vec![
                    Span::styled(format!("  {spin} "), Style::default().fg(pal.accent)),
                    Span::styled(
                        format!(
                            "Downloading {} ({})…",
                            asset_name,
                            format_bytes_human(*downloaded_bytes)
                        ),
                        Style::default().fg(pal.text),
                    ),
                ])
            }
        }
        UpdatePhase::Verifying => Line::from(vec![
            Span::styled(format!("  {spin} "), Style::default().fg(pal.tir)),
            Span::styled("Verifying SHA-256 checksum…", Style::default().fg(pal.text)),
        ]),
        UpdatePhase::SmokeTesting => Line::from(vec![
            Span::styled(format!("  {spin} "), Style::default().fg(pal.tir)),
            Span::styled(
                "Running `--version` smoke test on downloaded binary…",
                Style::default().fg(pal.text),
            ),
        ]),
        UpdatePhase::Installing => Line::from(vec![
            Span::styled(format!("  {spin} "), Style::default().fg(pal.accent)),
            Span::styled(
                "Atomically replacing Modesty binary (with .prev backup)…",
                Style::default().fg(pal.text),
            ),
        ]),
        UpdatePhase::Completed => {
            let tag = upd
                .result
                .as_ref()
                .map(|r| r.tag_name.as_str())
                .unwrap_or("latest");
            Line::from(vec![
                Span::styled("  ✓ ", Style::default().fg(pal.ok)),
                Span::styled(
                    format!("Updated to {tag}! Press [R] to restart Modesty now."),
                    Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
                ),
            ])
        }
        UpdatePhase::Failed => {
            let err = upd.error.as_deref().unwrap_or("Update failed");
            Line::from(vec![
                Span::styled("  ⚠ ", Style::default().fg(pal.err)),
                Span::styled(
                    truncate_to_width(err, inner.width.saturating_sub(6) as usize),
                    Style::default().fg(pal.err).add_modifier(Modifier::BOLD),
                ),
            ])
        }
    };
    header_lines.push(status_line);
    f.render_widget(Paragraph::new(header_lines), chunks[0]);

    // Middle scrollable panel: Activity Log + Release Notes
    let body_block = Block::default()
        .title(" Release Notes & Update Log (j/k or PgUp/PgDn scroll) ")
        .borders(Borders::TOP)
        .border_style(Style::default().fg(pal.border));
    let body_inner = body_block.inner(chunks[1]);
    f.render_widget(body_block, chunks[1]);

    let mut body_lines: Vec<Line<'static>> = Vec::new();
    for entry in &upd.log {
        let style = if entry.starts_with("✓") {
            Style::default().fg(pal.ok)
        } else if entry.starts_with("✗") {
            Style::default().fg(pal.err)
        } else {
            Style::default().fg(pal.dim)
        };
        body_lines.push(Line::from(Span::styled(format!("  {entry}"), style)));
    }
    if let Some(check) = &upd.check {
        if !check.release_notes.trim().is_empty() {
            body_lines.push(Line::from(""));
            body_lines.push(Line::from(Span::styled(
                format!("  ── {} ──", check.release_name),
                Style::default()
                    .fg(pal.secondary)
                    .add_modifier(Modifier::BOLD),
            )));
            for nl in check.release_notes.lines() {
                body_lines.push(Line::from(Span::styled(
                    format!("  {nl}"),
                    Style::default().fg(pal.text),
                )));
            }
        }
    }

    let max_body_scroll = body_lines.len().saturating_sub(body_inner.height as usize);
    if upd.scroll > max_body_scroll {
        upd.scroll = max_body_scroll;
    }
    let visible: Vec<Line<'static>> = body_lines.into_iter().skip(upd.scroll).collect();
    f.render_widget(
        Paragraph::new(visible).wrap(Wrap { trim: false }),
        body_inner,
    );

    // Bottom footer actions
    let footer_block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(pal.border));
    let footer_inner = footer_block.inner(chunks[2]);
    f.render_widget(footer_block, chunks[2]);

    let hints = match upd.phase {
        UpdatePhase::Completed => {
            "  [R] Restart into new build   [f] Reinstall   [r] Re-check   [Esc] Close"
        }
        _ if upd.phase.is_busy() => {
            "  Update running in background…   [j/k] Scroll   [Esc] Hide (keeps running)"
        }
        _ => "  [Enter/i] Install update   [f] Force reinstall   [r] Re-check   [Esc] Close",
    };
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            hints,
            Style::default().fg(pal.muted),
        ))),
        footer_inner,
    );
}
