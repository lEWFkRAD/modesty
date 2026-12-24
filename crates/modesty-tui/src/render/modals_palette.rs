//! Ratatui renderers for Command Palette (`Ctrl+P`), Live Theme Picker (`/theme`),
//! `@file` composer popover, and in-transcript Search bar (`Ctrl+R`).

use super::modals::{
    centered_modal_rect, paint_glass_shadow, paint_modal_glass_sheen, prepare_glass_modal,
};
use crate::palette_search::{active_at_mention, match_at_files, PaletteModalState, ALL_TUI_THEMES};
use crate::{truncate_to_width, AppState, Palette, TuiTheme};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph},
    Frame,
};

pub(crate) fn render_command_palette_modal(
    f: &mut Frame,
    area: Rect,
    pm: &PaletteModalState,
    state: &AppState,
    pal: Palette,
) {
    let filtered = pm.filtered_indices();
    let desired_h = (pm.entries.len().min(14) as u16).saturating_add(5);
    let Some(rect) = centered_modal_rect(area, 88, 48, 124, desired_h, 8, 20) else {
        return;
    };
    prepare_glass_modal(f, area, rect, pal);

    let modal_bg = pal.modal_bg();
    let block = Block::default()
        .title(Span::styled(
            format!(" ✦ Commands  ·  {} ", filtered.len()),
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            if rect.width >= 42 {
                " ↑↓ Move   Enter Select   Esc Close "
            } else {
                " Enter Select   Esc Close "
            },
            Style::default().fg(pal.dim),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .style(Style::default().bg(modal_bg));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    paint_modal_glass_sheen(f, rect, state.modal_opened_at, pal, state.motion_enabled);
    if inner.height < 3 || inner.width < 10 {
        return;
    }

    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .split(inner);

    let prompt = Line::from(vec![
        Span::styled(" ⌕ ", Style::default().fg(pal.accent)),
        if pm.query.is_empty() {
            Span::styled(
                if inner.width >= 52 {
                    "Search commands, themes, models and sessions"
                } else {
                    "Type to filter…"
                },
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
            )
        } else {
            Span::styled(
                format!("{}▏", pm.query),
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            )
        },
    ]);
    f.render_widget(Paragraph::new(prompt), chunks[0]);
    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(chunks[1].width as usize),
            Style::default().fg(pal.hairline),
        )),
        chunks[1],
    );

    if filtered.is_empty() {
        f.render_widget(
            Paragraph::new(Span::styled(
                "  No matches. Try fewer letters.",
                Style::default().fg(pal.dim).add_modifier(Modifier::ITALIC),
            )),
            chunks[2],
        );
        return;
    }

    let max_vis = (chunks[2].height as usize).max(1);
    let sel = pm.selected.min(filtered.len().saturating_sub(1));
    let start = sel
        .saturating_sub(max_vis.saturating_sub(1))
        .min(filtered.len().saturating_sub(max_vis));
    let avail_w = chunks[2].width as usize;
    // The name column is as wide as the longest listed name, so descriptions
    // get every column that names do not need.
    let longest_title = filtered
        .iter()
        .filter_map(|&idx| pm.entries.get(idx))
        .map(|e| crate::display_width(&e.title))
        .max()
        .unwrap_or(12);
    let title_w = longest_title.clamp(12, (avail_w.saturating_sub(10) / 2).clamp(12, 34));

    let items: Vec<ListItem<'static>> = filtered
        .iter()
        .enumerate()
        .skip(start)
        .take(max_vis)
        .filter_map(|(pos, &idx)| {
            let e = pm.entries.get(idx)?;
            let is_sel = pos == sel;
            let cat_color = match e.category {
                "CMD" => pal.accent,
                "THEME" => pal.secondary,
                "MODEL" => pal.tir,
                "ART" => pal.ok,
                _ => pal.muted,
            };
            let detail_w = avail_w.saturating_sub(title_w + 12);
            let mut title = truncate_to_width(&e.title, title_w);
            title.push_str(&" ".repeat(title_w.saturating_sub(crate::display_width(&title))));
            let detail = truncate_to_width(&e.detail, detail_w);

            let line = if is_sel {
                Line::from(vec![
                    Span::styled(
                        format!(" {:<5} ", e.category),
                        Style::default()
                            .fg(pal.accent_fg)
                            .bg(pal.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" {title}  "),
                        Style::default()
                            .fg(pal.accent_fg)
                            .bg(pal.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(detail, Style::default().fg(pal.accent_fg).bg(pal.accent)),
                ])
            } else {
                Line::from(vec![
                    Span::styled(
                        format!(" {:<5} ", e.category),
                        Style::default().fg(cat_color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!(" {title}  "), Style::default().fg(pal.text)),
                    Span::styled(detail, Style::default().fg(pal.dim)),
                ])
            };
            Some(ListItem::from(line).style(if is_sel {
                Style::default().bg(pal.accent).fg(pal.accent_fg)
            } else {
                Style::default()
            }))
        })
        .collect();

    f.render_widget(List::new(items), chunks[2]);
}

pub(crate) fn render_theme_picker_modal(
    f: &mut Frame,
    area: Rect,
    selected: usize,
    active_theme: TuiTheme,
    state: &AppState,
    pal: Palette,
) {
    let desired_h = (ALL_TUI_THEMES.len() as u16).saturating_add(7);
    let Some(rect) = centered_modal_rect(area, 62, 46, 70, desired_h, 9, 18) else {
        return;
    };
    prepare_glass_modal(f, area, rect, pal);

    let modal_bg = pal.modal_bg();
    let block = Block::default()
        .title(Span::styled(
            " ◐ Live Theme Picker · ↑↓ preview · Enter apply · Esc revert ",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .style(Style::default().bg(modal_bg));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    paint_modal_glass_sheen(f, rect, state.modal_opened_at, pal, state.motion_enabled);
    if inner.height < 3 || inner.width < 12 {
        return;
    }

    let show_preview = inner.height >= (ALL_TUI_THEMES.len() as u16) + 3;
    let chunks = if show_preview {
        Layout::vertical([
            Constraint::Min(ALL_TUI_THEMES.len() as u16),
            Constraint::Length(1),
            Constraint::Length(2),
        ])
        .split(inner)
    } else {
        Layout::vertical([Constraint::Min(1)]).split(inner)
    };

    let items: Vec<ListItem<'static>> = ALL_TUI_THEMES
        .iter()
        .enumerate()
        .map(|(i, &theme)| {
            let tp = theme.palette();
            let is_sel = i == selected;
            let mark = if theme == active_theme { "●" } else { " " };
            let name_style = if is_sel {
                Style::default()
                    .fg(pal.accent_fg)
                    .bg(pal.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.text)
            };
            ListItem::from(Line::from(vec![
                Span::styled(format!(" {mark} {:<13} ", theme.as_str()), name_style),
                Span::raw(" "),
                Span::styled("██", Style::default().fg(tp.accent)),
                Span::raw(" "),
                Span::styled("██", Style::default().fg(tp.secondary)),
                Span::raw(" "),
                Span::styled("██", Style::default().fg(tp.tir)),
                Span::raw(" "),
                Span::styled("██", Style::default().fg(tp.ok)),
                Span::raw(" "),
                Span::styled("██", Style::default().fg(tp.warn)),
                Span::raw(" "),
                Span::styled("██", Style::default().fg(tp.err)),
            ]))
        })
        .collect();
    f.render_widget(List::new(items), chunks[0]);

    if show_preview && chunks.len() >= 3 {
        f.render_widget(
            Paragraph::new(Span::styled(
                "─".repeat(chunks[1].width as usize),
                Style::default().fg(pal.hairline),
            )),
            chunks[1],
        );
        let preview_lines = vec![
            Line::from(vec![
                Span::styled(
                    " ✦ ",
                    Style::default()
                        .fg(pal.asst_tag)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("Glass preview ", Style::default().fg(pal.text)),
                Span::styled(
                    " fn glow() ",
                    Style::default().fg(pal.code_fg).bg(pal.code_bg),
                ),
                Span::styled("  ✓ ok", Style::default().fg(pal.ok)),
                Span::styled("  ⚡ tir", Style::default().fg(pal.tir)),
            ]),
            Line::from(vec![
                Span::styled(" ▎ ", Style::default().fg(pal.user_tag)),
                Span::styled(
                    "Surface & border tokens active live across the viewport",
                    Style::default().fg(pal.muted),
                ),
            ]),
        ];
        f.render_widget(Paragraph::new(preview_lines), chunks[2]);
    }
}

/// Floating `@file` autocomplete popover positioned just above the input hairline.
pub(crate) fn render_at_file_hints(f: &mut Frame, conv_area: Rect, state: &AppState) {
    if conv_area.width < 20 || conv_area.height < 4 {
        return;
    }
    let byte_idx = state.cursor_byte_idx();
    let Some((_, query)) = active_at_mention(&state.input, byte_idx) else {
        return;
    };
    let Some(files) = state.workspace_files.as_deref() else {
        return;
    };
    let matches = match_at_files(files, &query, 8);
    if matches.is_empty() {
        return;
    }
    let pal = state.palette();
    let h = (matches.len() as u16 + 2).min(conv_area.height);
    let w = conv_area.width.clamp(24, 68);
    let rect = Rect::new(
        conv_area
            .x
            .saturating_add(2)
            .min(conv_area.right().saturating_sub(w)),
        conv_area.bottom().saturating_sub(h),
        w.min(conv_area.width),
        h,
    );
    paint_glass_shadow(f, conv_area, rect, pal);
    f.render_widget(Clear, rect);
    let modal_bg = pal.modal_bg();
    let block = Block::default()
        .title(Span::styled(
            format!(
                " @file · {} matches · ↑↓ select · Tab complete ",
                matches.len()
            ),
            Style::default().fg(pal.tir).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.tir))
        .style(Style::default().bg(modal_bg));
    let sel = state.at_hint_selected.min(matches.len().saturating_sub(1));
    let inner_w = rect.width.saturating_sub(2) as usize;
    let items: Vec<ListItem<'static>> = matches
        .iter()
        .enumerate()
        .map(|(i, path)| {
            if i == sel {
                let mut label =
                    format!(" ▸ @{}", truncate_to_width(path, inner_w.saturating_sub(5)));
                label.push_str(&" ".repeat(inner_w.saturating_sub(crate::display_width(&label))));
                ListItem::from(Line::from(Span::styled(
                    label,
                    Style::default()
                        .fg(pal.accent_fg)
                        .bg(pal.tir)
                        .add_modifier(Modifier::BOLD),
                )))
            } else {
                ListItem::from(Line::from(Span::styled(
                    format!("   @{}", truncate_to_width(path, inner_w.saturating_sub(5))),
                    Style::default().fg(pal.text).bg(modal_bg),
                )))
            }
        })
        .collect();
    f.render_widget(List::new(items).block(block), rect);
}

/// 1-row in-transcript search bar (`Ctrl+R` / `/find`).
pub(crate) fn render_search_bar(f: &mut Frame, area: Rect, state: &AppState) {
    if area.height == 0 || area.width < 12 {
        return;
    }
    let pal = state.palette();
    let count_txt = if state.search.query.trim().is_empty() {
        "type to search".to_string()
    } else if state.search.match_rows.is_empty() {
        "0 matches".to_string()
    } else {
        format!(
            "{}/{} matches",
            state.search.current_match + 1,
            state.search.match_rows.len()
        )
    };
    let line = Line::from(vec![
        Span::styled(
            " ⌕ Find: ",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{}▏", state.search.query),
            Style::default().fg(pal.text),
        ),
        Span::styled(
            format!("  [{count_txt} · Enter next · ↑ prev · Esc close]"),
            Style::default().fg(pal.dim),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

/// 1-row attachment strip above the composer when clipboard/local images are queued.
pub(crate) fn render_image_attach_strip(f: &mut Frame, area: Rect, state: &AppState) {
    if area.height == 0 || area.width < 12 || state.pending_images.is_empty() {
        return;
    }
    let pal = state.palette();
    let mut spans: Vec<Span<'static>> = vec![Span::styled(
        " 🖼 Vision: ",
        Style::default().fg(pal.tir).add_modifier(Modifier::BOLD),
    )];
    for (idx, img) in state.pending_images.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            format!(
                " [{} · {}x{}] ",
                img.label, img.decoded.width, img.decoded.height
            ),
            Style::default()
                .fg(pal.accent_fg)
                .bg(pal.tir)
                .add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(
        "  (Enter sends with prompt · Ctrl+X clear)",
        Style::default().fg(pal.dim),
    ));
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}
