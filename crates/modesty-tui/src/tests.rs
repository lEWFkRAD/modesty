use crate::*;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use modesty_core::{
    BackgroundTaskInfo, BackgroundTaskOutput, ModelInfo, ModestyConfig, ModestyRuntime,
    SentinelCase, SessionSummary, StreamEvent, SubagentDetail, SubagentInfo, ThinkingLevel,
    TodoItem,
};
use modesty_effects::{AuditVerifyReport, PendingApproval};
use modesty_rsi::TurnTrace;
use ratatui::{layout::Rect, style::Color, text::Line, Terminal};
use std::time::{Duration, Instant};

use modesty_effects::{EffectRequest, RiskTier};

#[test]
fn tir_hop_updates_state() {
    let mut s = AppState::default();
    s.apply_event(&StreamEvent::TirHop {
        tool: "fs_inspect".into(),
        summary: "ls".into(),
        output_preview: "ok".into(),
        latency_ms: 0.7,
        ok: true,
        batch_id: None,
        batch_index: None,
        call_id: None,
        execution_mode: None,
        batch_wall_ms: None,
    });
    assert_eq!(s.tir_hops.len(), 1);
    assert!(s.tir_hops[0].contains("fs_inspect"));
}

#[test]
fn kv_rollback_decrements_kv() {
    let mut s = AppState {
        kv_used: 1000,
        ..Default::default()
    };
    s.apply_event(&StreamEvent::KvRollback {
        tokens_reclaimed: 230,
        tool: "python_calc".into(),
    });
    assert_eq!(s.rollbacks, 1);
    assert_eq!(s.kv_used, 770);
}

#[test]
fn done_event_uses_context_tokens_over_cumulative_turn_sum() {
    let mut s = AppState::default();
    s.apply_event(&StreamEvent::Done {
        trace: TurnTrace {
            prompt_tokens: 988_661,
            completion_tokens: 19_922,
            context_tokens: 48_500,
            ..Default::default()
        },
    });
    assert_eq!(
        s.kv_used, 48_500,
        "KV meter must reflect final-round live context occupancy, not cumulative multi-round sum"
    );

    // Fallback when older server/trace does not populate context_tokens (0)
    s.apply_event(&StreamEvent::Done {
        trace: TurnTrace {
            prompt_tokens: 21_000,
            completion_tokens: 500,
            context_tokens: 0,
            ..Default::default()
        },
    });
    assert_eq!(s.kv_used, 21_500);
}

#[test]
fn content_delta_appends_assistant_text() {
    let mut s = AppState::default();
    s.apply_event(&StreamEvent::ContentDelta {
        text: "Hello".into(),
    });
    s.apply_event(&StreamEvent::ContentDelta {
        text: " world".into(),
    });
    let last = s.messages.last().unwrap();
    assert_eq!(last.text, "Hello world");
    assert_eq!(last.role, Some(Role::Assistant));
}

#[test]
fn tool_call_pending_adds_tir_line() {
    let mut s = AppState::default();
    s.apply_event(&StreamEvent::ToolCallPending {
        approval: PendingApproval {
            id: "ap-1".into(),
            created_at: "2026-11-30T00:00:00Z".into(),
            session_id: "s1".into(),
            request: EffectRequest::WriteFile {
                path: "a.txt".into(),
                content: "hi".into(),
            },
            summary: "write a.txt".into(),
            risk: RiskTier::Medium,
            tool_call_id: None,
            tool_name: None,
            delete: None,
        },
    });
    assert!(s.pending().is_some());
    let last = s.messages.last().unwrap();
    assert!(last.tir.iter().any(|l| l.contains("write_file")));
}

#[test]
fn multiline_assistant_text_splits_into_separate_lines() {
    let mut s = AppState::default();
    s.push_user("hi");
    s.apply_event(&StreamEvent::ContentDelta {
        text: "Line one\n\n- Bullet A\n- Bullet B".into(),
    });
    let lines = build_conversation_lines(&s);
    assert_eq!(lines.len(), 6);
    assert!(lines[2].to_string().contains("✦ Line one"));
    assert_eq!(lines[3].to_string(), "");
    assert!(lines[4].to_string().contains("- Bullet A"));
    assert!(lines[5].to_string().contains("- Bullet B"));
}

#[test]
fn cursor_editing_and_word_delete() {
    let mut s = AppState::default();
    for ch in "hello world".chars() {
        s.insert_char(ch);
    }
    assert_eq!(s.cursor, 11);
    s.cursor = 5;
    s.insert_char('!');
    assert_eq!(s.input, "hello! world");
    assert_eq!(s.cursor, 6);
    s.backspace();
    assert_eq!(s.input, "hello world");
    s.cursor = s.input.chars().count();
    s.delete_word_back();
    assert_eq!(s.input, "hello ");
}

#[test]
fn thinking_level_cycle_and_markdown_code_fence() {
    assert_eq!(cycle_thinking(ThinkingLevel::Off), ThinkingLevel::Low);
    assert_eq!(cycle_thinking(ThinkingLevel::Max), ThinkingLevel::Off);

    let mut s = AppState::default();
    s.apply_event(&StreamEvent::ReasoningDelta {
        text: "checking files".into(),
    });
    s.apply_event(&StreamEvent::ContentDelta {
        text: "## Title\n```rust\nfn main() {}\n```".into(),
    });
    let lines = build_conversation_lines(&s);
    assert!(lines
        .iter()
        .any(|l| l.to_string().contains("▸ 1 thought · Tab to expand")));
    assert!(lines.iter().any(|l| l.to_string().contains("┌─ rust")));
    assert!(lines.iter().any(|l| l.to_string().contains("fn main()")));
}

#[test]
fn effects_are_collapsed_by_default_and_rendered_above_reply() {
    let mut s = AppState {
        motion_enabled: false,
        ..Default::default()
    };
    s.apply_event(&StreamEvent::ToolExecuted {
        tool: "terminal".into(),
        call_id: None,
        detail: None,
        outcome: modesty_effects::EffectOutcome {
            ok: true,
            status: "ok".into(),
            output:
                "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10"
                    .into(),
            audit_id: "aud-1".into(),
        },
    });
    s.apply_event(&StreamEvent::ContentDelta {
        text: "Final answer.".into(),
    });

    // Default (collapsed): one row under the turn's header, no raw output, above the next reply
    assert_eq!(
        compact_rows(&s)[..4],
        [
            "▸ 1 tool call · Tab to expand",
            "✓ terminal 10 lines",
            "",
            "✦ Final answer."
        ]
    );

    // Expanded (Tab): clean header + capped preview + overflow indicator
    s.thinking_visible = true;
    let expanded = build_conversation_lines(&s);
    let exp_texts: Vec<String> = expanded.iter().map(|l| l.to_string()).collect();
    assert_eq!(exp_texts[0], "  ▾ 1 tool call · Tab to collapse");
    assert!(exp_texts.iter().any(|l| l.contains("│ line 1")));
    assert!(exp_texts.iter().any(|l| l.contains("│ line 8")));
    assert!(!exp_texts.iter().any(|l| l.contains("│ line 9")));
    assert!(exp_texts.iter().any(|l| l.contains("… (+2 more lines)")));
}

fn tool_done(tool: &str) -> StreamEvent {
    StreamEvent::ToolExecuted {
        tool: tool.into(),
        call_id: None,
        detail: None,
        outcome: modesty_effects::EffectOutcome {
            ok: true,
            status: "ok".into(),
            output: "out".into(),
            audit_id: "aud".into(),
        },
    }
}

/// `elapsed_ms: None` is the call's result, otherwise a heartbeat.
fn call(id: &str, detail: &str, elapsed_ms: Option<u64>) -> StreamEvent {
    let (tool, detail) = ("terminal".to_string(), Some(detail.to_string()));
    match elapsed_ms {
        Some(elapsed_ms) => StreamEvent::ToolCallHeartbeat {
            call_id: id.into(),
            tool,
            detail,
            elapsed_ms,
            output_tail: String::new(),
        },
        None => StreamEvent::ToolExecuted {
            tool,
            call_id: Some(id.into()),
            detail,
            outcome: modesty_effects::EffectOutcome {
                ok: true,
                status: "ok".into(),
                output: "out".into(),
                audit_id: "aud".into(),
            },
        },
    }
}

fn conversation_text(s: &AppState) -> Vec<String> {
    build_conversation_lines(s)
        .iter()
        .map(|l| l.to_string())
        .collect()
}

/// The conversation with runs of spaces reduced to one.
fn compact_rows(s: &AppState) -> Vec<String> {
    conversation_text(s)
        .iter()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn rounds_of_a_turn_share_one_header_and_line_up() {
    let mut s = AppState {
        motion_enabled: false,
        transcript_area: Some(ratatui::layout::Rect::new(0, 0, 60, 20)),
        ..Default::default()
    };
    let thought = || StreamEvent::ReasoningDelta { text: "hm".into() };
    s.push_user("go");
    s.apply_event(&thought());
    s.apply_event(&content("Looking."));
    s.apply_event(&tool_done("search_files"));
    s.apply_event(&thought());
    s.apply_event(&call("a", "cargo test", None));
    s.apply_event(&thought());
    s.apply_event(&content("Done."));
    assert_eq!(
        conversation_text(&s),
        [
            "▎ go".to_string(),
            String::new(),
            "  ▸ 3 thoughts · 2 tool calls · Tab to expand".to_string(),
            "✦ Looking.".to_string(),
            format!("  ✓ search_files  {:34}  1 line", ""),
            format!("  ✓ terminal      {:34}  1 line", "cargo test"),
            String::new(),
            "✦ Done.".to_string(),
        ]
    );

    s.push_user("again");
    s.apply_event(&content("Sure."));
    assert_eq!(
        conversation_text(&s)[8..],
        ["", "▎ again", "", "✦ Sure."],
        "a new turn starts its own counts"
    );
}

#[test]
fn live_thought_joins_the_header_once_its_calls_start() {
    let mut s = AppState::default();
    s.apply_event(&tool_done("read_file"));
    s.apply_event(&StreamEvent::ReasoningDelta {
        text: "what next".into(),
    });
    let rows = compact_rows(&s);
    assert_eq!(rows[0], "▸ 1 tool call · Tab to expand");
    assert_eq!(rows.len(), 3);
    assert!(rows[2].ends_with("what next"), "{rows:?}");

    s.apply_event(&call("a", "ls", Some(0)));
    let rows = compact_rows(&s);
    assert_eq!(rows[0], "▸ 1 thought · 2 tool calls · Tab to expand");
    assert_eq!(rows.len(), 3);
}

#[test]
fn running_calls_have_rows_that_become_their_results() {
    let mut s = AppState {
        motion_enabled: false,
        ..Default::default()
    };
    s.apply_event(&content("Checking."));
    s.apply_event(&call("a", "cargo test", Some(0)));
    s.apply_event(&call("b", "cargo fmt", Some(0)));
    s.apply_event(&call("a", "cargo test", Some(4000)));
    assert_eq!(
        compact_rows(&s),
        [
            "▸ 2 tool calls · Tab to expand",
            "✦ Checking.",
            "• terminal cargo test running 4s",
            "• terminal cargo fmt running",
        ]
    );

    s.apply_event(&call("a", "cargo test", None));
    s.apply_event(&call("b", "cargo fmt", None));
    assert_eq!(
        compact_rows(&s),
        [
            "▸ 2 tool calls · Tab to expand",
            "✦ Checking.",
            "✓ terminal cargo test 1 line",
            "✓ terminal cargo fmt 1 line",
        ]
    );
}

#[test]
fn cancelled_turn_leaves_no_running_rows() {
    let mut s = AppState::default();
    s.apply_event(&call("a", "sleep 1", None));
    s.apply_event(&call("b", "sleep 60", Some(2000)));
    s.cancel_active_turn(None);
    let text = compact_rows(&s).join("\n");
    assert!(text.contains("✓ terminal sleep 1 1 line"), "{text}");
    assert!(!text.contains("running"), "{text}");
}

#[test]
fn call_waiting_for_approval_is_not_shown_as_running() {
    let mut s = AppState::default();
    s.apply_event(&call("a", "rm old.log", Some(0)));
    s.apply_event(&call("b", "cargo test", Some(0)));
    s.apply_event(&StreamEvent::ToolCallPending {
        approval: PendingApproval {
            id: "p".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            session_id: "s".into(),
            request: EffectRequest::WebFetch { url: "u".into() },
            summary: "Exec: rm old.log".into(),
            risk: RiskTier::High,
            tool_call_id: Some("a".into()),
            tool_name: Some("terminal".into()),
            delete: None,
        },
    });
    let rows = compact_rows(&s).join("\n");
    assert!(!rows.contains("terminal rm old.log"), "{rows}");
    assert!(rows.contains("terminal cargo test running"), "{rows}");
}

#[test]
fn long_call_details_stay_on_one_row() {
    for detail in ["x".repeat(200), "思考".repeat(100)] {
        let mut s = AppState {
            transcript_area: Some(ratatui::layout::Rect::new(0, 0, 70, 20)),
            ..Default::default()
        };
        s.apply_event(&call("a", &detail, None));
        let rows = conversation_text(&s);
        assert_eq!(rows.len(), 2);
        assert!(display_width(&rows[1]) <= 70, "{rows:?}");
        assert!(rows[1].contains('…'), "{rows:?}");
        assert!(rows[1].ends_with("1 line"), "{rows:?}");
    }
}

fn content(text: &str) -> StreamEvent {
    StreamEvent::ContentDelta { text: text.into() }
}

#[test]
fn each_tool_round_gets_its_own_reply_block() {
    let mut s = AppState::default();
    s.apply_event(&content("First reply."));
    s.apply_event(&tool_done("read_file"));
    s.apply_event(&tool_done("terminal"));
    s.apply_event(&StreamEvent::ReasoningDelta {
        text: "next step".into(),
    });
    s.apply_event(&content("Second "));
    s.apply_event(&content("reply."));

    assert_eq!(s.messages.len(), 2);
    assert_eq!(s.messages[0].text, "First reply.");
    assert_eq!(s.messages[0].effects.len(), 2);
    assert_eq!(s.messages[1].text, "Second reply.");
    assert_eq!(s.messages[1].thinking.as_deref(), Some("next step"));
    let marks = build_conversation_lines(&s)
        .iter()
        .filter(|l| l.to_string().starts_with("✦ "))
        .count();
    assert_eq!(marks, 2, "every reply needs its own indicator");
}

#[test]
fn inline_tir_hops_do_not_split_a_reply() {
    let mut s = AppState::default();
    for text in ["one", "two"] {
        s.apply_event(&StreamEvent::ReasoningDelta { text: text.into() });
        s.apply_event(&StreamEvent::TirHop {
            tool: "fs_inspect".into(),
            summary: String::new(),
            output_preview: String::new(),
            latency_ms: 0.4,
            ok: true,
            batch_id: None,
            batch_index: None,
            call_id: None,
            execution_mode: None,
            batch_wall_ms: None,
        });
    }
    s.apply_event(&content("Answer."));
    assert_eq!(s.messages.len(), 1);
    assert_eq!(s.messages[0].tir.len(), 2);
}

#[test]
fn reply_indicator_sits_on_the_first_line_of_text() {
    let mut s = AppState {
        motion_enabled: false,
        ..Default::default()
    };
    s.apply_event(&content("\n\n"));
    assert!(
        !build_conversation_lines(&s)
            .iter()
            .any(|l| l.to_string().contains('✦')),
        "no indicator before there is text"
    );
    s.apply_event(&content(" \n  Got it.\n\nMore."));
    let texts: Vec<String> = build_conversation_lines(&s)
        .iter()
        .map(|l| l.to_string())
        .collect();
    assert_eq!(texts, ["✦   Got it.", "", "  More."]);
}

#[test]
fn live_status_line_fills_the_row_and_keeps_the_stall_notice() {
    let draw = |s: &AppState| -> String {
        let mut t = Terminal::new(ratatui::backend::TestBackend::new(60, 1)).unwrap();
        t.draw(|f| crate::render::sidebar::render_reactive_hairline(f, f.area(), s))
            .unwrap();
        let cells = t.backend().buffer().content().to_vec();
        cells.iter().map(|c| c.symbol()).collect()
    };
    let mut s = AppState {
        motion_enabled: false,
        turn_active: true,
        live_status: Some("executing terminal".into()),
        ..Default::default()
    };
    let short = draw(&s);
    assert!(short.contains("executing terminal"), "{short:?}");
    assert!(
        short.ends_with("─  "),
        "line must reach the edge: {short:?}"
    );

    s.live_status = Some(format!("executing terminal (30s) · {}", "x".repeat(200)));
    let long = draw(&s);
    assert!(long.contains("executing terminal (30s) · xxx"), "{long:?}");
    assert!(long.contains("… · esc"), "{long:?}");

    s.last_event_at = Instant::now().checked_sub(Duration::from_secs(25));
    let stalled = draw(&s);
    assert!(stalled.contains("no activity 25s · esc"), "{stalled:?}");
}

#[test]
fn every_effect_has_its_own_row_when_collapsed() {
    let mut s = AppState::default();
    for (tool, ok, status) in [
        ("terminal", true, "ok"),
        ("terminal", true, "ok"),
        ("write_file", false, "denied"),
    ] {
        s.apply_event(&StreamEvent::ToolExecuted {
            tool: tool.into(),
            call_id: None,
            detail: None,
            outcome: modesty_effects::EffectOutcome {
                ok,
                status: status.into(),
                output: "some output".into(),
                audit_id: "aud".into(),
            },
        });
    }
    assert_eq!(
        compact_rows(&s),
        [
            "▸ 3 tool calls · 1 failed · Tab to expand",
            "✓ terminal 1 line",
            "✓ terminal 1 line",
            "✗ write_file denied",
            "│ some output", // Failure evidence stays visible even when folded.
        ]
    );
}

#[test]
fn smooth_ink_reveal_and_ambient_thought_whisper() {
    let mut s = AppState {
        smooth_reveal: true,
        motion_enabled: true,
        ..Default::default()
    };
    s.apply_event(&StreamEvent::ReasoningDelta {
        text: "inspecting gnome workspaces via xdotool".into(),
    });
    // While thinking with no reply text yet, show the live thought whisper
    let thinking_lines = build_conversation_lines(&s);
    assert_eq!(thinking_lines.len(), 1);
    assert!(thinking_lines[0]
        .to_string()
        .contains("inspecting gnome workspaces via xdotool"));

    // Stream text: starts unrevealed and unspools progressively with advance_animation()
    s.apply_event(&StreamEvent::ContentDelta {
        text: "Liquid ink flows softly into settled typography.".into(),
    });
    assert_eq!(s.messages.last().unwrap().revealed_chars, 0);
    s.advance_animation();
    let after_one = s.messages.last().unwrap().revealed_chars;
    assert!(after_one > 0 && after_one < 48);

    // Render partial frame: should include live ink cursor at the writing tip
    let partial = build_conversation_lines(&s);
    assert!(partial
        .iter()
        .any(|l| INK_CURSORS.iter().any(|c| l.to_string().contains(c))));

    // Finish unspooling
    for _ in 0..40 {
        s.advance_animation();
    }
    assert_eq!(
        s.messages.last().unwrap().revealed_chars,
        "Liquid ink flows softly into settled typography."
            .chars()
            .count()
    );
}

#[test]
fn live_thought_line_fills_the_pane_on_one_row() {
    let long = "checking `data_dir` and `cwd`\n\n".repeat(20) + "then the newest words";
    let wide = "思考中".repeat(80) + " newest words";
    for text in [&long, &wide] {
        for cols in [50u16, 100, 180] {
            let mut s = AppState {
                motion_enabled: true,
                turn_active: true,
                ..Default::default()
            };
            s.apply_event(&StreamEvent::ReasoningDelta { text: text.clone() });
            let mut t = Terminal::new(ratatui::backend::TestBackend::new(cols, 30)).unwrap();
            t.draw(|f| render(f, &mut s)).unwrap();

            let pane = s.transcript_area.unwrap().width as usize;
            let lines = build_conversation_lines(&s);
            assert_eq!(lines.len(), 1);
            let line = lines[0].to_string();
            assert!(line.contains('…') && line.ends_with("newest words"));
            // A double-width character may leave one column that cannot be filled.
            let used = display_width(&line);
            assert!(used == pane || used + 1 == pane, "{used} of {pane}: {line}");
            assert_eq!(crate::render::wrapped_line_rows(&lines[0], pane), 1);
        }
    }
}

#[test]
fn live_status_lines_up_with_replies_and_the_prompt() {
    let mut s = AppState {
        motion_enabled: false,
        turn_active: true,
        ..Default::default()
    };
    s.apply_event(&content("A reply."));
    let columns = |s: &mut AppState| -> Vec<usize> {
        s.live_status = Some("executing terminal".into());
        let mut t = Terminal::new(ratatui::backend::TestBackend::new(70, 16)).unwrap();
        t.draw(|f| render(f, s)).unwrap();
        let cells = t.backend().buffer().content().to_vec();
        let rows: Vec<String> = cells
            .chunks(70)
            .map(|r| r.iter().map(|c| c.symbol()).collect())
            .collect();
        ["A reply.", "executing terminal", "ask anything"]
            .iter()
            .map(|text| {
                let row = rows.iter().find(|r| r.contains(text)).unwrap();
                row.chars().take_while(|c| *c == ' ').count()
            })
            .collect()
    };
    assert_eq!(columns(&mut s), [2, 2, 2]);
    s.last_event_at = Instant::now().checked_sub(Duration::from_secs(25));
    assert_eq!(columns(&mut s), [2, 2, 2], "stalled status");
}

#[test]
fn brand_theme_is_default_with_variation6_palette() {
    assert_eq!(TuiTheme::default(), TuiTheme::Brand);
    assert_eq!(TuiTheme::parse("brand"), Some(TuiTheme::Brand));
    assert_eq!(TuiTheme::parse("variation-6"), Some(TuiTheme::Brand));
    let pal = TuiTheme::Brand.palette();
    assert_eq!(pal.accent, BRAND_CORAL); // Coral Orange C-04 #FE6850
    assert_eq!(pal.secondary, BRAND_TEAL); // LED Teal T-05 #40B4AE
    assert_eq!(pal.tir, BRAND_TEAL);
    assert_eq!(pal.text, BRAND_OFF_WHITE); // Off-White W-03 #DDD9CD
    assert_eq!(pal.muted, BRAND_STEEL); // Steel Gray S-02 #83827E
    assert_eq!(pal.border, BRAND_CHARCOAL); // Charcoal N-01 #413D3A
    assert_eq!(pal.bg, BRAND_CHARCOAL_BG);
    // Legacy themes keep the terminal background (no forced paint).
    assert_eq!(TuiTheme::Instrument.palette().bg, Color::Reset);
    let lines = render_brand_emblem_lines(0.5);
    assert_eq!(lines.len(), MOUSE_STANDARD_ROWS.len());
    // Verify geometric mouse tiers are pure printable ASCII with exact mirror symmetry.
    for (size, expected_rows, expected_w) in [
        (MouseArtSize::Standard, 14usize, 36usize),
        (MouseArtSize::Compact, 7usize, 26usize),
    ] {
        let rendered = render_geometric_mouse_lines(size, 0.5, false);
        assert_eq!(rendered.len(), expected_rows);
        assert_eq!(rendered.last().unwrap().to_string().trim(), r"\/");
        for line in &rendered {
            let s = line.to_string();
            assert_eq!(s.len(), expected_w);
            assert!(
                s.bytes().all(|b| (32..=126).contains(&b)),
                "geometric mouse tier {:?} must be pure ASCII: {:?}",
                size,
                s
            );
            let bytes = s.as_bytes();
            for j in 0..(expected_w / 2) {
                let a = bytes[j] == b' ';
                let b = bytes[expected_w - 1 - j] == b' ';
                assert_eq!(a, b, "asymmetric silhouette in {:?}: {:?}", size, s);
            }
        }
        // NO_COLOR mode emits zero RGB colors.
        let mono = render_geometric_mouse_lines(size, 0.5, true);
        for line in &mono {
            for span in &line.spans {
                assert!(!matches!(span.style.fg, Some(Color::Rgb(_, _, _))));
            }
        }
    }
}

#[test]
fn modesty_banner_is_bare_m01_tag() {
    // The block-letter MODESTY wordmark was removed; the banner is now
    // just the `[ M-01 ]` tag line, no frame and no wordmark rows.
    for tier in [MouseArtSize::Standard, MouseArtSize::Compact] {
        let banner = render_modesty_banner_lines(tier, 0.5, false);
        assert_eq!(banner.len(), 1);
        let text: String = banner[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "[ M-01 ]");
        assert!(!text.contains("MODESTY"));
        assert!(!text.contains("M O D E S T Y"));
    }
}

#[test]
fn render_smoke_wide_narrow_and_modals() {
    use ratatui::backend::TestBackend;

    let mut state = AppState {
        session_id: Some("sess-12345678".into()),
        active_model: "inkling2-mini".into(),
        thinking_level: ThinkingLevel::High,
        ..Default::default()
    };

    // 1. Wide welcome screen with Standard geometric mouse emblem (36x14) + sidebar
    let emblem_lines = render_mouse_emblem_lines(0.5);
    assert_eq!(emblem_lines.len(), MOUSE_STANDARD_ROWS.len());
    let mut wide = Terminal::new(TestBackend::new(120, 36)).unwrap();
    wide.draw(|f| render(f, &mut state)).unwrap();
    let wide_text: String = wide
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(!wide_text.contains("M O D E S T Y"));
    assert!(wide_text.contains("*O@O*"));
    state.sidebar_visible = true;
    wide.draw(|f| render(f, &mut state)).unwrap();
    state.sidebar_visible = false;

    // Classic 80x24 terminal welcome screen (Compact 26x7 geometric mouse with breathing room)
    let mut std80 = Terminal::new(TestBackend::new(80, 24)).unwrap();
    std80.draw(|f| render(f, &mut state)).unwrap();
    let std80_text: String = std80
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(!std80_text.contains("M O D E S T Y"));
    assert!(std80_text.contains("*O*"));

    // Compact terminal welcome screen (Compact geometric mouse tier)
    let mut tiny = Terminal::new(TestBackend::new(50, 14)).unwrap();
    tiny.draw(|f| render(f, &mut state)).unwrap();

    // Ultra-tiny pane fallback (1-line badge)
    let mut micro = Terminal::new(TestBackend::new(30, 10)).unwrap();
    micro.draw(|f| render(f, &mut state)).unwrap();

    // 2. Narrow streaming screen + markdown + slash hints
    state.push_user("Explain TIR");
    state.apply_event(&StreamEvent::ReasoningDelta {
        text: "Checking Basalt TIR docs".into(),
    });
    state.apply_event(&StreamEvent::TirHop {
        tool: "fs_inspect".into(),
        summary: "README.md".into(),
        output_preview: "ok".into(),
        latency_ms: 0.4,
        ok: true,
        batch_id: None,
        batch_index: None,
        call_id: None,
        execution_mode: None,
        batch_wall_ms: None,
    });
    state.apply_event(&StreamEvent::ContentDelta {
        text: "## Overview\nUse `kernel_merge` for **fast** hops.\n```rust\nlet x = 1;\n```".into(),
    });
    state.set_input("/th".into());
    let mut narrow = Terminal::new(TestBackend::new(64, 18)).unwrap();
    narrow.draw(|f| render(f, &mut state)).unwrap();

    // Regression: the crowned mouse emblem + MODESTY nameplate scroll with
    // the transcript instead of pinning above it, so on a 64x18 pane the
    // newest content can hide them. Pull to the top first, then assert.
    // Clear the slash input first: its hint popover sits over the bottom
    // of the pane and would cover the `[ M-01 ]` tag row.
    state.set_input(String::new());
    state.scroll = state.max_scroll;
    narrow.draw(|f| render(f, &mut state)).unwrap();
    let narrow_buf: String = narrow
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        narrow_buf.contains("*O*+"),
        "mouse emblem missing at top of transcript"
    );
    assert!(
        narrow_buf.contains("[ M-01 ]"),
        "MODESTY M-01 nameplate missing at top of transcript\n--- buffer ---\n{narrow_buf}"
    );
    assert!(
        narrow_buf.contains("Explain TIR"),
        "transcript must remain visible below the emblem band\n--- buffer ---\n{narrow_buf}"
    );

    // 3. ModelPicker & scrolled SessionPicker & Approval modals
    state.modal = Some(ActiveModal::ModelPicker {
        models: vec![ModelInfo {
            id: "inkling2-mini".into(),
            owned_by: "basalt".into(),
            max_model_len: Some(131072),
            loaded: true,
            provider: Some("local".into()),
            note: None,
        }],
        selected: 0,
    });
    wide.draw(|f| render(f, &mut state)).unwrap();

    let sessions: Vec<SessionSummary> = (0..22)
        .map(|i| SessionSummary {
            id: format!("sess-{i:08}"),
            title: format!("Thread {i}"),
            updated_at: "2026-12-01T00:00:00Z".into(),
            message_count: i as usize,
            scope: None,
            origin: None,
            archived: false,
        })
        .collect();
    state.modal = Some(ActiveModal::SessionPicker {
        sessions,
        selected: 20,
    });
    wide.draw(|f| render(f, &mut state)).unwrap();

    state.modal = None;
    state.enqueue_pending(PendingApproval {
        id: "ap-99".into(),
        created_at: "2026-12-01T00:00:00Z".into(),
        session_id: "sess-12345678".into(),
        request: EffectRequest::WriteFile {
            path: "notes.md".into(),
            content: "hello".into(),
        },
        summary: "write notes.md".into(),
        risk: RiskTier::Medium,
        tool_call_id: None,
        tool_name: None,
        delete: None,
    });
    wide.draw(|f| render(f, &mut state)).unwrap();
}

#[test]
fn wire_docks_on_first_delta_and_stays_until_reset() {
    for (w, h) in [(80, 24), (140, 42)] {
        let mut t = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        let mut s = AppState {
            theme: TuiTheme::AfterDark,
            ..Default::default()
        };
        let has_wire = |t: &Terminal<ratatui::backend::TestBackend>| {
            t.backend()
                .buffer()
                .content()
                .chunks(w as usize)
                .take(5)
                .filter(|row| {
                    row[w as usize - 18..].iter().any(|c| {
                        c.symbol()
                            .chars()
                            .any(|g| ('\u{2801}'..='\u{28ff}').contains(&g))
                    })
                })
                .count()
        };
        t.draw(|f| render(f, &mut s)).unwrap();
        assert_eq!(has_wire(&t), 0);
        s.apply_event(&content(""));
        t.draw(|f| render(f, &mut s)).unwrap();
        assert_eq!(has_wire(&t), 0);
        s.apply_event(&content("The first reply"));
        t.draw(|f| render(f, &mut s)).unwrap();
        assert_eq!(has_wire(&t), 5);
        s.turn_active = false;
        s.last_tok_s = 305.5;
        t.draw(|f| render(f, &mut s)).unwrap();
        assert_eq!(has_wire(&t), 5);
        assert!(buffer_text(&t).contains("The first reply"));
        s.reset_turn_state_for_session_change();
        s.messages.clear();
        t.draw(|f| render(f, &mut s)).unwrap();
        assert_eq!(has_wire(&t), 0);
    }
}
#[test]
fn mouse_never_moves_the_status_text() {
    for w in [80, 120, 180] {
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(w, 12)).unwrap();
        let mut state = AppState {
            theme: TuiTheme::AfterDark,
            last_tok_s: 305.5,
            kv_used: 2048,
            kv_total: 102400,
            ..Default::default()
        };
        state.apply_event(&content("Hi"));
        let mut reference = None;
        for frame in [0, 1, 4, 22, 52, 590, 600] {
            state.dark.frame = frame;
            for pose in 0..6 {
                state.dark.waking = pose == 1;
                state.dark.pet = pose == 2;
                state.dark.failed = pose == 3;
                state.dark.celebrate = pose == 4;
                state.turn_active = pose == 5;
                assert_eq!(crate::mouse::badge(&state).width(), 18);
                term.draw(|f| render(f, &mut state)).unwrap();
                let row = &term.backend().buffer().content()[..w as usize];
                let x = row.iter().position(|c| c.symbol() == "m").unwrap();
                assert_eq!(x, 2);
                let text = buffer_text(&term);
                assert!(
                    text.contains("305.5 tok/s")
                        && text.contains("CTX   2%")
                        && text.contains("TTFT")
                );
                assert!(
                    row.iter()
                        .skip(w as usize - 18)
                        .any(|c| c.symbol() == "ω" || c.symbol() == "︿"),
                    "{frame} {pose}: {text}"
                );
                let bottom = &term.backend().buffer().content()[9 * w as usize..];
                assert!(bottom.iter().all(|c| c.bg == state.palette().bg));
                let fixed: Vec<_> = row[x..x + 14]
                    .iter()
                    .map(|c| c.symbol().to_owned())
                    .collect();
                assert_eq!(reference.get_or_insert_with(|| fixed.clone()), &fixed);
            }
        }
    }
}

#[test]
fn after_dark_keeps_attention_and_reading_space() {
    for w in [40, 80, 120] {
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(w, 24)).unwrap();
        let mut s = AppState {
            theme: TuiTheme::AfterDark,
            auto_approve: true,
            ..Default::default()
        };
        term.draw(|f| render(f, &mut s)).unwrap();
        let start = buffer_text(&term);
        assert!(start.contains("AUTO") && start.contains("Ctrl+K"));
        let row = &term.backend().buffer().content()[..w as usize];
        let auto = row
            .windows(4)
            .find(|cells| cells.iter().map(|c| c.symbol()).collect::<String>() == "AUTO")
            .unwrap();
        assert!(auto.iter().all(|c| c.bg == s.palette().bg));
        s.push_system("Read this first");
        s.set_input("Draft 界".to_string());
        term.draw(|f| render(f, &mut s)).unwrap();
        assert_eq!(s.transcript_header_rows, 0);
        let chat = buffer_text(&term);
        assert!(chat.contains("Read this first") && chat.contains("Draft"));
        assert!(!chat.contains("Ctrl+K"));
    }
}

#[test]
fn afterdark_layout_matrix() {
    for (w, h) in [(120, 36), (80, 24), (40, 12), (12, 5), (1, 1)] {
        let mut t = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        let mut s = AppState::default();
        s.push_system("intact transcript");
        for mode in ["auto", "focus", "developer", "mission", "inspector", "zen"] {
            assert!(crate::dark::command(&mut s, "/layout", mode));
            crate::dark::update(&mut s);
            t.draw(|f| render(f, &mut s)).unwrap();
            if w >= 80 {
                assert!(buffer_text(&t).contains("intact transcript"), "{mode} {w}");
            }
        }
        for cmd in ["/sleep", "/dream"] {
            assert!(crate::dark::command(&mut s, cmd, ""));
            t.draw(|f| render(f, &mut s)).unwrap();
            assert!(!buffer_text(&t).contains("intact transcript"));
            s.dark.wake();
        }
    }
}

fn buffer_text(term: &Terminal<ratatui::backend::TestBackend>) -> String {
    let buf = term.backend().buffer();
    let area = buf.area;
    let mut out = String::new();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn gpu_status_labels_distinguish_offline_remote_and_telemetry() {
    use ratatui::backend::TestBackend;

    let render_with = |basalt: Option<modesty_core::BasaltStatus>| {
        let mut state = AppState {
            sidebar_visible: true,
            basalt,
            ..Default::default()
        };
        let mut term = Terminal::new(TestBackend::new(140, 30)).unwrap();
        term.draw(|f| render(f, &mut state)).unwrap();
        buffer_text(&term)
    };

    // No answer yet: the backend is not known to be offline.
    let waiting = render_with(None);
    assert!(
        waiting.matches("connecting").count() >= 2,
        "got:\n{waiting}"
    );
    assert!(!waiting.contains("offline"), "got:\n{waiting}");

    // Backend unreachable: both places say offline.
    let down = render_with(Some(modesty_core::BasaltStatus::default()));
    assert!(down.contains("offline"), "got:\n{down}");
    assert!(!down.contains("remote"), "got:\n{down}");

    // Reachable but no /status route: unknown, not zero.
    let remote = render_with(Some(modesty_core::BasaltStatus {
        reachable: true,
        loaded: true,
        telemetry: false,
        ..Default::default()
    }));
    assert!(remote.contains("remote"), "got:\n{remote}");
    assert!(!remote.contains("0.0GiB"), "got:\n{remote}");
    assert!(!remote.contains("offline"), "got:\n{remote}");

    // Real telemetry: numbers shown.
    let live = render_with(Some(modesty_core::BasaltStatus {
        reachable: true,
        loaded: true,
        telemetry: true,
        vram_used_mib: 12.4 * 1024.0,
        vram_total_mib: 24.0 * 1024.0,
        temp_c: 62.0,
        ..Default::default()
    }));
    assert!(live.contains("12.4GiB · 62°C"), "got:\n{live}");
    assert!(live.contains("12.4/24GiB"), "got:\n{live}");
    assert!(!live.contains("remote"), "got:\n{live}");

    // Telemetry served but zero VRAM (CPU-only engine): top bar and rail
    // agree, and neither shows fake zeros nor claims the backend is remote.
    let cpu = render_with(Some(modesty_core::BasaltStatus {
        reachable: true,
        loaded: true,
        telemetry: true,
        ..Default::default()
    }));
    assert!(cpu.matches("no GPU").count() >= 2, "got:\n{cpu}");
    assert!(!cpu.contains("0.0GiB"), "got:\n{cpu}");
    assert!(!cpu.contains("remote"), "got:\n{cpu}");
    assert!(!cpu.contains("offline"), "got:\n{cpu}");
}

#[test]
fn header_renders_living_scope_audit_seal_and_sentinels() {
    use modesty_core::ScopesFile;
    use ratatui::backend::TestBackend;

    let scopes = ScopesFile::builtin_defaults();
    let accounting = scopes.get("accounting").unwrap().clone();
    let mut state = AppState {
        session_id: Some("sess-abcdef12".into()),
        active_scope: Some(accounting),
        audit_report: Some(AuditVerifyReport {
            ok: true,
            total: 12,
            verified: 12,
            legacy_unhashed: 0,
            head_hash: "a1b2c3d4e5f6070899aabbccddeeff00".into(),
            broken_rowid: None,
            broken_id: None,
            message: "verified".into(),
        }),
        ..Default::default()
    };
    state.upsert_sentinel_case(SentinelCase {
        id: "sc-1".into(),
        issue_hash: "h1".into(),
        source: "code".into(),
        title: "test_delete_file_diff failed".into(),
        summary: "regression on save".into(),
        proof: "Reproduced in bwrap (38ms)".into(),
        repo_path: Some("~/modesty".into()),
        diff: Some("--- a/lib.rs\n+++ b/lib.rs\n@@ -1 +1 @@\n-old\n+new".into()),
        severity: "high".into(),
        status: "open".into(),
        created_at: "2026-12-01T00:00:00Z".into(),
        updated_at: "2026-12-01T00:00:00Z".into(),
        resolution_note: None,
    });

    let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
    term.draw(|f| render(f, &mut state)).unwrap();
    let txt = buffer_text(&term);
    assert!(txt.contains("[Scope: Accounting 🔒"), "got:\n{txt}");
    assert!(txt.contains("No-Export]"), "got:\n{txt}");
    assert!(txt.contains("✓ Checked"), "got:\n{txt}");
    assert!(txt.contains("Sentinels: ▲C ✓L ✓F (1)"), "got:\n{txt}");

    // Broken seal renders red warning and plain-English banner
    state.audit_report.as_mut().unwrap().ok = false;
    term.draw(|f| render(f, &mut state)).unwrap();
    let broken_txt = buffer_text(&term);
    assert!(broken_txt.contains("⚠ Seal Broken"), "got:\n{broken_txt}");
    assert!(
        broken_txt.contains("This recording does not check out"),
        "got:\n{broken_txt}"
    );
}

#[test]
fn scope_and_sentinel_modals_render_cleanly() {
    use modesty_core::ScopesFile;
    use ratatui::backend::TestBackend;

    let mut term = Terminal::new(TestBackend::new(120, 34)).unwrap();

    // 1. Scope Switcher modal with Rule Zero compartment details
    let mut state = AppState::default();
    let scopes = ScopesFile::builtin_defaults().list();
    let acct_idx = scopes.iter().position(|s| s.name == "accounting").unwrap();
    state.modal = Some(ActiveModal::ScopePicker {
        scopes,
        selected: acct_idx,
    });
    term.draw(|f| render(f, &mut state)).unwrap();
    let scope_txt = buffer_text(&term);
    assert!(scope_txt.contains("Accounting"), "got:\n{scope_txt}");
    assert!(scope_txt.contains("No-Export"), "got:\n{scope_txt}");

    // 2. Sentinel Pulse Drawer with case proof, diff, and honest safety footer
    state.modal = Some(ActiveModal::SentinelDrawer {
        cases: vec![SentinelCase {
            id: "sc-42".into(),
            issue_hash: "h42".into(),
            source: "ledger".into(),
            title: "2026.beancount imbalance".into(),
            summary: "Expense posting off by $0.04".into(),
            proof: "Reproduced in bwrap (31ms) · Ghost Fix Verified ✓".into(),
            repo_path: Some("~/contoso-ledger".into()),
            diff: Some(
                "--- a/2026.beancount\n+++ b/2026.beancount\n@@ -1 +1 @@\n-10.00\n+10.04".into(),
            ),
            severity: "medium".into(),
            status: "open".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            updated_at: "2026-12-01T00:00:00Z".into(),
            resolution_note: None,
        }],
        selected: 0,
    });
    term.draw(|f| render(f, &mut state)).unwrap();
    let sent_txt = buffer_text(&term);
    assert!(
        sent_txt.contains("2026.beancount imbalance"),
        "got:\n{sent_txt}"
    );
    assert!(sent_txt.contains("Reproduced in bwrap"), "got:\n{sent_txt}");
    assert!(
        sent_txt.contains(SENTINEL_SAFETY_FOOTER),
        "got:\n{sent_txt}"
    );
}

#[test]
fn todo_updated_renders_compact_strip_above_prompt() {
    use ratatui::backend::TestBackend;

    let mut state = AppState::default();
    assert!(format_todo_summary(&state.active_todos).is_none());

    state.apply_event(&StreamEvent::TodoUpdated {
        items: vec![
            TodoItem {
                id: "1".into(),
                content: "Audit core stream events".into(),
                status: "completed".into(),
            },
            TodoItem {
                id: "2".into(),
                content: "Wire TUI modal handlers".into(),
                status: "completed".into(),
            },
            TodoItem {
                id: "3".into(),
                content: "Verify workspace release build".into(),
                status: "in_progress".into(),
            },
            TodoItem {
                id: "4".into(),
                content: "Report wave summary".into(),
                status: "pending".into(),
            },
        ],
    });

    assert_eq!(state.active_todos.len(), 4);
    assert_eq!(
        format_todo_summary(&state.active_todos),
        Some((2, 4, "Verify workspace release build".into()))
    );

    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    term.draw(|f| render(f, &mut state)).unwrap();
    let txt = buffer_text(&term);
    assert!(
        txt.contains("✓ 2/4 tasks · Verify workspace release build"),
        "got:\n{txt}"
    );

    // When all tasks are completed, strip reflects 4/4 · all done
    state.apply_event(&StreamEvent::TodoUpdated {
        items: vec![
            TodoItem {
                id: "1".into(),
                content: "Step 1".into(),
                status: "completed".into(),
            },
            TodoItem {
                id: "2".into(),
                content: "Step 2".into(),
                status: "done".into(),
            },
        ],
    });
    term.draw(|f| render(f, &mut state)).unwrap();
    let done_txt = buffer_text(&term);
    assert!(
        done_txt.contains("✓ 2/2 tasks · all done"),
        "got:\n{done_txt}"
    );

    // Clearing todos hides the strip
    state.apply_event(&StreamEvent::TodoUpdated { items: Vec::new() });
    term.draw(|f| render(f, &mut state)).unwrap();
    let empty_txt = buffer_text(&term);
    assert!(!empty_txt.contains("tasks"), "got:\n{empty_txt}");
}

#[test]
fn ask_user_event_opens_modal_renders_and_builds_submissions() {
    use ratatui::backend::TestBackend;

    let mut state = AppState::default();
    state.apply_event(&StreamEvent::AskUser {
        id: "ask-42".into(),
        question: "Which target environments should we deploy?".into(),
        options: vec!["staging".into(), "canary".into(), "production".into()],
        multi_select: true,
    });

    assert_eq!(
        state.live_status.as_deref(),
        Some("waiting for your answer")
    );
    match &mut state.modal {
        Some(ActiveModal::AskUser {
            id,
            options,
            multi_select,
            cursor,
            checked,
            custom_input,
            ..
        }) => {
            assert_eq!(id, "ask-42");
            assert!(*multi_select);
            assert_eq!(options.len(), 3);
            checked[0] = true;
            checked[2] = true;
            *cursor = 2;
            let (ans, sel) =
                build_ask_user_submission(options, *multi_select, *cursor, checked, custom_input);
            assert_eq!(sel, vec!["staging".to_string(), "production".to_string()]);
            assert_eq!(ans, "staging, production");
        }
        _ => panic!("expected AskUser modal"),
    }

    let mut term = Terminal::new(TestBackend::new(110, 26)).unwrap();
    term.draw(|f| render(f, &mut state)).unwrap();
    let txt = buffer_text(&term);
    assert!(
        txt.contains("Which target environments should we deploy?"),
        "got:\n{txt}"
    );
    assert!(txt.contains("[✓] staging"), "got:\n{txt}");
    assert!(txt.contains("[ ] canary"), "got:\n{txt}");
    assert!(txt.contains("[✓] production"), "got:\n{txt}");
    assert!(txt.contains("Custom:"), "got:\n{txt}");

    // Single-select option vs custom answer submission
    let opts = vec!["Alpha".to_string(), "Beta".to_string()];
    assert_eq!(
        build_ask_user_submission(&opts, false, 1, &[false, false], ""),
        ("Beta".to_string(), vec!["Beta".to_string()])
    );
    assert_eq!(
        build_ask_user_submission(&opts, false, 2, &[false, false], "Gamma custom"),
        ("Gamma custom".to_string(), Vec::new())
    );
    assert_eq!(
        build_ask_user_submission(&[], false, 0, &[], "Freeform reply"),
        ("Freeform reply".to_string(), Vec::new())
    );
}

#[test]
fn subagent_start_and_done_render_live_chips_in_activity_feed() {
    let mut state = AppState::default();
    state.apply_event(&StreamEvent::SubagentStart {
        id: "sub-1".into(),
        role: "research".into(),
        persona: "code-analyst".into(),
        prompt_preview: "Inspect crate dependencies".into(),
    });

    assert_eq!(state.live_status.as_deref(), Some("⚡ research · running…"));
    let running_lines: Vec<String> = build_conversation_lines(&state)
        .iter()
        .map(|l| l.to_string())
        .collect();
    assert!(
        running_lines
            .iter()
            .any(|l| l.contains("⚡ research · running…")),
        "got: {running_lines:?}"
    );

    state.apply_event(&StreamEvent::SubagentDone {
        id: "sub-1".into(),
        role: "research".into(),
        status: "ok".into(),
        elapsed_ms: 1200,
        tir_hops: 4,
        summary: "Found 8 workspace crates cleanly wired.".into(),
    });

    assert_eq!(
        state.live_status.as_deref(),
        Some("✓ research · 4 hops · 1.2s")
    );
    let done_lines: Vec<String> = build_conversation_lines(&state)
        .iter()
        .map(|l| l.to_string())
        .collect();
    assert!(
        done_lines
            .iter()
            .any(|l| l.contains("✓ research · 4 hops · 1.2s")),
        "got: {done_lines:?}"
    );
    assert!(
        !done_lines.iter().any(|l| l.contains("running…")),
        "running chip should transition in-place: {done_lines:?}"
    );

    // Expanded trace reveals summary underneath chip
    state.thinking_visible = true;
    let expanded: Vec<String> = build_conversation_lines(&state)
        .iter()
        .map(|l| l.to_string())
        .collect();
    assert!(
        expanded
            .iter()
            .any(|l| l.contains("Found 8 workspace crates cleanly wired.")),
        "got: {expanded:?}"
    );
}

#[test]
fn subagents_modal_and_progress_render_cleanly() {
    let mut state = AppState::default();
    state.apply_event(&StreamEvent::SubagentStart {
        id: "sub-42".into(),
        role: "coder".into(),
        persona: "coder".into(),
        prompt_preview: "Add steering bar".into(),
    });
    state.apply_event(&StreamEvent::SubagentProgress {
        id: "sub-42".into(),
        role: "coder".into(),
        status: "running".into(),
        step: 3,
        max_steps: 8,
        tir_hops: 5,
        tool_calls: 2,
        elapsed_ms: 4100,
        activity: "edit_file src/lib.rs".into(),
        kind: Some("tool".into()),
    });
    assert!(
        state.live_status.as_deref().unwrap_or("").contains("3/8"),
        "got: {:?}",
        state.live_status
    );
    let info = SubagentInfo {
        id: "sub-42".into(),
        parent_session_id: "sess-1".into(),
        scope: Some("code".into()),
        role: "coder".into(),
        persona: "coder".into(),
        model: "inkling2-mini".into(),
        thinking_level: "high".into(),
        read_only: false,
        status: "running".into(),
        step: 3,
        max_steps: 8,
        elapsed_ms: 4100,
        tir_hops: 5,
        tool_calls: 2,
        last_activity: "edit_file src/lib.rs".into(),
        prompt: "Add steering bar".into(),
        prompt_preview: "Add steering bar".into(),
        summary: String::new(),
        steering_count: 1,
        created_at: "2026-12-04T00:00:00Z".into(),
        updated_at: "2026-12-04T00:00:04Z".into(),
    };
    // An agent starting or finishing must not rewrap a reader's transcript.
    {
        let mut reader = AppState {
            session_subagents: vec![info.clone()],
            ..Default::default()
        };
        for _ in 0..40 {
            reader.push_system("Stable geometry");
        }
        let mut view = Terminal::new(ratatui::backend::TestBackend::new(120, 32)).unwrap();
        let mut width = |s: &mut AppState| {
            view.draw(|f| render(f, s)).unwrap();
            s.transcript_area.unwrap().width
        };
        let panel = width(&mut reader);
        reader.selection = Some(Selection {
            anchor: crate::selection::SelPos { row: 1, col: 3 },
            ext: crate::selection::SelPos { row: 2, col: 3 },
        });
        assert_eq!(width(&mut reader), panel);
        reader.session_subagents.clear();
        assert_eq!(width(&mut reader), panel);
        reader.selection = None;
        reader.scroll = 3;
        assert_eq!(width(&mut reader), panel);
        reader.scroll = 0;
        let full = width(&mut reader);
        assert!(full > panel);
        reader.scroll = 4;
        reader.session_subagents.push(info.clone());
        assert_eq!(width(&mut reader), full);
    }
    state.session_subagents = vec![info.clone()];
    state.modal = Some(ActiveModal::Subagents {
        items: vec![info.clone()],
        selected: 0,
        scope_all: false,
        detail: Some(Box::new(SubagentDetail {
            info,
            events: vec![],
            messages: vec![],
            live_reasoning: String::new(),
            live_content: String::new(),
        })),
        tab: 0,
        scroll: 0,
        input_mode: SubagentModalInput::Steer { interrupt: true },
        input_buf: "focus on tests".into(),
    });
    let backend = ratatui::backend::TestBackend::new(110, 32);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, &mut state)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("Subagent Fleet"));
    assert!(rendered.contains("INTERRUPT & STEER"));
}

#[test]
fn checkpoint_created_records_latest_and_surfaces_undo_hint() {
    use ratatui::backend::TestBackend;

    let mut state = AppState {
        session_id: Some("sess-cp1".into()),
        sidebar_visible: true,
        ..Default::default()
    };
    state.apply_event(&StreamEvent::CheckpointCreated {
        session_id: "sess-cp1".into(),
        turn_id: "turn-007".into(),
        tree_hash: "deadbeef1234567890abcdef".into(),
        label: "before edit".into(),
    });

    let cp = state
        .latest_checkpoint
        .as_ref()
        .expect("latest checkpoint recorded");
    assert_eq!(cp.session_id, "sess-cp1");
    assert_eq!(cp.turn_id, "turn-007");
    assert_eq!(cp.tree_hash, "deadbeef1234567890abcdef");

    let lines: Vec<String> = build_conversation_lines(&state)
        .iter()
        .map(|l| l.to_string())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("deadbeef") && l.contains("/undo restores checkpoint")),
        "got: {lines:?}"
    );

    let mut term = Terminal::new(TestBackend::new(120, 24)).unwrap();
    term.draw(|f| render(f, &mut state)).unwrap();
    let txt = buffer_text(&term);
    assert!(txt.contains("/undo"), "got:\n{txt}");
    assert!(
        txt.to_ascii_lowercase().contains("checkpoint (/undo)"),
        "got:\n{txt}"
    );
}

#[test]
fn bg_tasks_modal_renders_list_and_tail_output() {
    use ratatui::backend::TestBackend;

    let mut term = Terminal::new(TestBackend::new(120, 26)).unwrap();
    let mut state = AppState {
        modal: Some(ActiveModal::BackgroundTasks {
            tasks: Vec::new(),
            selected: 0,
            output_preview: None,
            output_scroll: 0,
        }),
        ..Default::default()
    };
    term.draw(|f| render(f, &mut state)).unwrap();
    let empty_txt = buffer_text(&term);
    assert!(
        empty_txt.contains("No background tasks running"),
        "got:\n{empty_txt}"
    );

    // Populated task list with tail output preview
    state.modal = Some(ActiveModal::BackgroundTasks {
        tasks: vec![BackgroundTaskInfo {
            id: "bg-abcdef12".into(),
            label: "cargo-watch".into(),
            command: "cargo test --offline".into(),
            cwd: "/home/modesty-owner/modesty".into(),
            status: "running".into(),
            running: true,
            pid: Some(4242),
            exit_code: None,
            started_at: "2026-12-01T00:00:00Z".into(),
            finished_at: None,
            elapsed_secs: 4.5,
            log_path: "/tmp/bg-abcdef12.log".into(),
        }],
        selected: 0,
        output_preview: Some(BackgroundTaskOutput {
            id: "bg-abcdef12".into(),
            status: "running".into(),
            running: true,
            exit_code: None,
            elapsed_s: 4.5,
            output: "running 18 tests\ntest result: ok. 18 passed".into(),
            log_path: "/tmp/bg-abcdef12.log".into(),
        }),
        output_scroll: 0,
    });
    term.draw(|f| render(f, &mut state)).unwrap();
    let txt = buffer_text(&term);
    assert!(
        txt.contains("Background Tasks · 1 running / 1 total"),
        "got:\n{txt}"
    );
    assert!(txt.contains("cargo-watch"), "got:\n{txt}");
    assert!(txt.contains("test result: ok. 18 passed"), "got:\n{txt}");
}

#[test]
fn modals_and_layout_do_not_panic_on_tiny_and_huge_terminals() {
    use modesty_core::ScopesFile;
    use ratatui::backend::TestBackend;

    let sample_approval = || PendingApproval {
        id: "ap-tiny".into(),
        created_at: "2026-12-05T00:00:00Z".into(),
        session_id: "sess-1".into(),
        request: EffectRequest::WriteFile {
            path: "x.txt".into(),
            content: "hi".into(),
        },
        summary: "write x.txt".into(),
        risk: RiskTier::Medium,
        tool_call_id: None,
        tool_name: None,
        delete: None,
    };

    let make_modals = || -> Vec<ActiveModal> {
        vec![
            ActiveModal::ModelPicker {
                models: vec![ModelInfo {
                    id: "inkling2-mini".into(),
                    owned_by: "basalt".into(),
                    max_model_len: Some(131072),
                    loaded: true,
                    provider: Some("local".into()),
                    note: None,
                }],
                selected: 0,
            },
            ActiveModal::SessionPicker {
                sessions: vec![SessionSummary {
                    id: "sess-1".into(),
                    title: "Test".into(),
                    updated_at: "2026-12-05T00:00:00Z".into(),
                    message_count: 3,
                    scope: None,
                    origin: None,
                    archived: false,
                }],
                selected: 0,
            },
            ActiveModal::ScopePicker {
                scopes: ScopesFile::builtin_defaults().list(),
                selected: 0,
            },
            ActiveModal::SentinelDrawer {
                cases: vec![],
                selected: 0,
            },
            ActiveModal::AskUser {
                id: "ask-1".into(),
                question: "Proceed?".into(),
                options: vec!["Yes".into(), "No".into()],
                multi_select: false,
                cursor: 0,
                checked: vec![false, false],
                custom_input: String::new(),
            },
            ActiveModal::BackgroundTasks {
                tasks: vec![],
                selected: 0,
                output_preview: None,
                output_scroll: 999,
            },
            ActiveModal::Subagents {
                items: vec![],
                selected: 0,
                scope_all: false,
                detail: None,
                tab: 0,
                scroll: 999,
                input_mode: SubagentModalInput::None,
                input_buf: String::new(),
            },
        ]
    };

    for (w, h) in [(0u16, 0u16), (3, 2), (5, 3), (10, 5), (1000, 800)] {
        // Check centered_modal_rect invariants directly (no u16 overflow, always in-bounds)
        let area = Rect::new(0, 0, w, h);
        if let Some(r) = centered_modal_rect(area, 92, 68, 128, pct_of_dim(h, 86), 18, 42) {
            assert_eq!(
                r.intersection(area),
                r,
                "modal rect out of bounds for {w}x{h}"
            );
        } else {
            assert!(w < 4 || h < 3, "unexpected None for {w}x{h}");
        }

        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        for modal in make_modals() {
            let mut state = AppState {
                modal: Some(modal),
                sidebar_visible: true,
                ..Default::default()
            };
            state.set_input("/m".into());
            term.draw(|f| render(f, &mut state)).unwrap();
        }

        // Approval modal on tiny & huge terminals
        let mut state = AppState::default();
        state.enqueue_pending(sample_approval());
        term.draw(|f| render(f, &mut state)).unwrap();
    }
}

#[test]
fn is_streaming_not_poisoned_by_subagent_done_or_toast() {
    let mut s = AppState::default();
    assert!(!s.is_streaming());

    s.apply_event(&StreamEvent::SubagentStart {
        id: "sub-1".into(),
        role: "research".into(),
        persona: "research".into(),
        prompt_preview: "scan".into(),
    });
    assert!(
        !s.is_streaming(),
        "SubagentStart must not lock input as streaming"
    );

    s.apply_event(&StreamEvent::SubagentDone {
        id: "sub-1".into(),
        role: "research".into(),
        status: "ok".into(),
        elapsed_ms: 500,
        tir_hops: 2,
        summary: "done".into(),
    });
    assert!(s.live_status.is_some());
    assert!(
        !s.is_streaming(),
        "SubagentDone must NOT permanently poison is_streaming()"
    );
    assert!(
        !s.needs_fast_tick(),
        "SubagentDone must not peg 62.5Hz redraws"
    );

    s.set_toast_status("status toast", Duration::from_secs(5));
    assert!(
        !s.is_streaming(),
        "Status toast must NOT poison is_streaming()"
    );
}

#[tokio::test]
async fn release_key_events_are_ignored_in_handle_key() {
    let tmp = std::env::temp_dir().join(format!("modesty-tui-test-rel-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let runtime = ModestyRuntime::init_with_passphrase(cfg, vault, None).unwrap();
    let (ev_tx, _ev_rx) = tokio::sync::mpsc::unbounded_channel();

    let mut state = AppState::default();
    let press = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    let mut release = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;

    handle_key(&mut state, press, &runtime, &ev_tx).await;
    handle_key(&mut state, release, &runtime, &ev_tx).await;
    assert_eq!(state.input, "a", "KeyEventKind::Release must be ignored");

    // Also test /goal is forwarded (not rejected as Unknown command)
    handle_command(&mut state, "/goal ship audit fixes", &runtime, &ev_tx).await;
    state.cancel_active_turn(Some(&runtime));
    assert!(
        !state
            .messages
            .iter()
            .any(|m| m.text.contains("Unknown command")),
        "/goal should be forwarded, not rejected as unknown"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn unicode_cjk_emoji_width_and_grapheme_cursor_editing() {
    let mut s = AppState::default();
    // Insert CJK + ZWJ family emoji + combining acute accent
    s.insert_str("日本語👨‍👩‍👧‍👦e\u{0301}!");
    assert_eq!(s.grapheme_len(), 6); // 日, 本, 語, 👨‍👩‍👧‍👦, é, !
    assert_eq!(s.cursor, 6);

    // Single backspace deletes `!`
    s.backspace();
    assert_eq!(s.input, "日本語👨‍👩‍👧‍👦e\u{0301}");
    // Single backspace deletes entire combining cluster `e\u{0301}`
    s.backspace();
    assert_eq!(s.input, "日本語👨‍👩‍👧‍👦");
    // Single backspace deletes entire ZWJ family emoji in one step
    s.backspace();
    assert_eq!(s.input, "日本語");
    assert_eq!(s.cursor, 3);

    // Cursor position accounts for width-2 CJK glyphs (3 CJK chars = 6 cells)
    assert_eq!(compute_cursor_offset("日本語", 10), (0, 6));
    // Width-2 CJK glyph at col 4 of width-5 area cannot split; wraps cleanly to row 1 col 2
    assert_eq!(compute_cursor_offset("日本語", 5), (1, 2));

    // wrapped_line_rows handles width-2 CJK long words accurately
    let line = Line::from("日本語漢字"); // 5 CJK chars = 10 cells
    assert_eq!(wrapped_line_rows(&line, 5), 3); // 2 chars (4 cells) + 2 chars (4 cells) + 1 char (2 cells)
}

#[test]
fn runtime_forwarded_commands_include_goal_and_plan() {
    assert!(is_runtime_forwarded_command("/goal"));
    assert!(is_runtime_forwarded_command("/goals"));
    assert!(is_runtime_forwarded_command("/plan"));
    assert!(is_runtime_forwarded_command("/orders"));
    assert!(!is_runtime_forwarded_command("/unknown"));
}

#[test]
fn approval_queue_fifo_and_arming_delay() {
    let mk = |id: &str| PendingApproval {
        id: id.into(),
        created_at: "2026-12-05T00:00:00Z".into(),
        session_id: "s1".into(),
        request: EffectRequest::WriteFile {
            path: format!("{id}.txt"),
            content: "x".into(),
        },
        summary: format!("write {id}.txt"),
        risk: RiskTier::Medium,
        tool_call_id: None,
        tool_name: None,
        delete: None,
    };

    let mut s = AppState::default();
    s.enqueue_pending(mk("first"));
    s.enqueue_pending(mk("second"));
    assert_eq!(s.pending_queue.len(), 2);
    assert_eq!(s.pending().unwrap().id, "first");
    // Immediately after opening, approval keys are NOT armed yet (350ms guard)
    assert!(!s.is_approval_armed());

    // Simulate elapsed > 350ms
    s.pending_opened_at = Some(Instant::now() - Duration::from_millis(400));
    assert!(s.is_approval_armed());

    // Popping first advances to second in FIFO order and re-arms delay
    let popped = s.pop_pending().unwrap();
    assert_eq!(popped.id, "first");
    assert_eq!(s.pending().unwrap().id, "second");
    assert!(!s.is_approval_armed());
}

#[test]
fn ansi_escape_and_control_sanitization() {
    let hostile = "\x1b[31mRED\x1b[0m \x1b]0;pwned title\x07\x1b]52;c;ZGF0YQ==\x1b\\\x00\x08hello\nworld\u{009b}2J";
    let clean = sanitize_terminal_text(hostile);
    assert_eq!(clean, "RED hello\nworld");
    assert!(!clean.contains('\x1b'));
    assert!(!clean.contains('\x07'));
    assert!(!clean.contains('\x00'));

    let line = sanitize_effect_line("\x1b[2J\x1b[Hok\tval\nnext");
    assert_eq!(line, "ok  val next");
}

#[test]
fn wcag_aa_contrast_and_linear_lerp_nan_safety() {
    // Brand theme on #22201E
    let brand = TuiTheme::Brand.palette();
    assert_ne!(
        brand.code_bg, brand.bg,
        "Brand code_bg must have distinct elevation"
    );
    for (name, fg) in [
        ("text", brand.text),
        ("muted", brand.muted),
        ("dim", brand.dim),
        ("accent", brand.accent),
        ("secondary", brand.secondary),
        ("ok", brand.ok),
        ("warn", brand.warn),
        ("err", brand.err),
        ("tir", brand.tir),
    ] {
        let cr = wcag_contrast_ratio(fg, brand.bg);
        assert!(cr >= 4.5, "Brand.{name} failed WCAG AA on bg: {cr:.2}:1");
    }
    assert!(
        wcag_contrast_ratio(brand.border, brand.bg) >= 3.0,
        "Brand.border must pass WCAG 3.0:1 UI contrast"
    );
    assert!(
        wcag_contrast_ratio(brand.code_fg, brand.code_bg) >= 4.5,
        "Brand.code_fg on code_bg must pass WCAG 4.5:1"
    );
    assert!(
        wcag_contrast_ratio(brand.accent_fg, brand.err) >= 4.5,
        "Seal banner accent_fg on err must pass WCAG 4.5:1"
    );

    // All 6 legacy themes against standard dark terminal #121214
    let dark_bg = Color::Rgb(18, 18, 20);
    for theme in [
        TuiTheme::Instrument,
        TuiTheme::Synthwave,
        TuiTheme::Fireside,
        TuiTheme::Obsidian,
        TuiTheme::Matcha,
        TuiTheme::Twilight,
    ] {
        let p = theme.palette();
        for (name, fg) in [
            ("text", p.text),
            ("muted", p.muted),
            ("dim", p.dim),
            ("err", p.err),
            ("ok", p.ok),
            ("warn", p.warn),
        ] {
            let cr = wcag_contrast_ratio(fg, dark_bg);
            assert!(cr >= 4.5, "{theme:?}.{name} failed WCAG AA: {cr:.2}:1");
        }
        assert!(
            wcag_contrast_ratio(p.border, dark_bg) >= 3.0,
            "{theme:?}.border failed WCAG 3.0:1"
        );
        assert!(
            wcag_contrast_ratio(p.accent_fg, p.err) >= 4.5,
            "{theme:?} seal banner failed WCAG 4.5:1"
        );
    }

    // lerp_rgb NaN guard + linear sRGB midpoint
    let a = Color::Rgb(254, 104, 80);
    let b = Color::Rgb(64, 180, 174);
    assert_eq!(lerp_rgb(a, b, f32::NAN), a);
    assert_eq!(lerp_rgb(a, b, f32::INFINITY), a);
    let mid = lerp_rgb(Color::Rgb(0, 0, 0), Color::Rgb(255, 255, 255), 0.5);
    // Linear sRGB 50% gray is ~188, NOT 128!
    assert_eq!(mid, Color::Rgb(188, 188, 188));
}

#[test]
fn huge_conversation_viewport_slices_past_u16_max() {
    use ratatui::backend::TestBackend;

    let mut state = AppState::default();
    // Create > 70,000 lines via 200 messages * 360 lines each
    let big = "line\n".repeat(360);
    for _ in 0..200 {
        state.push_system(big.clone());
    }
    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    term.draw(|f| render(f, &mut state)).unwrap();
    assert!(state.max_scroll > u16::MAX as usize);
    state.scroll = state.max_scroll;
    term.draw(|f| render(f, &mut state)).unwrap();
}

#[test]
fn tui_groups_parallel_tir_batch_into_single_activity_entry() {
    let mut state = AppState::default();
    for (idx, (tool, ms, ok)) in [
        ("fs_inspect", 1.1, true),
        ("read_file", 0.4, true),
        ("read_file", 0.3, false),
    ]
    .into_iter()
    .enumerate()
    {
        state.apply_event(&StreamEvent::TirHop {
            tool: tool.into(),
            summary: format!("call {idx}"),
            output_preview: "ok".into(),
            latency_ms: ms,
            ok,
            batch_id: Some("b1".into()),
            batch_index: Some(idx),
            call_id: Some(format!("b1-{idx}")),
            execution_mode: Some("parallel".into()),
            batch_wall_ms: Some(1.2),
        });
    }
    // Must collapse into ONE grouped batch entry, not 3 sequential entries.
    assert_eq!(state.tir_hops.len(), 1);
    let line = &state.tir_hops[0];
    assert!(line.contains("batch[b1]"), "got: {line}");
    assert!(line.contains("3 calls"), "got: {line}");
    assert!(line.contains("fs_inspect/par"), "got: {line}");
    assert!(line.contains("wall 1.2ms"), "got: {line}");

    let assistant = state
        .messages
        .iter()
        .find(|m| m.role == Some(Role::Assistant))
        .expect("assistant message");
    assert_eq!(assistant.tir.len(), 1);
    assert_eq!(assistant.tir[0], *line);
}

#[test]
fn wrapped_input_cursor_matches_rendered_word_wrap_exactly() {
    use ratatui::backend::TestBackend;

    // Issue #44 exact repro: 60-col terminal (text_area.width = 54), 50 'a' + space + 10 'b'.
    let mut state = AppState::default();
    let sample = format!("{} {}", "a".repeat(50), "b".repeat(10));
    state.insert_str(&sample);

    let mut term = Terminal::new(TestBackend::new(60, 18)).unwrap();
    term.draw(|f| render(f, &mut state)).unwrap();
    let cursor_pos = term.get_cursor_position().unwrap();

    // text_area.x = pad_x(2) + prompt_w(2) = 4, text_area.width = 54.
    // Row 0: 50 'a' + ' ' (51 cols); Row 1: 10 'b' (cols 4..14) -> cursor must sit at col 14!
    let buf = term.backend().buffer();
    let row_b_y = cursor_pos.y;
    let rendered_row_b: String = (4..14)
        .map(|x| buf[(x, row_b_y)].symbol().to_string())
        .collect();
    assert_eq!(rendered_row_b, "bbbbbbbbbb");
    assert_eq!(
        cursor_pos.x, 14,
        "cursor must sit immediately after 10th 'b' at screen col 14, not mid-word"
    );

    // Moving cursor left by 3 graphemes must land directly on the 8th 'b' (col 11).
    state.cursor -= 3;
    term.draw(|f| render(f, &mut state)).unwrap();
    let cursor_pos = term.get_cursor_position().unwrap();
    assert_eq!(cursor_pos.x, 11);
    assert_eq!(cursor_pos.y, row_b_y);

    // Tall manually-entered multiline input (8 lines) scrolls the viewport so cursor stays on line 8.
    let mut tall = AppState::default();
    for i in 1..=8 {
        if i > 1 {
            tall.insert_char('\n');
        }
        tall.insert_str(&format!("line {i}"));
    }
    term.draw(|f| render(f, &mut tall)).unwrap();
    let cursor_pos = term.get_cursor_position().unwrap();
    let buf = term.backend().buffer();
    let cursor_row_text: String = (4..10)
        .map(|x| buf[(x, cursor_pos.y)].symbol().to_string())
        .collect();
    assert_eq!(cursor_row_text, "line 8");
    assert_eq!(cursor_pos.x, 10);
    assert!(
        tall.input_scroll > 0,
        "tall composer must scroll to keep cursor visible"
    );
}

#[test]
fn multiline_paste_condenses_into_atomic_placeholder_and_expands_on_send() {
    let mut state = AppState::default();
    state.insert_str("review this: ");

    // Issue #43 repro: 8-line bracketed paste
    let pasted = (1..=8)
        .map(|i| format!("line {i} of the paste content here"))
        .collect::<Vec<_>>()
        .join("\n");
    handle_paste(&mut state, &pasted);

    // Composer displays a single condensed placeholder token, keeping height compact (1 line).
    assert_eq!(state.input, "review this: [Pasted #1: 8 lines]");
    assert_eq!(state.pasted_chunks.len(), 1);
    assert_eq!(state.input.split('\n').count(), 1);

    // Sending expands the placeholder back to the full pasted payload without loss.
    let expanded = state.expand_input();
    assert_eq!(expanded, format!("review this: {pasted}"));

    // A single backspace right after the placeholder deletes the whole token atomically.
    state.backspace();
    assert_eq!(state.input, "review this: ");
    assert!(state.pasted_chunks.is_empty());

    // Short 2-line paste stays inline without condensation.
    handle_paste(&mut state, "short a\nshort b");
    assert_eq!(state.input, "review this: short a\nshort b");
    assert!(state.pasted_chunks.is_empty());
}

#[test]
fn update_slash_command_is_registered_and_renders_all_phases() {
    assert!(
        SLASH_COMMANDS.iter().any(|(cmd, _)| *cmd == "/update"),
        "/update must be listed in SLASH_COMMANDS for autocomplete and /help"
    );

    let backend = ratatui::backend::TestBackend::new(100, 32);
    let mut term = Terminal::new(backend).unwrap();
    let mut state = AppState::default();

    let upd = UpdateModalState::new("lEWFkRAD/modesty".to_string(), false, false);
    state.modal = Some(ActiveModal::Update(Box::new(upd)));
    state.update_in_flight = true;
    assert!(state.needs_fast_tick());
    term.draw(|f| render(f, &mut state)).unwrap();

    let check = modesty_core::GithubReleaseCheck {
        repo: "lEWFkRAD/modesty".into(),
        current_version: "0.1.0".into(),
        latest_version: "0.2.0".into(),
        tag_name: "v0.2.0".into(),
        release_name: "Modesty v0.2.0".into(),
        html_url: "https://github.com/lEWFkRAD/modesty/releases/tag/v0.2.0".into(),
        published_at: "2026-12-13T12:00:00Z".into(),
        prerelease: false,
        release_notes: "## Highlights\n- TUI self-update from GitHub".into(),
        update_available: true,
        target_os: "linux".into(),
        target_arch: "x86_64".into(),
        asset: Some(modesty_core::GithubReleaseAsset {
            name: "modesty-Linux-X64".into(),
            download_url: "https://github.com/lEWFkRAD/modesty/releases/download/v0.2.0/modesty-Linux-X64".into(),
            size: 12_600_000,
            sha256: Some("a".repeat(64)),
        }),
        checksum_asset_url: None,
        desktop_binary_asset: Some(modesty_core::GithubReleaseAsset {
            name: "modesty-desktop-Linux-X64".into(),
            download_url: "https://github.com/lEWFkRAD/modesty/releases/download/v0.2.0/modesty-desktop-Linux-X64".into(),
            size: 1_200_000,
            sha256: Some("b".repeat(64)),
        }),
        desktop_checksum_asset_url: None,
        desktop_assets_archive: Some(modesty_core::GithubReleaseAsset {
            name: "modesty-desktop-assets.tar.gz".into(),
            download_url: "https://github.com/lEWFkRAD/modesty/releases/download/v0.2.0/modesty-desktop-assets.tar.gz".into(),
            size: 400_000,
            sha256: Some("c".repeat(64)),
        }),
        desktop_assets_checksum_url: None,
        available_assets: vec![
            "modesty-Linux-X64".into(),
            "modesty-desktop-Linux-X64".into(),
            "modesty-desktop-assets.tar.gz".into(),
        ],
    };
    assert!(state
        .apply_update_event(modesty_core::UpdateProgressEvent::Checked(Box::new(
            check.clone()
        )))
        .is_none());
    assert!(!state.update_in_flight);
    term.draw(|f| render(f, &mut state)).unwrap();

    state.apply_update_event(modesty_core::UpdateProgressEvent::Downloading {
        asset_name: "modesty-Linux-X64".into(),
        downloaded_bytes: 6_300_000,
        total_bytes: Some(12_600_000),
    });
    assert!(state.update_in_flight);
    term.draw(|f| render(f, &mut state)).unwrap();

    state.apply_update_event(modesty_core::UpdateProgressEvent::Verifying {
        expected_sha256: Some("a".repeat(64)),
    });
    state.apply_update_event(modesty_core::UpdateProgressEvent::Verified {
        sha256: "a".repeat(64),
        matched_expected: true,
    });
    state.apply_update_event(modesty_core::UpdateProgressEvent::SmokeTesting);
    state.apply_update_event(modesty_core::UpdateProgressEvent::Installing {
        dest_path: std::path::PathBuf::from("/tmp/modesty"),
    });
    state.apply_update_event(modesty_core::UpdateProgressEvent::Completed(Box::new(
        modesty_core::GithubInstallResult {
            repo: "lEWFkRAD/modesty".into(),
            tag_name: "v0.2.0".into(),
            previous_version: "0.1.0".into(),
            installed_version: "0.2.0".into(),
            installed_version_output: "modesty 0.2.0".into(),
            asset_name: "modesty-Linux-X64".into(),
            sha256: "a".repeat(64),
            verified_against_release: true,
            dest_path: std::path::PathBuf::from("/tmp/modesty"),
            backup_path: std::path::PathBuf::from("/tmp/modesty.prev"),
            desktop_binary: Some(modesty_core::DesktopBinaryInstallResult {
                asset_name: "modesty-desktop-Linux-X64".into(),
                installed_version_output: "modesty-desktop 0.2.0".into(),
                sha256: "b".repeat(64),
                verified_against_release: true,
                dest_path: std::path::PathBuf::from("/tmp/modesty-desktop"),
                backup_path: std::path::PathBuf::from("/tmp/modesty-desktop.prev"),
            }),
            desktop_assets: Some(modesty_core::DesktopAssetsInstallResult {
                asset_name: "modesty-desktop-assets.tar.gz".into(),
                sha256: "c".repeat(64),
                verified_against_release: true,
                dest_dir: std::path::PathBuf::from("/tmp/desktop"),
                backup_dir: std::path::PathBuf::from("/tmp/desktop.prev"),
            }),
            desktop_note: None,
        },
    )));
    assert!(!state.update_in_flight);
    assert!(state
        .messages
        .iter()
        .any(|m| m.text.contains("Updated Modesty to v0.2.0") && m.text.contains("desktop shell")));
    term.draw(|f| render(f, &mut state)).unwrap();
    let buf_text: String = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(buf_text.contains("Updated to v0.2.0"));
    assert!(buf_text.contains("modesty-desktop-Linux-X64"));
}

#[test]
fn update_auto_install_triggers_on_checked_event() {
    let mut state = AppState::default();
    let upd = UpdateModalState::new("lEWFkRAD/modesty".to_string(), true, false);
    state.modal = Some(ActiveModal::Update(Box::new(upd)));
    state.update_in_flight = true;

    let check = modesty_core::GithubReleaseCheck {
        repo: "lEWFkRAD/modesty".into(),
        current_version: "0.1.0".into(),
        latest_version: "0.2.0".into(),
        tag_name: "v0.2.0".into(),
        release_name: "Modesty v0.2.0".into(),
        html_url: "https://github.com/lEWFkRAD/modesty/releases/tag/v0.2.0".into(),
        published_at: "2026-12-13T12:00:00Z".into(),
        prerelease: false,
        release_notes: String::new(),
        update_available: true,
        target_os: "linux".into(),
        target_arch: "x86_64".into(),
        asset: Some(modesty_core::GithubReleaseAsset {
            name: "modesty-Linux-X64".into(),
            download_url:
                "https://github.com/lEWFkRAD/modesty/releases/download/v0.2.0/modesty-Linux-X64"
                    .into(),
            size: 1000,
            sha256: None,
        }),
        checksum_asset_url: None,
        desktop_binary_asset: None,
        desktop_checksum_asset_url: None,
        desktop_assets_archive: None,
        desktop_assets_checksum_url: None,
        available_assets: vec!["modesty-Linux-X64".into()],
    };
    let trigger =
        state.apply_update_event(modesty_core::UpdateProgressEvent::Checked(Box::new(check)));
    assert!(trigger.is_some());
    let (triggered_check, force) = trigger.unwrap();
    assert_eq!(triggered_check.tag_name, "v0.2.0");
    assert!(!force);
}

#[test]
fn build_restart_args_preserves_global_flags_and_updates_session() {
    use std::ffi::OsString;
    let orig: Vec<OsString> = [
        "--config",
        "/tmp/c.toml",
        "--auto-approve",
        "tui",
        "--session",
        "old-sid",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let rebuilt = build_restart_args(&orig, Some("new-sid"));
    assert_eq!(
        rebuilt,
        vec![
            OsString::from("--config"),
            OsString::from("/tmp/c.toml"),
            OsString::from("--auto-approve"),
            OsString::from("tui"),
            OsString::from("--session"),
            OsString::from("new-sid"),
        ]
    );
}

#[test]
fn mouse_drag_selects_transcript_text_and_manual_copy_toasts() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::backend::TestBackend;

    let mut s = AppState::default();
    s.push_user("hello world");
    s.apply_event(&StreamEvent::ContentDelta {
        text: "second line".into(),
    });

    // Render one frame so the renderer records the transcript pane rect.
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| render(f, &mut s)).unwrap();
    let area = s
        .transcript_area
        .expect("transcript_area must be set after render");

    // Left-button down starts the selection anchor, drag extends it.
    handle_mouse(
        &mut s,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.left() + 2,
            row: area.top() + 1,
            modifiers: KeyModifiers::NONE,
        },
    );
    handle_mouse(
        &mut s,
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: area.left() + 12,
            row: area.top() + 3,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert!(
        s.selection.is_some(),
        "drag must create an active selection"
    );

    // Manual copy path: clipboard backend always resolves (OSC 52), so the toast confirms.
    copy_selection_manual(&mut s);
    let toast = s.live_status.as_deref().unwrap_or("");
    assert!(
        toast.contains("Copied"),
        "manual copy must toast success, got: {toast:?}"
    );

    // Esc clears the selection.
    clear_selection(&mut s);
    assert!(
        s.selection.is_none(),
        "clear_selection must drop the selection"
    );
}

#[test]
fn copy_selection_manual_without_selection_hints() {
    let mut s = AppState::default();
    copy_selection_manual(&mut s);
    let toast = s.live_status.as_deref().unwrap_or("");
    assert!(
        toast.contains("nothing selected"),
        "copy without a selection must hint, got: {toast:?}"
    );
}

#[test]
fn selection_spans_multiple_visual_rows() {
    // Regression: the absolute row counter must advance by one per visual row,
    // not by the row's display width, otherwise selections past the first row
    // silently collapse to a single row.
    use ratatui::backend::TestBackend;
    let mut s = AppState::default();
    s.push_user("hello");
    s.apply_event(&StreamEvent::ContentDelta {
        text: "the quick brown fox jumps".into(),
    });

    let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
    term.draw(|f| render(f, &mut s)).unwrap();

    // Selection rows now start at the scrollable header (mouse +
    // nameplate), so the first conversation row sits below it.
    let base = s.transcript_header_rows;
    s.selection = Some(Selection {
        anchor: crate::selection::SelPos { row: base, col: 4 },
        ext: crate::selection::SelPos {
            row: base + 2,
            col: 20,
        },
    });
    let txt = crate::selection::selected_text(&s).expect("selection must resolve");
    assert!(txt.contains("llo"), "row 0 tail missing: {txt:?}");
    assert!(
        txt.contains("the quick brown fox"),
        "row 2 text missing — selection collapsed to one row: {txt:?}"
    );
}

#[test]
fn selection_highlights_and_copies_identically_when_dragged_upward() {
    // Regression: dragging from bottom to top (anchor below ext) must produce the
    // same highlight and copied text as a downward drag.
    use ratatui::backend::TestBackend;

    let mut s = AppState::default();
    s.push_user("hello");
    s.apply_event(&StreamEvent::ContentDelta {
        text: "the quick brown fox jumps".into(),
    });

    let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
    term.draw(|f| render(f, &mut s)).unwrap();
    let area = s
        .transcript_area
        .expect("transcript_area must be set after render");

    // Upward drag: anchor on a lower row, ext on a higher row.
    // Rows start at the scrollable header, so offset by its height.
    let base = s.transcript_header_rows;
    s.selection = Some(Selection {
        anchor: crate::selection::SelPos {
            row: base + 2,
            col: 20,
        },
        ext: crate::selection::SelPos { row: base, col: 4 },
    });

    // The painter must not panic and must paint something (highlight rows exist).
    // The band uses the theme's border seam color; monochrome falls back to REVERSED.
    term.draw(|f| render(f, &mut s)).unwrap();
    let buf = term.backend().buffer();
    let mut highlighted = 0usize;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &buf[(x, y)];
            if cell.modifier.contains(ratatui::style::Modifier::REVERSED)
                || cell.bg == s.palette().border
            {
                highlighted += 1;
            }
        }
    }
    assert!(highlighted > 0, "upward drag must paint a highlight");

    // And the copied text must match the downward-drag equivalent.
    let txt = crate::selection::selected_text(&s).expect("upward selection must resolve");
    assert!(txt.contains("llo"), "row 0 tail missing: {txt:?}");
    assert!(
        txt.contains("the quick brown fox"),
        "row 2 text missing: {txt:?}"
    );
}

#[test]
fn artifacts_extract_html_svg_mermaid_sdoc_and_attached_files() {
    let mut s = AppState::default();
    let dir = tempfile::tempdir().unwrap();
    let html_file = dir.path().join("report.html");
    std::fs::write(
        &html_file,
        "<html><head><title>Disk Report</title></head><body><h1>Hi</h1></body></html>",
    )
    .unwrap();

    s.apply_event(&StreamEvent::ContentDelta {
        text: concat!(
            "Here is a page:\n",
            "```html\n<title>Inline App</title><h1>Hello</h1>\n```\n\n",
            "And a diagram:\n",
            "```mermaid\nflowchart TD\n  A[Start] --> B[Done]\n```\n\n",
            "And an SVG:\n",
            "```svg\n<svg width=\"10\" height=\"10\"><rect width=\"10\" height=\"10\"/></svg>\n```\n\n",
            "@doc title=\"Ops Brief\"\n@section title=\"Summary\"\nAll systems nominal.\n@end\n"
        )
        .into(),
    });
    s.apply_event(&StreamEvent::FileAttached {
        path: html_file.to_string_lossy().to_string(),
        label: Some("Disk Report".to_string()),
        name: "report.html".to_string(),
        size: 80,
    });

    let items = crate::artifacts::extract_artifacts_from_state(&s);
    assert!(
        items.len() >= 5,
        "expected at least 5 artifacts, got {}",
        items.len()
    );
    assert!(items
        .iter()
        .any(|a| a.kind == crate::artifacts::ArtifactKind::Html && a.title == "Inline App"));
    assert!(items
        .iter()
        .any(|a| a.kind == crate::artifacts::ArtifactKind::Mermaid));
    assert!(items
        .iter()
        .any(|a| a.kind == crate::artifacts::ArtifactKind::Svg));
    assert!(items
        .iter()
        .any(|a| a.kind == crate::artifacts::ArtifactKind::Sdoc && a.title == "Ops Brief"));
    assert!(items
        .iter()
        .any(|a| a.file_path.as_deref() == Some(html_file.as_path())));
}

#[test]
fn artifacts_html_reader_renders_headings_lists_entities_and_tables() {
    let html = r#"
        <!doctype html>
        <html>
        <head><title>Metrics &amp; Status</title><style>body{color:red;}</style></head>
        <body>
          <script>alert('hidden')</script>
          <h1>Overview</h1>
          <p>Latency &lt; 10ms &amp; stable.</p>
          <ul><li>Fast</li><li>Safe</li></ul>
          <table>
            <tr><th>Metric</th><th>Value</th></tr>
            <tr><td>Throughput</td><td>350 tok/s</td></tr>
          </table>
        </body>
        </html>
    "#;
    let lines =
        crate::artifacts::render_html::render_html_reader(html, 80, TuiTheme::Brand.palette());
    let flat: String = lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        flat.contains("Metrics & Status"),
        "missing decoded title: {flat}"
    );
    assert!(flat.contains("Overview"), "missing h1: {flat}");
    assert!(
        flat.contains("Latency < 10ms & stable."),
        "missing decoded body: {flat}"
    );
    assert!(!flat.contains("alert("), "script must be stripped: {flat}");
    assert!(
        !flat.contains("color:red"),
        "style must be stripped: {flat}"
    );
    assert!(
        flat.contains('┌') && flat.contains("Throughput") && flat.contains("350 tok/s"),
        "missing unicode table: {flat}"
    );
}

#[test]
fn artifacts_mermaid_renders_flowchart_sequence_pie_and_cycles() {
    let pal = TuiTheme::Brand.palette();

    let flow =
        "flowchart TD\n  A[Client] -->|HTTP| B{Auth?}\n  B -->|Yes| C[(DB)]\n  B -->|No| A\n";
    let flow_lines = crate::artifacts::render_diagram::render_mermaid_ascii(flow, 80, pal);
    let flow_txt: String = flow_lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(flow_txt.contains("Client") && flow_txt.contains("Auth?") && flow_txt.contains("DB"));
    assert!(flow_txt.contains("HTTP") && flow_txt.contains("Yes"));
    let svg = crate::artifacts::render_diagram::mermaid_to_svg(flow);
    assert!(svg.starts_with("<svg") && svg.contains("Client") && svg.contains("Auth?"));

    let seq = "sequenceDiagram\n  participant U as User\n  participant S as Server\n  U->>S: GET /api\n  S-->>U: 200 OK\n";
    let seq_lines = crate::artifacts::render_diagram::render_mermaid_ascii(seq, 80, pal);
    let seq_txt: String = seq_lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(seq_txt.contains("User") && seq_txt.contains("Server") && seq_txt.contains("GET /api"));

    let pie = "pie title Storage\n  \"Logs\" : 30\n  \"Models\" : 70\n";
    let pie_lines = crate::artifacts::render_diagram::render_mermaid_ascii(pie, 80, pal);
    let pie_txt: String = pie_lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(pie_txt.contains("Storage") && pie_txt.contains("Models") && pie_txt.contains("70.0%"));
}

#[test]
fn artifacts_sdoc_reader_renders_blocks_and_tables() {
    let sdoc = "@doc title=\"Release Note\"\nauthor: Jeff\n@end\n\n@callout level=ok title=\"Gate\"\nAll checks passed.\n@end\n\n@table\nCrate | Status\nmodesty-tui | Ready\n@end\n";
    let lines =
        crate::artifacts::render_diagram::render_sdoc_reader(sdoc, 80, TuiTheme::Brand.palette());
    let flat: String = lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(flat.contains("Release Note"));
    assert!(flat.contains("[OK] Gate"));
    assert!(flat.contains("modesty-tui") && flat.contains('┌'));
}

#[test]
fn artifacts_pixel_png_decode_and_half_block_canvas() {
    use crate::artifacts::render_pixel::{decode_png_bytes, render_pixel_canvas, PixelCanvasView};

    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, 4, 4);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4u8 {
            for x in 0..4u8 {
                pixels.extend_from_slice(&[x * 60, y * 60, 200, 255]);
            }
        }
        writer.write_image_data(&pixels).unwrap();
    }

    let decoded = decode_png_bytes(&png_bytes, "test-png").expect("synthetic PNG must decode");
    assert_eq!(decoded.width, 4);
    assert_eq!(decoded.height, 4);

    let pal = TuiTheme::Brand.palette();
    let (lines, max_sx, max_sy) = render_pixel_canvas(
        &decoded,
        PixelCanvasView {
            view_cols: 20,
            view_rows: 10,
            zoom_pct: 0,
            scroll_x: 0,
            scroll_y: 0,
            pal,
            no_color: false,
        },
    );
    assert!(!lines.is_empty(), "half-block canvas must produce lines");
    assert_eq!(max_sx, 0);
    assert_eq!(max_sy, 0);
    let has_half_block = lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .any(|sp| sp.content.as_ref() == "▀");
    assert!(
        has_half_block,
        "color pixel canvas must use upper half-block glyphs"
    );

    let (_, z_sx, z_sy) = render_pixel_canvas(
        &decoded,
        PixelCanvasView {
            view_cols: 12,
            view_rows: 6,
            zoom_pct: 300,
            scroll_x: 2,
            scroll_y: 1,
            pal,
            no_color: false,
        },
    );
    assert!(z_sx > 0 || z_sy > 0, "300% zoom must enable panning");

    let (mono_lines, _, _) = render_pixel_canvas(
        &decoded,
        PixelCanvasView {
            view_cols: 20,
            view_rows: 10,
            zoom_pct: 0,
            scroll_x: 0,
            scroll_y: 0,
            pal,
            no_color: true,
        },
    );
    let has_half_in_mono = mono_lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .any(|sp| sp.content.as_ref() == "▀");
    assert!(
        !has_half_in_mono,
        "no_color mode must use ASCII luminance ramp"
    );
}

#[test]
fn artifacts_render_naturally_inline_in_conversation_stream() {
    use ratatui::backend::TestBackend;

    let mut s = AppState::default();
    s.apply_event(&StreamEvent::ContentDelta {
        text: concat!(
            "Here is a summary table:\n\n",
            "| Component | Status |\n",
            "|---|---|\n",
            "| TUI | Live |\n\n",
            "```html\n<h1>Dashboard</h1><p>All green.</p>\n```\n\n",
            "```mermaid\nflowchart LR\n  A[User] --> B[Modesty]\n```\n\n",
            "@doc title=\"Inline Brief\"\n@callout level=ok title=\"Ready\"\nRendered in chat.\n@end\n"
        )
        .into(),
    });
    let conv_lines = build_conversation_lines(&s);
    let conv_text: String = conv_lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|sp| sp.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");

    // Pipe table rendered as Unicode box table inline
    assert!(
        conv_text.contains('┌') && conv_text.contains("Component") && conv_text.contains("Live")
    );
    // HTML rendered inline without raw `<h1>` tags
    assert!(
        conv_text.contains("╭─ HTML")
            && conv_text.contains("Dashboard")
            && conv_text.contains("All green.")
    );
    assert!(
        !conv_text.contains("<h1>"),
        "raw HTML tags must not leak into inline view"
    );
    // Mermaid rendered inline as Unicode box diagram
    assert!(
        conv_text.contains("╭─ MMD")
            && conv_text.contains("User")
            && conv_text.contains("Modesty")
            && conv_text.contains("──▶")
    );
    // sdoc rendered inline as styled callout card
    assert!(conv_text.contains("╭─ SDOC") && conv_text.contains("[OK] Ready"));

    // Verify cached inline pixel image renders half-blocks directly inside chat transcript
    let svg_code = "<svg width=\"10\" height=\"10\"><rect width=\"10\" height=\"10\"/></svg>";
    let svg_id =
        crate::artifacts::artifact_stable_id(crate::artifacts::ArtifactKind::Svg, svg_code);
    s.insert_inline_pixel_status(
        svg_id,
        crate::artifacts::PixelStatus::Ready(crate::artifacts::DecodedImage {
            width: 4,
            height: 4,
            rgba: vec![255; 4 * 4 * 4],
            backend_label: "rsvg-convert".to_string(),
        }),
    );
    s.apply_event(&StreamEvent::ContentDelta {
        text: format!("\n```svg\n{svg_code}\n```"),
    });
    let with_px = build_conversation_lines(&s);
    let has_inline_half_block = with_px
        .iter()
        .flat_map(|l| l.spans.iter())
        .any(|sp| sp.content.as_ref() == "▀");
    assert!(
        has_inline_half_block,
        "inline SVG pixel render must emit half-block cells directly in conversation"
    );

    // Render full TUI across wide, narrow, and tiny terminal sizes without panicking.
    for (w, h) in [(120, 36), (70, 20), (30, 10), (10, 5)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| render(f, &mut s)).unwrap();
    }
}

#[test]
fn artifacts_load_from_disk_classifies_types() {
    let dir = tempfile::tempdir().unwrap();
    let html_p = dir.path().join("demo.html");
    let svg_p = dir.path().join("arch.svg");
    let mmd_p = dir.path().join("flow.mmd");
    std::fs::write(&html_p, "<title>Demo Page</title><p>Body</p>").unwrap();
    std::fs::write(&svg_p, "<svg><rect width=\"10\" height=\"10\"/></svg>").unwrap();
    std::fs::write(&mmd_p, "flowchart TD\n  A --> B\n").unwrap();

    let a_html = crate::artifacts::load_artifact_from_path(&html_p, None, None).unwrap();
    assert_eq!(a_html.kind, crate::artifacts::ArtifactKind::Html);
    assert_eq!(a_html.title, "Demo Page");

    let a_svg = crate::artifacts::load_artifact_from_path(&svg_p, None, None).unwrap();
    assert_eq!(a_svg.kind, crate::artifacts::ArtifactKind::Svg);

    let a_mmd = crate::artifacts::load_artifact_from_path(&mmd_p, None, None).unwrap();
    assert_eq!(a_mmd.kind, crate::artifacts::ArtifactKind::Mermaid);
}

#[tokio::test]
async fn artifacts_command_keybindings_and_svg_rasterization() {
    let dir = tempfile::tempdir().unwrap();
    let html_p = dir.path().join("sample.html");
    std::fs::write(
        &html_p,
        "<!doctype html><html><head><title>Sample</title></head><body><h1>Title</h1><p>Hello</p></body></html>",
    )
    .unwrap();
    let cfg = ModestyConfig {
        data_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(dir.path(), None).unwrap();
    let runtime = ModestyRuntime::init_with_passphrase(cfg, vault, None).unwrap();
    let (ev_tx, _ev_rx) = tokio::sync::mpsc::unbounded_channel();
    let (art_tx, _art_rx) = tokio::sync::mpsc::unbounded_channel();

    let mut state = AppState {
        artifact_tx: Some(art_tx),
        ..Default::default()
    };

    // `/view <path>` renders the file inline in the conversation stream (no modal required).
    let cmd = format!("/view {}", html_p.display());
    handle_command(&mut state, &cmd, &runtime, &ev_tx).await;
    assert!(
        state.modal.is_none(),
        "/view <path> should render inline without popping a modal"
    );
    assert_eq!(state.messages.len(), 1);
    assert_eq!(state.messages[0].attached_files.len(), 1);
    let inline_text: String = build_conversation_lines(&state)
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|sp| sp.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        inline_text.contains("╭─ HTML · Sample") && inline_text.contains("Title"),
        "expected inline HTML rendering in conversation, got:\n{inline_text}"
    );

    // `/artifacts <path>` opens the optional zoom/source modal when explicitly requested.
    let modal_cmd = format!("/artifacts {}", html_p.display());
    handle_command(&mut state, &modal_cmd, &runtime, &ev_tx).await;
    match &state.modal {
        Some(ActiveModal::Artifacts(art)) => {
            assert_eq!(art.all_items.len(), 1);
            assert_eq!(art.all_items[0].title, "Sample");
            assert_eq!(art.view_mode, crate::artifacts::ArtifactViewMode::Pixel);
        }
        _ => panic!("expected ActiveModal::Artifacts after /artifacts"),
    }

    // Switch modes: `2` -> Reader, `3` -> Source, `1` -> Pixel, `+` -> zoom 100%, `0` -> Fit, `z` -> exit fullscreen.
    handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE),
        &runtime,
        &ev_tx,
    )
    .await;
    if let Some(ActiveModal::Artifacts(art)) = &state.modal {
        assert_eq!(art.view_mode, crate::artifacts::ArtifactViewMode::Reader);
    } else {
        panic!("modal should remain open");
    }

    handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE),
        &runtime,
        &ev_tx,
    )
    .await;
    if let Some(ActiveModal::Artifacts(art)) = &state.modal {
        assert_eq!(art.view_mode, crate::artifacts::ArtifactViewMode::Source);
    } else {
        panic!("modal should remain open");
    }

    handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
        &runtime,
        &ev_tx,
    )
    .await;
    handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE),
        &runtime,
        &ev_tx,
    )
    .await;
    if let Some(ActiveModal::Artifacts(art)) = &state.modal {
        assert_eq!(art.view_mode, crate::artifacts::ArtifactViewMode::Pixel);
        assert_eq!(art.zoom_pct, 100);
    } else {
        panic!("modal should remain open");
    }

    handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE),
        &runtime,
        &ev_tx,
    )
    .await;
    handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        &runtime,
        &ev_tx,
    )
    .await;
    if let Some(ActiveModal::Artifacts(art)) = &state.modal {
        assert_eq!(art.zoom_pct, 0);
        assert!(art.fullscreen);
    } else {
        panic!("modal should remain open");
    }

    // `Esc` closes the Artifact Viewer cleanly.
    handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &runtime,
        &ev_tx,
    )
    .await;
    assert!(state.modal.is_none(), "Esc must close Artifact Viewer");

    // Verify Mermaid offline SVG -> rsvg-convert rasterization when rsvg-convert is installed.
    if std::process::Command::new("rsvg-convert")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let mmd_item = crate::artifacts::ArtifactItem {
            id: "test-mmd".to_string(),
            kind: crate::artifacts::ArtifactKind::Mermaid,
            title: "Flow".to_string(),
            subtitle: "2 lines".to_string(),
            content: "flowchart LR\n  A[Input] --> B[Output]\n".to_string(),
            file_path: None,
            language: Some("mermaid".to_string()),
            session_title: None,
        };
        let decoded = crate::artifacts::render_pixel::rasterize_artifact(mmd_item)
            .await
            .expect("mermaid rasterization with rsvg-convert must succeed");
        assert!(decoded.width >= 200 && decoded.height >= 100);
    }
}

#[test]
fn artifacts_sixel_and_kitty_encoders_emit_valid_sequences() {
    use crate::artifacts::term_gfx::{
        encode_kitty_png, encode_sixel, fit_image_cells, resample_crop_rgb, CellMetrics, PixelCrop,
    };

    let mut rgba = Vec::with_capacity(16 * 12 * 4);
    for y in 0..12u8 {
        for x in 0..16u8 {
            rgba.extend_from_slice(&[x * 16, y * 20, 180, 255]);
        }
    }
    let img = crate::artifacts::DecodedImage {
        width: 16,
        height: 12,
        rgba,
        backend_label: "test".to_string(),
    };
    let rgb = resample_crop_rgb(
        &img,
        PixelCrop {
            x: 0,
            y: 0,
            w: 16,
            h: 12,
        },
        16,
        12,
        (24, 24, 28),
    );
    assert_eq!(rgb.len(), 16 * 12 * 3);

    let sixel = encode_sixel(&rgb, 16, 12);
    let sixel_str = String::from_utf8(sixel).expect("sixel must be valid ASCII");
    assert!(sixel_str.starts_with("\x1bP0;1;0q\"1;1;16;12"));
    assert!(sixel_str.contains("#0;2;"));
    assert!(
        sixel_str.contains('-'),
        "12px tall image must span 2 sixel bands"
    );
    assert!(sixel_str.ends_with("\x1b\\"));

    let kitty = encode_kitty_png(&rgb, 16, 12, 8, 4);
    let kitty_str = String::from_utf8(kitty).expect("kitty payload must be valid ASCII");
    assert!(kitty_str.starts_with("\x1b_Ga=T,f=100,c=8,r=4,C=1,q=2,m="));
    assert!(kitty_str.ends_with("\x1b\\"));

    let (cols, rows, px_w, px_h) = fit_image_cells(
        1280,
        880,
        100,
        28,
        CellMetrics {
            cell_w: 10,
            cell_h: 20,
        },
    );
    assert!(cols <= 100 && rows <= 28);
    assert!(px_w <= 1000 && px_h <= 560);
    assert!(px_w >= 400 && px_h >= 250);
}

#[test]
fn artifacts_native_sixel_overlay_clips_and_yields_to_modals() {
    use crate::artifacts::term_gfx::{CellMetrics, GraphicsProtocol};
    use ratatui::backend::TestBackend;

    let svg_code = "<svg width=\"200\" height=\"100\"><rect width=\"200\" height=\"100\"/></svg>";
    let svg_id =
        crate::artifacts::artifact_stable_id(crate::artifacts::ArtifactKind::Svg, svg_code);

    let mut s = AppState {
        gfx_protocol: GraphicsProtocol::Sixel,
        cell_metrics: CellMetrics {
            cell_w: 10,
            cell_h: 20,
        },
        ..Default::default()
    };
    s.insert_inline_pixel_status(
        svg_id.clone(),
        crate::artifacts::PixelStatus::Ready(crate::artifacts::DecodedImage {
            width: 200,
            height: 100,
            rgba: vec![200; 200 * 100 * 4],
            backend_label: "rsvg-convert".to_string(),
        }),
    );
    s.apply_event(&StreamEvent::ContentDelta {
        text: format!("```svg\n{svg_code}\n```"),
    });

    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| render(f, &mut s)).unwrap();

    assert_eq!(
        s.frame_overlays.len(),
        1,
        "native Sixel mode must emit 1 inline overlay"
    );
    let ov = &s.frame_overlays[0];
    assert_eq!(ov.artifact_id, svg_id);
    let area = s.transcript_area.expect("transcript_area set");
    assert!(ov.rect.left() >= area.left() && ov.rect.right() <= area.right());
    assert!(ov.rect.top() >= area.top() && ov.rect.bottom() <= area.bottom());

    // Opening a modal suppresses inline conversation overlays so Sixel never bleeds over it.
    s.modal = Some(ActiveModal::ModelPicker {
        models: Vec::new(),
        selected: 0,
    });
    term.draw(|f| render(f, &mut s)).unwrap();
    assert!(
        s.frame_overlays.is_empty(),
        "modal open must suppress inline conversation overlays"
    );
}

#[test]
fn syntax_highlighting_colored_diffs_and_code_block_extraction() {
    let pal = TuiTheme::Brand.palette();
    let rust_spans =
        crate::syntax::highlight_code_line("pub fn run(x: usize) -> \"ok\" // hi", "rust", pal);
    assert!(rust_spans.len() >= 5, "rust highlighter must split tokens");
    assert!(rust_spans
        .iter()
        .any(|s| s.content == "pub" && s.style.fg == Some(pal.accent)));
    assert!(rust_spans
        .iter()
        .any(|s| s.content == "\"ok\"" && s.style.fg == Some(pal.ok)));
    assert!(rust_spans
        .iter()
        .any(|s| s.content.contains("// hi") && s.style.fg == Some(pal.dim)));

    let diff_add = crate::syntax::highlight_code_line("+added_line()", "diff", pal);
    assert_eq!(diff_add[0].style.fg, Some(pal.ok));
    let diff_del = crate::syntax::highlight_code_line("-removed_line()", "diff", pal);
    assert_eq!(diff_del[0].style.fg, Some(pal.err));
    let diff_hunk = crate::syntax::highlight_code_line("@@ -1,2 +1,3 @@", "diff", pal);
    assert_eq!(diff_hunk[0].style.fg, Some(pal.tir));

    let mut s = AppState::default();
    s.apply_event(&StreamEvent::ContentDelta {
        text: "```rust\nfn first() {}\n```\n```diff\n+second\n```".into(),
    });
    let blocks = crate::syntax::extract_code_blocks_from_state(&s);
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].0, "diff");
    assert_eq!(blocks[1].0, "rust");
}

#[test]
fn charts_math_and_inline_display_latex_render() {
    let pal = TuiTheme::Brand.palette();
    let chart_src = "title: Throughput\nBarbatos: 350\nCloud: 120\n";
    let chart_lines = crate::artifacts::render_diagram::render_chart_ascii(chart_src, 80, pal);
    let chart_txt: String = chart_lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        chart_txt.contains("Throughput")
            && chart_txt.contains("Barbatos")
            && chart_txt.contains('█')
    );
    let chart_svg = crate::artifacts::render_diagram::chart_to_svg(chart_src);
    assert!(chart_svg.starts_with("<svg") && chart_svg.contains("Throughput"));

    let pretty = crate::artifacts::render_diagram::latex_to_unicode(
        r"\sum_{i=1}^{n} \alpha_i x^2 \approx \infty",
    );
    assert!(
        pretty.contains('∑')
            && pretty.contains('α')
            && pretty.contains('≈')
            && pretty.contains('∞')
    );
    let math_svg = crate::artifacts::render_diagram::math_to_svg(r"\frac{a}{b} = \pi");
    assert!(math_svg.starts_with("<svg") && math_svg.contains('π'));

    let mut s = AppState::default();
    s.apply_event(&StreamEvent::ContentDelta {
        text: "Equation:\n$$E = mc^2$$\n```chart\nA: 10\nB: 25\n```".into(),
    });
    let conv: String = build_conversation_lines(&s)
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|sp| sp.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(conv.contains("╭─ MATH") && conv.contains("E = mc²"));
    assert!(conv.contains("╭─ CHART") && conv.contains('█'));
}

#[test]
fn clipboard_local_image_attachment_and_vision_strip_render() {
    use ratatui::backend::TestBackend;

    let dir = tempfile::tempdir().unwrap();
    let png_path = dir.path().join("shot.png");
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, 6, 4);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[180u8; 6 * 4 * 4]).unwrap();
    }
    std::fs::write(&png_path, &png_bytes).unwrap();

    assert_eq!(
        crate::clipboard_img::detect_dropped_image_path(&format!("file://{}", png_path.display())),
        Some(png_path.clone())
    );
    let att = crate::clipboard_img::load_image_attachment_from_path(&png_path)
        .expect("local PNG must load as vision attachment");
    assert!(att.data_url.starts_with("data:image/png;base64,"));
    assert_eq!(att.decoded.width, 6);

    let mut s = AppState::default();
    s.pending_images.push(att);
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| render(f, &mut s)).unwrap();
    let buf = term.backend().buffer();
    let all_txt: String = (0..24)
        .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_txt.contains("Vision:") && all_txt.contains("shot.png"));
}

#[test]
fn split_pane_renders_preview_diff_and_live_log_and_switches_tabs_on_click() {
    use crate::artifacts::term_gfx::{CellMetrics, GraphicsProtocol};
    use crate::render::split_pane::SplitTab;
    use ratatui::backend::TestBackend;

    let svg_code = "<svg width=\"100\" height=\"60\"><rect width=\"100\" height=\"60\"/></svg>";
    let svg_id =
        crate::artifacts::artifact_stable_id(crate::artifacts::ArtifactKind::Svg, svg_code);

    let mut s = AppState {
        gfx_protocol: GraphicsProtocol::Sixel,
        cell_metrics: CellMetrics {
            cell_w: 10,
            cell_h: 20,
        },
        ..Default::default()
    };
    s.split_pane.visible = true;
    s.insert_inline_pixel_status(
        svg_id.clone(),
        crate::artifacts::PixelStatus::Ready(crate::artifacts::DecodedImage {
            width: 100,
            height: 60,
            rgba: vec![220; 100 * 60 * 4],
            backend_label: "rsvg-convert".to_string(),
        }),
    );
    s.apply_event(&StreamEvent::ContentDelta {
        text: format!("```svg\n{svg_code}\n```\n```diff\n+new line\n-old line\n```"),
    });

    let mut term = Terminal::new(TestBackend::new(130, 32)).unwrap();
    term.draw(|f| render(f, &mut s)).unwrap();
    assert!(s.split_pane.area.is_some());
    assert!(s.frame_overlays.iter().any(|o| o.artifact_id == svg_id));
    assert_eq!(s.split_pane.tab_rects.len(), 3);

    // Click the Diff tab rect and verify tab switches to SplitTab::Diff
    let diff_rect = s
        .split_pane
        .tab_rects
        .iter()
        .find(|(_, t)| *t == SplitTab::Diff)
        .expect("Diff tab rect present")
        .0;
    handle_mouse(
        &mut s,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: diff_rect.x,
            row: diff_rect.y,
            modifiers: KeyModifiers::NONE,
        },
    );
    handle_mouse(
        &mut s,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
            column: diff_rect.x,
            row: diff_rect.y,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(s.split_pane.tab, SplitTab::Diff);
    term.draw(|f| render(f, &mut s)).unwrap();

    s.split_pane.tab = SplitTab::LiveLog;
    term.draw(|f| render(f, &mut s)).unwrap();
}

#[test]
fn command_palette_theme_picker_at_file_search_and_mouse_hits_work() {
    use ratatui::backend::TestBackend;

    // 1. Fuzzy score & @file matching
    assert!(crate::palette_search::fuzzy_score("tui", "crates/modesty-tui/src/lib.rs").is_some());
    assert!(crate::palette_search::fuzzy_score("zzz", "crates/modesty-tui/src/lib.rs").is_none());
    assert_eq!(
        crate::palette_search::active_at_mention("look at @src/lib", 16),
        Some((8, "src/lib".to_string()))
    );
    assert_eq!(
        crate::palette_search::active_at_mention("email user@example.com", 22),
        None
    );

    // 2. Command Palette + Live Theme Picker render cleanly
    let mut s = AppState::default();
    let pm = crate::palette_search::PaletteModalState::build(&s, Vec::new(), Vec::new());
    s.modal = Some(ActiveModal::CommandPalette(Box::new(pm)));
    let mut term = Terminal::new(TestBackend::new(110, 30)).unwrap();
    term.draw(|f| render(f, &mut s)).unwrap();

    s.modal = Some(ActiveModal::ThemePicker {
        selected: 2,
        prev_theme: TuiTheme::Brand,
    });
    term.draw(|f| render(f, &mut s)).unwrap();
    s.modal = None;

    // 3. Search highlighting, clickable hits, and OSC 8 URLs
    s.apply_event(&StreamEvent::ContentDelta {
        text: "Check https://example.com/docs and needle match\n```html\n<p>Body</p>\n```".into(),
    });
    s.search.open(Some("needle"));
    term.draw(|f| render(f, &mut s)).unwrap();
    assert!(!s.search.match_rows.is_empty(), "search must find needle");
    assert!(
        s.frame_links
            .iter()
            .any(|l| l.url == "https://example.com/docs"),
        "visible URL must emit OSC 8 hyperlink overlay"
    );

    // Click the inline HTML artifact header to toggle its mode in place
    let art_hit = s
        .frame_hits
        .iter()
        .find(|(_, a)| {
            matches!(
                a,
                crate::artifacts::inline::LineHitAction::ToggleArtifactMode(_, _)
            )
        })
        .expect("inline artifact header must be clickable")
        .0;
    handle_mouse(
        &mut s,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: art_hit.x + 2,
            row: art_hit.y,
            modifiers: KeyModifiers::NONE,
        },
    );
    handle_mouse(
        &mut s,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
            column: art_hit.x + 2,
            row: art_hit.y,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert!(
        !s.inline_mode_overrides.is_empty(),
        "clicking inline artifact header must toggle its view mode"
    );
}

#[test]
fn slash_menu_uses_the_width_and_scrolls_to_the_selection() {
    let mut t = Terminal::new(ratatui::backend::TestBackend::new(120, 34)).unwrap();
    let mut s = AppState::default();
    s.set_input("/".to_string());
    t.draw(|f| render(f, &mut s)).unwrap();
    let text = buffer_text(&t);
    assert!(text.contains("Set thinking level (off|low|medium|high|max)"));
    assert!(text.contains(&format!("1 of {}", SLASH_COMMANDS.len())));
    assert!(!text.contains("/quit"));
    s.slash_selected = Some(SLASH_COMMANDS.len() - 1);
    t.draw(|f| render(f, &mut s)).unwrap();
    assert!(buffer_text(&t).contains("› /quit"));
    for (w, h) in [(40, 12), (12, 5), (1, 1)] {
        let mut t = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        for draft in ["/", "?"] {
            s.set_input(draft.to_string());
            t.draw(|f| render(f, &mut s)).unwrap();
        }
    }
}

#[test]
fn question_mark_shows_shortcuts_only_while_it_is_the_whole_draft() {
    let mut t = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    let mut s = AppState::default();
    s.set_input("?".to_string());
    t.draw(|f| render(f, &mut s)).unwrap();
    assert!(buffer_text(&t).contains("Search this conversation"));
    s.set_input("? why".to_string());
    t.draw(|f| render(f, &mut s)).unwrap();
    assert!(!buffer_text(&t).contains("Search this conversation"));
}

#[test]
fn idle_header_hides_unmeasured_stats() {
    let mut t = Terminal::new(ratatui::backend::TestBackend::new(120, 34)).unwrap();
    let mut s = AppState {
        theme: TuiTheme::AfterDark,
        ..Default::default()
    };
    t.draw(|f| render(f, &mut s)).unwrap();
    assert!(!buffer_text(&t).contains("TTFT"));
    s.last_tok_s = 42.0;
    t.draw(|f| render(f, &mut s)).unwrap();
    assert!(buffer_text(&t).contains("42.0 tok/s"));
}

#[tokio::test]
async fn a_refused_steering_message_stays_in_the_fleet_input() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(dir.path(), None).unwrap();
    let runtime = ModestyRuntime::init_with_passphrase(cfg, vault, None).unwrap();
    // Nothing is stored under this id, so the runtime refuses the message.
    let info: SubagentInfo = serde_json::from_value(serde_json::json!({
        "id": "sub-elsewhere", "role": "coder", "persona": "coder", "read_only": true,
        "status": "running", "elapsed_ms": 1, "tir_hops": 0, "prompt_preview": "", "summary": "",
    }))
    .unwrap();
    let mut state = AppState {
        modal: Some(ActiveModal::Subagents {
            items: vec![info],
            selected: 0,
            scope_all: false,
            detail: None,
            tab: 0,
            scroll: 0,
            input_mode: SubagentModalInput::Steer { interrupt: true },
            input_buf: "focus on tests".into(),
        }),
        ..Default::default()
    };
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    handle_key(&mut state, enter, &runtime, &tx).await;

    let Some(ActiveModal::Subagents {
        input_mode,
        input_buf,
        ..
    }) = &state.modal
    else {
        panic!("the fleet panel must stay open");
    };
    assert_eq!(input_buf, "focus on tests");
    assert!(matches!(
        input_mode,
        SubagentModalInput::Steer { interrupt: true }
    ));
}

#[tokio::test]
async fn enter_runs_a_highlighted_command_only_after_arrow_navigation() {
    let tmp = std::env::temp_dir().join(format!("modesty-tui-test-slash-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let runtime = ModestyRuntime::init_with_passphrase(cfg, vault, None).unwrap();
    let (ev_tx, _ev_rx) = tokio::sync::mpsc::unbounded_channel();

    let mut state = AppState::default();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

    // A partial name must not run its nearest match: `/aut` would enable auto-approval.
    for c in "/aut".chars() {
        handle_key(&mut state, key(KeyCode::Char(c)), &runtime, &ev_tx).await;
    }
    handle_key(&mut state, key(KeyCode::Enter), &runtime, &ev_tx).await;
    assert!(!state.auto_approve);
    assert!(state
        .messages
        .last()
        .unwrap()
        .text
        .contains("Unknown command"));

    // Typing after navigating drops the selection, so Tab completes the new prefix.
    handle_key(&mut state, key(KeyCode::Char('/')), &runtime, &ev_tx).await;
    handle_key(&mut state, key(KeyCode::Down), &runtime, &ev_tx).await;
    assert_eq!(state.slash_selected, Some(1));
    handle_key(&mut state, key(KeyCode::Char('q')), &runtime, &ev_tx).await;
    assert_eq!(state.slash_selected, None);
    handle_key(&mut state, key(KeyCode::Tab), &runtime, &ev_tx).await;
    assert_eq!(state.input, "/quit");
    state.clear_input();

    // Up from the first row wraps to the last command, and Enter runs it.
    handle_key(&mut state, key(KeyCode::Char('/')), &runtime, &ev_tx).await;
    handle_key(&mut state, key(KeyCode::Up), &runtime, &ev_tx).await;
    handle_key(&mut state, key(KeyCode::Enter), &runtime, &ev_tx).await;
    assert!(state.should_quit);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn kinetic_smooth_scroll_converges_and_respects_reduced_motion() {
    let mut s = AppState {
        max_scroll: 100,
        motion_enabled: true,
        ..Default::default()
    };
    s.scroll_by_smooth(24);
    assert!(s.scroll > 0 && s.scroll < 24, "immediate frame-0 kick");
    assert_eq!(s.scroll_target, Some(24));
    assert!(s.needs_fast_tick());
    for _ in 0..40 {
        s.advance_animation();
    }
    assert_eq!(s.scroll, 24);
    assert_eq!(s.scroll_target, None);

    // Reduced motion snaps instantaneously
    s.motion_enabled = false;
    s.scroll_to_smooth(0);
    assert_eq!(s.scroll, 0);
    assert_eq!(s.scroll_target, None);
}

#[test]
fn scrollbar_renders_on_overflow_and_scrubs_on_mouse_drag() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::backend::TestBackend;

    let mut s = AppState {
        theme: TuiTheme::AfterDark,
        motion_enabled: false,
        ..Default::default()
    };
    let long_body = (1..=60)
        .map(|i| format!("Transcript row #{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    s.apply_event(&StreamEvent::ContentDelta { text: long_body });

    let mut term = Terminal::new(TestBackend::new(90, 20)).unwrap();
    term.draw(|f| render(f, &mut s)).unwrap();
    let track = s
        .scrollbar_area
        .expect("scrollbar should appear when transcript overflows viewport");
    assert!(s.max_scroll > 10);

    // Click near top of scrollbar track -> jumps toward oldest messages
    handle_mouse(
        &mut s,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: track.x,
            row: track.top(),
            modifiers: KeyModifiers::NONE,
        },
    );
    assert!(s.scrollbar_dragging);
    assert_eq!(s.scroll, s.max_scroll);

    // Drag to bottom of track -> scrubs back to live edge (scroll = 0)
    handle_mouse(
        &mut s,
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: track.x,
            row: track.bottom().saturating_sub(1),
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(s.scroll, 0);
    handle_mouse(
        &mut s,
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: track.x,
            row: track.bottom().saturating_sub(1),
            modifiers: KeyModifiers::NONE,
        },
    );
    assert!(!s.scrollbar_dragging);
}

#[test]
fn glass_modal_backdrop_and_shadow_preserve_glyphs_and_contrast() {
    use ratatui::backend::TestBackend;

    // Verify all themes maintain WCAG AA contrast for text on elevated modal surface
    for &theme in crate::palette_search::ALL_TUI_THEMES {
        let p = theme.palette();
        assert!(
            wcag_contrast_ratio(p.text, p.surface_hi) >= 4.5,
            "theme {:?} text on surface_hi must meet WCAG AA",
            theme
        );
    }

    let mut s = AppState {
        theme: TuiTheme::AfterDark,
        modal_opened_at: Some(Instant::now()),
        ..Default::default()
    };
    s.push_user("background transcript text");
    let pm = crate::palette_search::PaletteModalState::build(&s, Vec::new(), Vec::new());
    s.modal = Some(ActiveModal::CommandPalette(Box::new(pm)));
    let mut term = Terminal::new(TestBackend::new(100, 34)).unwrap();
    term.draw(|f| render(f, &mut s)).unwrap();
    let txt = buffer_text(&term);
    assert!(txt.contains("Commands") && txt.contains("╭") && txt.contains("╯"));
    // Background header & transcript outside modal stay intact while dimmed by backdrop scrim
    assert!(txt.contains("modesty") && txt.contains("background transcript text"));
    let buf = term.backend().buffer();
    assert_ne!(
        buf[(2, 0)].fg,
        s.palette().text,
        "backdrop scrim should softly dim header text behind floating modal"
    );
}

#[test]
fn rich_markdown_supports_italic_strike_links_checkboxes_and_code_cards() {
    use ratatui::style::Modifier;

    let mut s = AppState {
        theme: TuiTheme::AfterDark,
        motion_enabled: false,
        ..Default::default()
    };
    s.apply_event(&StreamEvent::ContentDelta {
        text: "See *italic*, ~~old~~, [Modesty](https://example.com/m)\n- [x] Ship glass\n- [ ] Nap\n1. First step\n---\n```rust\nlet x = 42;\n```"
            .into(),
    });
    let lines = build_conversation_lines(&s);
    let plain: String = lines
        .iter()
        .map(|l| l.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(plain.contains("italic") && plain.contains("old"));
    assert!(plain.contains("Modesty (https://example.com/m)"));
    assert!(plain.contains("- [x] Ship glass") && plain.contains("- [ ] Nap"));
    assert!(plain.contains("1. First step"));
    assert!(plain.contains("◇"), "ornamental horizontal rule");
    assert!(plain.contains("┌─ rust") && plain.contains("1 line"));

    // Verify italic & crossed-out & underlined modifiers are applied
    assert!(lines[0]
        .spans
        .iter()
        .any(|sp| sp.content == "italic" && sp.style.add_modifier.contains(Modifier::ITALIC)));
    assert!(lines[0]
        .spans
        .iter()
        .any(|sp| sp.content == "old" && sp.style.add_modifier.contains(Modifier::CROSSED_OUT)));
    assert!(lines[0]
        .spans
        .iter()
        .any(|sp| sp.content == "Modesty" && sp.style.add_modifier.contains(Modifier::UNDERLINED)));
}

#[test]
fn word_navigation_and_modal_mouse_wheel_work() {
    use crossterm::event::MouseEventKind;

    let mut s = AppState::default();
    s.set_input("alpha beta gamma".into());
    assert_eq!(s.cursor, 16);
    s.move_word_left();
    assert_eq!(s.cursor, 11);
    s.move_word_left();
    assert_eq!(s.cursor, 6);
    s.move_word_right();
    assert_eq!(s.cursor, 11);

    // Theme picker live-previews on mouse wheel scroll
    let mut modal = ActiveModal::ThemePicker {
        selected: 0,
        prev_theme: TuiTheme::Brand,
    };
    let mut active = TuiTheme::Brand;
    handle_modal_mouse_wheel(&mut modal, MouseEventKind::ScrollDown, &mut active);
    assert_eq!(active, crate::palette_search::ALL_TUI_THEMES[1]);
    handle_modal_mouse_wheel(&mut modal, MouseEventKind::ScrollUp, &mut active);
    assert_eq!(active, crate::palette_search::ALL_TUI_THEMES[0]);
}

#[test]
fn after_dark_reactive_hairline_animates_keystroke_ripple() {
    use ratatui::backend::TestBackend;

    let mut s = AppState {
        theme: TuiTheme::AfterDark,
        motion_enabled: true,
        ..Default::default()
    };
    s.insert_char('a');
    let mut term = Terminal::new(TestBackend::new(60, 1)).unwrap();
    term.draw(|f| crate::render::sidebar::render_reactive_hairline(f, f.area(), &s))
        .unwrap();
    let colors: std::collections::HashSet<Color> = term
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|c| c.symbol() == "─")
        .map(|c| c.fg)
        .collect();
    assert!(
        colors.len() > 2,
        "AfterDark hairline must render smooth true-color light gradient, got {colors:?}"
    );
}

fn row_texts(line: &Line<'_>, width: usize) -> Vec<String> {
    crate::wrap::hanging_row_texts(line, width)
}

#[test]
fn transcript_wrap_keeps_a_hanging_indent_under_the_text() {
    // Reply prose continues under the reply text, not at the pane edge.
    let prose = Line::from(vec![
        ratatui::text::Span::raw("✦ "),
        ratatui::text::Span::raw("alpha beta gamma delta epsilon"),
    ]);
    assert_eq!(
        row_texts(&prose, 14),
        vec!["✦ alpha beta", "  gamma delta", "  epsilon"]
    );

    // A list item continues under the item text, past the bullet and number.
    let bullet = Line::from("  - one two three four five");
    assert_eq!(
        row_texts(&bullet, 14),
        vec!["  - one two", "    three four", "    five"]
    );
    let numbered = Line::from("  12. one two three four");
    assert_eq!(
        row_texts(&numbered, 15),
        vec!["  12. one two", "      three", "      four"]
    );

    // A code row keeps its rail and its own indentation on every row.
    let code = Line::from("  │     let total = first + second;");
    assert_eq!(
        row_texts(&code, 22),
        vec!["  │     let total =", "  │     first +", "  │     second;"]
    );

    // A user message has its bar on the first row only.
    let user = Line::from("▎ one two three four");
    assert_eq!(row_texts(&user, 11), vec!["▎ one two", "  three", "  four"]);
}

#[test]
fn transcript_wrap_leaves_fitting_lines_alone_and_keeps_styles() {
    let line = Line::from(vec![
        ratatui::text::Span::styled("- ", ratatui::style::Style::default().fg(Color::Red)),
        ratatui::text::Span::styled(
            "bold words here",
            ratatui::style::Style::default().fg(Color::Green),
        ),
    ]);
    // Fits: one row, same spans.
    let same = crate::wrap::hanging_rows(&line, 40);
    assert_eq!(same.len(), 1);
    assert_eq!(same[0].spans.len(), 2);
    assert_eq!(crate::wrap::hanging_row_count(&line, 40), 1);

    // Wrapped: every row fits, and body text keeps its color.
    let rows = crate::wrap::hanging_rows(&line, 12);
    assert_eq!(rows.len(), crate::wrap::hanging_row_count(&line, 12));
    for row in &rows {
        let w: usize = row.spans.iter().map(|s| display_width(&s.content)).sum();
        assert!(w <= 12, "row wider than the pane: {row:?}");
    }
    let last = rows.last().unwrap();
    assert_eq!(last.spans.last().unwrap().style.fg, Some(Color::Green));

    // A word longer than the pane breaks inside the word and loses nothing.
    let long = Line::from("  - abcdefghijklmnopqrstuvwxyz");
    let joined: String = row_texts(&long, 10)
        .iter()
        .map(|r| r.trim().trim_start_matches("- ").to_string())
        .collect();
    assert_eq!(joined, "abcdefghijklmnopqrstuvwxyz");

    // A lead-in wider than half the pane wraps flat instead of squeezing text.
    let deep = Line::from("            - one two three");
    assert!(row_texts(&deep, 16).iter().all(|r| display_width(r) <= 16));
}

#[test]
fn markdown_table_wraps_long_cells_and_renders_inline_code() {
    let rows = vec![
        (true, vec!["Color".to_string(), "Notes".to_string()]),
        (
            false,
            vec![
                "`#1C1C1E`".to_string(),
                "background, with a much longer note than the others".to_string(),
            ],
        ),
    ];
    let mut out: Vec<Line<'static>> = Vec::new();
    crate::artifacts::render_html::render_markdown_table(
        &rows,
        40,
        AppState::default().palette(),
        &mut out,
    );
    let text: Vec<String> = out.iter().map(|l| l.to_string()).collect();
    let flat = text.join("\n");
    assert!(!flat.contains('`'), "backticks must not show: {flat}");
    assert!(!flat.contains('…'), "cells wrap, they are not cut: {flat}");
    assert!(flat.contains("#1C1C1E") && flat.contains("others"));
    for row in &text {
        assert!(display_width(row) <= 40, "row too wide: {row}");
    }
    // Every row of the box has the same width.
    let w0 = display_width(&text[0]);
    assert!(text.iter().all(|r| display_width(r) == w0), "{flat}");
}

#[test]
fn stream_error_shows_the_provider_message_without_json() {
    let raw = r#"local-openai returned HTTP 503: {"error": {"message": "glimmer upstream unavailable: [Errno 111] Connection refused", "type": "upstream_error"}}"#;
    let shown = crate::state::readable_stream_error(raw);
    assert!(shown.starts_with(
        "local-openai answered HTTP 503: glimmer upstream unavailable: [Errno 111] Connection refused"
    ));
    assert!(shown.contains("not answering"));
    assert!(!shown.contains('{'));

    // No hint for a client error, and other shapes pass through unchanged.
    let bad = r#"local-openai returned HTTP 400: {"error": {"message": "bad request"}}"#;
    assert_eq!(
        crate::state::readable_stream_error(bad),
        "local-openai answered HTTP 400: bad request"
    );
    for plain in [
        "local-openai returned HTTP 500: upstream exploded",
        "local-openai returned HTTP 500",
        "local-openai request failed: connection reset",
    ] {
        assert_eq!(crate::state::readable_stream_error(plain), plain);
    }
}

#[test]
fn palette_ranks_literal_name_matches_first() {
    let mut pm = crate::palette_search::PaletteModalState::build(
        &AppState::default(),
        Vec::new(),
        Vec::new(),
    );
    let top = |pm: &crate::palette_search::PaletteModalState, n: usize| -> Vec<String> {
        pm.filtered_indices()
            .into_iter()
            .take(n)
            .map(|i| pm.entries[i].title.clone())
            .collect()
    };

    // The start of a command name wins over letters scattered in a description.
    pm.query = "cop".into();
    let got = top(&pm, 3);
    assert_eq!(got, vec!["/copy", "/copy-code", "/copy-answer"], "{got:?}");

    // A leading slash in the query is fine.
    pm.query = "/mod".into();
    assert_eq!(top(&pm, 1), vec!["/model"]);

    // The kind lists its entries, and a description word still finds a command.
    pm.query = "the".into();
    assert!(top(&pm, 20).iter().any(|t| t == "Theme: brand"));
    pm.query = "checkpoint".into();
    assert_eq!(top(&pm, 1), vec!["/undo"]);

    // Scattered letters still match when nothing literal does.
    pm.query = "cpycd".into();
    assert_eq!(top(&pm, 1), vec!["/copy-code"]);
}

#[test]
fn session_age_reads_in_the_shortest_unit() {
    use chrono::TimeZone;
    let now = chrono::Utc
        .with_ymd_and_hms(2026, 12, 24, 12, 0, 0)
        .unwrap();
    let age = |s: &str| crate::render::modals::relative_age(s, now);
    assert_eq!(age("2026-12-24T11:59:30+00:00"), "now");
    assert_eq!(age("2026-12-24T11:15:00+00:00"), "45m ago");
    assert_eq!(age("2026-12-24T07:00:00-02:00"), "3h ago");
    assert_eq!(age("2026-12-21T10:45:54.992534625+00:00"), "3d ago");
    assert_eq!(age("2026-09-01T00:00:00+00:00"), "2026-09-01");
    // A clock that runs behind never shows a negative age.
    assert_eq!(age("2026-12-24T12:05:00+00:00"), "now");
    assert_eq!(age("not a date"), "");
}

#[test]
fn long_note_opens_at_its_first_line() {
    use ratatui::backend::TestBackend;

    let mut s = AppState::default();
    s.push_user("earlier question");
    let note: Vec<String> = (0..40).map(|i| format!("help row {i:02}")).collect();
    s.push_system(note.join("\n"));
    s.show_last_note_from_top = true;

    let mut term = Terminal::new(TestBackend::new(50, 9)).unwrap();
    term.draw(|f| crate::render::conversation::render_conversation(f, f.area(), &mut s))
        .unwrap();
    term.draw(|f| crate::render::conversation::render_conversation(f, f.area(), &mut s))
        .unwrap();
    let screen: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(screen.contains("help row 00"), "note must open at its top");
    assert!(!screen.contains("help row 39"));
    assert!(!screen.contains("earlier question"));
    assert!(!s.show_last_note_from_top, "the request is used once");

    // A note that fits the pane leaves the view at the latest line.
    let mut short = AppState::default();
    short.push_user("earlier question");
    short.push_system("one line");
    short.show_last_note_from_top = true;
    term.draw(|f| crate::render::conversation::render_conversation(f, f.area(), &mut short))
        .unwrap();
    assert_eq!(short.scroll, 0);
}

#[test]
fn wide_characters_next_to_html_tags_and_mermaid_keywords_do_not_panic() {
    // Both checks used to cut the text at a fixed byte, inside a character.
    use crate::artifacts::{render_diagram::render_mermaid_ascii, render_html::render_html_reader};
    let pal = TuiTheme::Brand.palette();
    let text =
        |lines: Vec<Line<'static>>| -> String { lines.iter().map(|l| l.to_string()).collect() };
    let html = text(render_html_reader("<p>·· 漢字</p><b>é</b>", 60, pal));
    assert!(html.contains("·· 漢字"), "{html:?}");
    let flow = text(render_mermaid_ascii(
        "flowchart TD\n漢字漢字 --> B",
        60,
        pal,
    ));
    assert!(flow.contains("漢字漢字"), "{flow:?}");
}

#[test]
fn a_delete_question_lists_the_folders_and_keeps_its_keys_in_sight() {
    use modesty_effects::{DeleteCard, DeleteItem};
    use ratatui::backend::TestBackend;

    let items: Vec<DeleteItem> = (1..=12)
        .map(|n| DeleteItem {
            name: format!("~/project-{n}/target"),
            detail: "3.0 GB".into(),
        })
        .collect();
    let list: String = items
        .iter()
        .map(|i| format!("\n- {} ({})", i.name, i.detail))
        .collect();
    let question = PendingApproval {
        id: "ap-1".into(),
        created_at: "2026-12-28T00:00:00Z".into(),
        session_id: "sess-1".into(),
        request: EffectRequest::ExecCommand {
            command: "rm -rf ~/project-*/target".into(),
            cwd: None,
            timeout_secs: None,
        },
        summary: format!("Delete 12 folders, 36 GB?{list}\n\nCommand: rm -rf ~/project-*/target"),
        risk: RiskTier::High,
        tool_call_id: None,
        tool_name: None,
        delete: Some(DeleteCard {
            title: "Delete 12 folders, 36 GB?".into(),
            items,
        }),
    };
    let screen = |height: u16| {
        let mut state = AppState::default();
        state.enqueue_pending(question.clone());
        // Asked twice, it is still one question.
        state.enqueue_pending(question.clone());
        assert_eq!(state.pending_queue.len(), 1);
        state.pending_opened_at = None;
        let mut term = Terminal::new(TestBackend::new(100, height)).unwrap();
        term.draw(|f| render(f, &mut state)).unwrap();
        term.backend().to_string()
    };
    let tall = screen(40);
    for text in [
        "Delete 12 folders, 36 GB?",
        "- ~/project-12/target (3.0 GB)",
        "Command: rm -rf",
        "[y] Delete   [n/Esc] Keep",
    ] {
        assert!(tall.contains(text), "{text} is missing:\n{tall}");
    }
    assert!(!tall.contains("Auto]") && !tall.contains("[a"), "{tall}");
    let small = screen(14);
    assert!(small.contains("[y] Delete   [n/Esc] Keep"), "{small}");
}
