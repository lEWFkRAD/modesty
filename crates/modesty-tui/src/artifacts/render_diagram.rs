//! Pure-Rust renderers for Mermaid diagrams (Unicode box-drawing + SVG generation),
//! ASCII/box diagrams, SVG outlines, and Structured Documents (`.sdoc`).

use crate::artifacts::render_html::{pad_or_clip, render_unicode_table};
use crate::{display_width, lerp_rgb, sanitize_single_line, sanitize_terminal_text, Palette};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------
// Mermaid Parser & Unicode Renderer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlowDir {
    TopDown,
    LeftRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeShape {
    Rect,
    Rounded,
    Diamond,
    Stadium,
    Database,
    Circle,
}

#[derive(Debug, Clone)]
struct FlowNode {
    id: String,
    label: String,
    shape: NodeShape,
}

#[derive(Debug, Clone)]
struct FlowEdge {
    from: String,
    to: String,
    label: Option<String>,
    dashed: bool,
    thick: bool,
}

#[derive(Debug, Clone)]
struct FlowGraph {
    dir: FlowDir,
    nodes: Vec<FlowNode>,
    edges: Vec<FlowEdge>,
    subgraphs: Vec<(String, Vec<String>)>,
}

#[derive(Debug, Clone)]
struct SeqEvent {
    from: String,
    to: String,
    label: String,
    dashed: bool,
}

#[derive(Debug, Clone)]
struct SequenceDiagram {
    participants: Vec<(String, String)>, // (id, display)
    events: Vec<SeqEvent>,
    notes: Vec<(usize, String)>, // (event_idx, text)
}

#[derive(Debug, Clone)]
struct PieChart {
    title: String,
    slices: Vec<(String, f64)>,
}

/// Render a Mermaid diagram directly into styled Unicode box-drawing lines.
pub(crate) fn render_mermaid_ascii(
    code: &str,
    max_width: usize,
    pal: Palette,
) -> Vec<Line<'static>> {
    let clean = sanitize_terminal_text(code);
    let first_non_empty = clean
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("%%"))
        .unwrap_or("");
    let header_low = first_non_empty.to_ascii_lowercase();

    if header_low.starts_with("sequencediagram") {
        let seq = parse_sequence(&clean);
        if !seq.participants.is_empty() {
            return draw_sequence(&seq, pal);
        }
    } else if header_low.starts_with("pie") {
        let pie = parse_pie(&clean);
        if !pie.slices.is_empty() {
            return draw_pie(&pie, max_width, pal);
        }
    } else if header_low.starts_with("flowchart")
        || header_low.starts_with("graph")
        || header_low.starts_with("statediagram")
    {
        let graph = parse_flowchart(&clean);
        if !graph.nodes.is_empty() {
            return draw_flowchart(&graph, pal);
        }
    }

    // Fallback: try flowchart parser on unlabeled arrow graphs, otherwise colored source
    let fallback_graph = parse_flowchart(&clean);
    if !fallback_graph.edges.is_empty() {
        return draw_flowchart(&fallback_graph, pal);
    }

    render_ascii_diagram(&clean, pal)
}

/// Generate a self-contained dark-themed SVG for Mermaid diagrams so Pixel mode can
/// rasterize crisp vector diagrams offline via `rsvg-convert`.
pub(crate) fn mermaid_to_svg(code: &str) -> String {
    let clean = sanitize_terminal_text(code);
    let first_non_empty = clean
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("%%"))
        .unwrap_or("");
    let header_low = first_non_empty.to_ascii_lowercase();

    if header_low.starts_with("sequencediagram") {
        let seq = parse_sequence(&clean);
        if !seq.participants.is_empty() {
            return sequence_to_svg(&seq);
        }
    } else if header_low.starts_with("pie") {
        let pie = parse_pie(&clean);
        if !pie.slices.is_empty() {
            return pie_to_svg(&pie);
        }
    }

    let graph = parse_flowchart(&clean);
    if !graph.nodes.is_empty() {
        return flowchart_to_svg(&graph);
    }

    // Generic monospace SVG fallback for any unsupported diagram syntax
    let lines: Vec<&str> = clean.lines().take(60).collect();
    let max_cols = lines.iter().map(|l| l.chars().count()).max().unwrap_or(24);
    let w = (max_cols * 9 + 48).clamp(480, 1400);
    let h = (lines.len() * 20 + 64).clamp(240, 1200);
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<rect width="100%" height="100%" fill="#16171b"/>
<rect x="12" y="12" width="{}" height="{}" rx="8" fill="#1e2026" stroke="#3c404d" stroke-width="1.5"/>
"##,
        w - 24,
        h - 24
    );
    for (idx, line) in lines.iter().enumerate() {
        let y = 44 + idx * 20;
        svg.push_str(&format!(
            r##"<text x="28" y="{y}" fill="#e9e6dd" font-family="monospace" font-size="13">{}</text>
"##,
            esc_xml(line)
        ));
    }
    svg.push_str("</svg>");
    svg
}

fn parse_flowchart(code: &str) -> FlowGraph {
    let mut dir = FlowDir::TopDown;
    let mut nodes: Vec<FlowNode> = Vec::new();
    let mut node_index: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<FlowEdge> = Vec::new();
    let mut subgraphs: Vec<(String, Vec<String>)> = Vec::new();
    let mut active_subgraph: Option<usize> = None;

    let ensure_node = |nodes: &mut Vec<FlowNode>,
                       node_index: &mut HashMap<String, usize>,
                       subgraphs: &mut Vec<(String, Vec<String>)>,
                       active_sg: Option<usize>,
                       spec: &str|
     -> Option<String> {
        let (id, label, shape) = parse_node_spec(spec)?;
        if let Some(&idx) = node_index.get(&id) {
            if nodes[idx].label == nodes[idx].id && label != id {
                nodes[idx].label = label;
                nodes[idx].shape = shape;
            }
        } else {
            let idx = nodes.len();
            nodes.push(FlowNode {
                id: id.clone(),
                label,
                shape,
            });
            node_index.insert(id.clone(), idx);
        }
        if let Some(sg_idx) = active_sg {
            if let Some((_, members)) = subgraphs.get_mut(sg_idx) {
                if !members.contains(&id) {
                    members.push(id.clone());
                }
            }
        }
        Some(id)
    };

    for raw in code.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let low = line.to_ascii_lowercase();
        if low.starts_with("flowchart ") || low.starts_with("graph ") {
            if low.contains(" lr") || low.contains(" rl") {
                dir = FlowDir::LeftRight;
            } else {
                dir = FlowDir::TopDown;
            }
            continue;
        }
        if low.starts_with("statediagram")
            || low.starts_with("classdef ")
            || low.starts_with("class ")
            || low.starts_with("style ")
            || low.starts_with("linkstyle ")
            || low.starts_with("click ")
            || low.starts_with("direction ")
        {
            if low.contains(" lr") {
                dir = FlowDir::LeftRight;
            }
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "subgraph ") {
            let title = rest.trim().trim_matches('"').to_string();
            let idx = subgraphs.len();
            subgraphs.push((title, Vec::new()));
            active_subgraph = Some(idx);
            continue;
        }
        if low == "end" {
            active_subgraph = None;
            continue;
        }

        // Handle chained edges or single edge (`A --> B`, `A -->|lbl| B`, `A -- lbl --> B`, `[*] --> S1 : evt`)
        let stmt = line.trim_end_matches(';');
        if let Some((lhs, rhs, label, dashed, thick)) = split_edge_stmt(stmt) {
            let from_parts: Vec<&str> = lhs.split('&').map(str::trim).collect();
            let to_parts: Vec<&str> = rhs.split('&').map(str::trim).collect();
            for f_raw in &from_parts {
                for t_raw in &to_parts {
                    if let (Some(fid), Some(tid)) = (
                        ensure_node(
                            &mut nodes,
                            &mut node_index,
                            &mut subgraphs,
                            active_subgraph,
                            f_raw,
                        ),
                        ensure_node(
                            &mut nodes,
                            &mut node_index,
                            &mut subgraphs,
                            active_subgraph,
                            t_raw,
                        ),
                    ) {
                        edges.push(FlowEdge {
                            from: fid,
                            to: tid,
                            label: label.clone(),
                            dashed,
                            thick,
                        });
                    }
                }
            }
        } else if let Some(rest) = strip_prefix_ci(stmt, "state ") {
            // `state "Display" as s1`
            if let Some(as_pos) = rest.to_ascii_lowercase().find(" as ") {
                let disp = rest[..as_pos].trim().trim_matches('"').to_string();
                let id = rest[as_pos + 4..].trim().to_string();
                if !id.is_empty() {
                    let spec = format!("{id}[{disp}]");
                    ensure_node(
                        &mut nodes,
                        &mut node_index,
                        &mut subgraphs,
                        active_subgraph,
                        &spec,
                    );
                }
            }
        } else if stmt.contains('[') || stmt.contains('(') || stmt.contains('{') {
            ensure_node(
                &mut nodes,
                &mut node_index,
                &mut subgraphs,
                active_subgraph,
                stmt,
            );
        }
    }

    FlowGraph {
        dir,
        nodes,
        edges,
        subgraphs,
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn split_edge_stmt(stmt: &str) -> Option<(String, String, Option<String>, bool, bool)> {
    // Check `-- label -->` / `-. label .->` / `== label ==>`
    for (open, close, dashed, thick) in [
        (" -. ", " .-> ", true, false),
        (" -.", ".-> ", true, false),
        (" == ", " ==> ", false, true),
        (" -- ", " --> ", false, false),
    ] {
        if let Some(p1) = stmt.find(open) {
            let after = &stmt[p1 + open.len()..];
            if let Some(p2) = after.find(close) {
                let lhs = stmt[..p1].trim().to_string();
                let lbl = after[..p2].trim().trim_matches('"').to_string();
                let rhs = after[p2 + close.len()..].trim().to_string();
                if !lhs.is_empty() && !rhs.is_empty() {
                    return Some((lhs, rhs, (!lbl.is_empty()).then_some(lbl), dashed, thick));
                }
            }
        }
    }

    // Standard arrows: `-->`, `--->`, `-.->`, `==>`, `---`, `->`
    let arrows: &[(&str, bool, bool)] = &[
        ("-.->", true, false),
        ("-..->", true, false),
        ("===>", false, true),
        ("==>", false, true),
        ("--->", false, false),
        ("-->", false, false),
        ("<-->", false, false),
        ("---", false, false),
        ("->", false, false),
    ];

    for &(arrow, dashed, thick) in arrows {
        if let Some(pos) = stmt.find(arrow) {
            let lhs = stmt[..pos].trim().to_string();
            let mut rest = stmt[pos + arrow.len()..].trim();
            let mut label: Option<String> = None;

            // `-->|label| Target`
            if let Some(after_pipe) = rest.strip_prefix('|') {
                if let Some(end_pipe) = after_pipe.find('|') {
                    let lbl = after_pipe[..end_pipe].trim().trim_matches('"');
                    if !lbl.is_empty() {
                        label = Some(lbl.to_string());
                    }
                    rest = after_pipe[end_pipe + 1..].trim();
                }
            }

            // State diagram `A --> B : label`
            let rhs_raw = if label.is_none() {
                if let Some(colon) = rest.find(" : ") {
                    let lbl = rest[colon + 3..].trim();
                    if !lbl.is_empty() {
                        label = Some(lbl.to_string());
                    }
                    rest[..colon].trim()
                } else {
                    rest
                }
            } else {
                rest
            };

            if !lhs.is_empty() && !rhs_raw.is_empty() {
                return Some((lhs, rhs_raw.to_string(), label, dashed, thick));
            }
        }
    }
    None
}

fn parse_node_spec(raw: &str) -> Option<(String, String, NodeShape)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "[*]" {
        return Some(("__start__".to_string(), "●".to_string(), NodeShape::Circle));
    }
    // Strip trailing Mermaid class shorthand `:::className`
    let core = trimmed.split(":::").next().unwrap_or(trimmed).trim();
    let shape_pos = core.find(['[', '(', '{']);
    let Some(pos) = shape_pos else {
        let id = core.trim_matches('"').to_string();
        if id.is_empty() {
            return None;
        }
        return Some((id.clone(), id, NodeShape::Rect));
    };
    let id = core[..pos].trim().to_string();
    let rest = core[pos..].trim();
    if id.is_empty() {
        return None;
    }
    let (shape, inner) = if let Some(s) = rest.strip_prefix("([") {
        (NodeShape::Stadium, s.trim_end_matches("])"))
    } else if let Some(s) = rest.strip_prefix("[(") {
        (NodeShape::Database, s.trim_end_matches(")]"))
    } else if let Some(s) = rest.strip_prefix("((") {
        (NodeShape::Circle, s.trim_end_matches("))"))
    } else if let Some(s) = rest.strip_prefix("[[") {
        (NodeShape::Rect, s.trim_end_matches("]]"))
    } else if let Some(s) = rest.strip_prefix("{{") {
        (NodeShape::Diamond, s.trim_end_matches("}}"))
    } else if let Some(s) = rest.strip_prefix('[') {
        (NodeShape::Rect, s.trim_end_matches(']'))
    } else if let Some(s) = rest.strip_prefix('(') {
        (NodeShape::Rounded, s.trim_end_matches(')'))
    } else if let Some(s) = rest.strip_prefix('{') {
        (NodeShape::Diamond, s.trim_end_matches('}'))
    } else {
        (NodeShape::Rect, rest)
    };

    let clean_label = inner
        .trim()
        .trim_matches('"')
        .replace("<br/>", " / ")
        .replace("<br>", " / ")
        .replace("\\n", " / ");
    let label = if clean_label.is_empty() {
        id.clone()
    } else {
        sanitize_single_line(&clean_label)
    };
    Some((id, label, shape))
}

fn compute_layers(graph: &FlowGraph) -> Vec<Vec<usize>> {
    let n = graph.nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let idx_of: HashMap<&str, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.id.as_str(), i))
        .collect();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for e in &graph.edges {
        if let (Some(&u), Some(&v)) = (idx_of.get(e.from.as_str()), idx_of.get(e.to.as_str())) {
            if u != v && !adj[u].contains(&v) {
                adj[u].push(v);
                indeg[v] += 1;
            }
        }
    }

    let mut depth = vec![0usize; n];
    let mut visited = vec![false; n];
    let mut queue: std::collections::VecDeque<usize> = indeg
        .iter()
        .enumerate()
        .filter(|&(_, &d)| d == 0)
        .map(|(i, _)| i)
        .collect();
    if queue.is_empty() {
        queue.push_back(0);
    }

    while let Some(u) = queue.pop_front() {
        if visited[u] {
            continue;
        }
        visited[u] = true;
        for &v in &adj[u] {
            if !visited[v] {
                depth[v] = depth[v].max(depth[u] + 1);
                indeg[v] = indeg[v].saturating_sub(1);
                if indeg[v] == 0 {
                    queue.push_back(v);
                }
            }
        }
    }
    // Any remaining nodes in cycles get placed after their predecessors
    for i in 0..n {
        if !visited[i] {
            let max_pred = graph
                .edges
                .iter()
                .filter_map(|e| {
                    let u = *idx_of.get(e.from.as_str())?;
                    let v = *idx_of.get(e.to.as_str())?;
                    (v == i && visited[u]).then_some(depth[u] + 1)
                })
                .max()
                .unwrap_or(0);
            depth[i] = max_pred;
        }
    }

    let max_d = depth.iter().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_d + 1];
    for (i, d) in depth.into_iter().enumerate() {
        layers[d].push(i);
    }
    layers.retain(|l| !l.is_empty());
    layers
}

fn node_box_lines(node: &FlowNode) -> [String; 3] {
    let inner_text = match node.shape {
        NodeShape::Diamond => format!("◇ {} ◇", node.label),
        NodeShape::Database => format!("⛁ {}", node.label),
        NodeShape::Circle => format!("● {}", node.label),
        _ => node.label.clone(),
    };
    let w = display_width(&inner_text).clamp(4, 28);
    let content = pad_or_clip(&inner_text, w);
    let bar = "─".repeat(w + 2);
    match node.shape {
        NodeShape::Rounded | NodeShape::Stadium | NodeShape::Circle => [
            format!("╭{bar}╮"),
            format!("│ {content} │"),
            format!("╰{bar}╯"),
        ],
        NodeShape::Diamond => [
            format!("╔{}╗", "═".repeat(w + 2)),
            format!("║ {content} ║"),
            format!("╚{}╝", "═".repeat(w + 2)),
        ],
        NodeShape::Rect | NodeShape::Database => [
            format!("┌{bar}┐"),
            format!("│ {content} │"),
            format!("└{bar}┘"),
        ],
    }
}

fn draw_flowchart(graph: &FlowGraph, pal: Palette) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let dir_tag = match graph.dir {
        FlowDir::TopDown => "Top-Down",
        FlowDir::LeftRight => "Left-Right",
    };
    lines.push(Line::from(vec![
        Span::styled(" ◈ ", Style::default().fg(pal.accent)),
        Span::styled(
            format!(
                "Mermaid Flowchart ({dir_tag}) · {} nodes · {} edges",
                graph.nodes.len(),
                graph.edges.len()
            ),
            Style::default().fg(pal.muted),
        ),
    ]));
    lines.push(Line::from(""));

    let layers = compute_layers(graph);
    let idx_of: HashMap<&str, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();

    if graph.dir == FlowDir::LeftRight && layers.len() <= 8 {
        // Horizontal column layout: render layers side-by-side with `──▶` connectors
        let max_rows = layers.iter().map(Vec::len).max().unwrap_or(1);
        let col_boxes: Vec<Vec<[String; 3]>> = layers
            .iter()
            .map(|layer| {
                layer
                    .iter()
                    .map(|&ni| node_box_lines(&graph.nodes[ni]))
                    .collect()
            })
            .collect();
        let col_widths: Vec<usize> = col_boxes
            .iter()
            .map(|col| col.iter().map(|b| display_width(&b[0])).max().unwrap_or(8))
            .collect();

        for row in 0..max_rows {
            for sub in 0..3 {
                let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
                for (c, col) in col_boxes.iter().enumerate() {
                    let cw = col_widths[c];
                    if let Some(b) = col.get(row) {
                        let style = if sub == 1 {
                            Style::default().fg(pal.text).add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(pal.accent)
                        };
                        let pad = cw.saturating_sub(display_width(&b[sub]));
                        spans.push(Span::styled(b[sub].clone(), style));
                        if pad > 0 {
                            spans.push(Span::raw(" ".repeat(pad)));
                        }
                    } else {
                        spans.push(Span::raw(" ".repeat(cw)));
                    }
                    if c + 1 < col_boxes.len() {
                        let has_arrow = sub == 1 && col.get(row).is_some();
                        if has_arrow {
                            spans.push(Span::styled(" ──▶ ", Style::default().fg(pal.tir)));
                        } else {
                            spans.push(Span::raw("     "));
                        }
                    }
                }
                lines.push(Line::from(spans));
            }
            if row + 1 < max_rows {
                lines.push(Line::from(""));
            }
        }
    } else {
        // Vertical layered layout: render each layer's boxes side-by-side with downward arrows between layers
        for (l_idx, layer) in layers.iter().enumerate() {
            let boxes: Vec<[String; 3]> = layer
                .iter()
                .map(|&ni| node_box_lines(&graph.nodes[ni]))
                .collect();
            for sub in 0..3 {
                let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
                for (bi, b) in boxes.iter().enumerate() {
                    if bi > 0 {
                        spans.push(Span::raw("   "));
                    }
                    let style = if sub == 1 {
                        Style::default().fg(pal.text).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(pal.accent)
                    };
                    spans.push(Span::styled(b[sub].clone(), style));
                }
                lines.push(Line::from(spans));
            }

            if l_idx + 1 < layers.len() {
                let cur_set: HashSet<usize> = layer.iter().copied().collect();
                let next_set: HashSet<usize> = layers[l_idx + 1].iter().copied().collect();
                let edge_labels: Vec<String> = graph
                    .edges
                    .iter()
                    .filter_map(|e| {
                        let u = *idx_of.get(e.from.as_str())?;
                        let v = *idx_of.get(e.to.as_str())?;
                        if cur_set.contains(&u) && next_set.contains(&v) {
                            e.label.clone()
                        } else {
                            None
                        }
                    })
                    .collect();
                let mut arrow_stem = String::from("  ");
                let mut arrow_tip = String::from("  ");
                for (bi, b) in boxes.iter().enumerate() {
                    if bi > 0 {
                        arrow_stem.push_str("   ");
                        arrow_tip.push_str("   ");
                    }
                    let bw = display_width(&b[0]);
                    let mid = bw / 2;
                    arrow_stem.push_str(&" ".repeat(mid));
                    arrow_stem.push('│');
                    arrow_stem.push_str(&" ".repeat(bw.saturating_sub(mid + 1)));
                    arrow_tip.push_str(&" ".repeat(mid));
                    arrow_tip.push('▼');
                    arrow_tip.push_str(&" ".repeat(bw.saturating_sub(mid + 1)));
                }
                let mut stem_spans = vec![Span::styled(arrow_stem, Style::default().fg(pal.tir))];
                if !edge_labels.is_empty() {
                    stem_spans.push(Span::styled(
                        format!("  {}", edge_labels.join(" · ")),
                        Style::default()
                            .fg(pal.muted)
                            .add_modifier(Modifier::ITALIC),
                    ));
                }
                lines.push(Line::from(stem_spans));
                lines.push(Line::from(Span::styled(
                    arrow_tip,
                    Style::default().fg(pal.tir),
                )));
            }
        }
    }

    // Connections legend so every edge (including back-edges and labels) is crystal clear
    if !graph.edges.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " ── Connections ──",
            Style::default().fg(pal.dim),
        )));
        for e in &graph.edges {
            let from_lbl = idx_of
                .get(e.from.as_str())
                .map(|&i| graph.nodes[i].label.as_str())
                .unwrap_or(&e.from);
            let to_lbl = idx_of
                .get(e.to.as_str())
                .map(|&i| graph.nodes[i].label.as_str())
                .unwrap_or(&e.to);
            let arrow = if e.dashed {
                " ╌╌▶ "
            } else if e.thick {
                " ══▶ "
            } else {
                " ──▶ "
            };
            let mut spans = vec![
                Span::raw("  "),
                Span::styled(from_lbl.to_string(), Style::default().fg(pal.text)),
                Span::styled(arrow, Style::default().fg(pal.tir)),
                Span::styled(to_lbl.to_string(), Style::default().fg(pal.text)),
            ];
            if let Some(lbl) = &e.label {
                spans.push(Span::styled(
                    format!("  [{lbl}]"),
                    Style::default().fg(pal.accent),
                ));
            }
            lines.push(Line::from(spans));
        }
    }

    if !graph.subgraphs.is_empty() {
        lines.push(Line::from(""));
        for (title, members) in &graph.subgraphs {
            lines.push(Line::from(vec![
                Span::styled("  Group ", Style::default().fg(pal.dim)),
                Span::styled(
                    title.clone(),
                    Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(": {}", members.join(", ")),
                    Style::default().fg(pal.muted),
                ),
            ]));
        }
    }

    lines
}

fn parse_sequence(code: &str) -> SequenceDiagram {
    let mut participants: Vec<(String, String)> = Vec::new();
    let mut p_idx: HashMap<String, usize> = HashMap::new();
    let mut events: Vec<SeqEvent> = Vec::new();
    let mut notes: Vec<(usize, String)> = Vec::new();

    let ensure_p = |participants: &mut Vec<(String, String)>,
                    p_idx: &mut HashMap<String, usize>,
                    id: &str,
                    alias: Option<&str>| {
        let key = id.trim().to_string();
        if key.is_empty() {
            return;
        }
        if let Some(&idx) = p_idx.get(&key) {
            if let Some(a) = alias {
                participants[idx].1 = sanitize_single_line(a);
            }
        } else {
            let idx = participants.len();
            let label = alias.unwrap_or(&key);
            participants.push((key.clone(), sanitize_single_line(label)));
            p_idx.insert(key, idx);
        }
    };

    for raw in code.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") || line.eq_ignore_ascii_case("sequencediagram")
        {
            continue;
        }
        if let Some(rest) =
            strip_prefix_ci(line, "participant ").or_else(|| strip_prefix_ci(line, "actor "))
        {
            if let Some(as_pos) = rest.to_ascii_lowercase().find(" as ") {
                ensure_p(
                    &mut participants,
                    &mut p_idx,
                    &rest[..as_pos],
                    Some(rest[as_pos + 4..].trim()),
                );
            } else {
                ensure_p(&mut participants, &mut p_idx, rest, None);
            }
            continue;
        }
        if strip_prefix_ci(line, "note ").is_some() {
            notes.push((events.len(), sanitize_single_line(line)));
            continue;
        }

        // Message arrows: `->>`, `-->>`, `->`, `-->`, `-x`, `--x`
        let arrows: &[(&str, bool)] = &[
            ("-->>", true),
            ("->>", false),
            ("-->", true),
            ("--x", true),
            ("-x", false),
            ("->", false),
        ];
        for &(arrow, dashed) in arrows {
            if let Some(pos) = line.find(arrow) {
                let from = line[..pos].trim();
                let rest = &line[pos + arrow.len()..];
                let (to_raw, msg) = match rest.split_once(':') {
                    Some((t, m)) => (t.trim(), m.trim()),
                    None => (rest.trim(), ""),
                };
                let to = to_raw.trim_start_matches(['+', '-']).trim();
                if !from.is_empty() && !to.is_empty() {
                    ensure_p(&mut participants, &mut p_idx, from, None);
                    ensure_p(&mut participants, &mut p_idx, to, None);
                    events.push(SeqEvent {
                        from: from.to_string(),
                        to: to.to_string(),
                        label: sanitize_single_line(msg),
                        dashed,
                    });
                }
                break;
            }
        }
    }

    SequenceDiagram {
        participants,
        events,
        notes,
    }
}

fn draw_sequence(seq: &SequenceDiagram, pal: Palette) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let count = seq.participants.len();
    if count == 0 {
        return lines;
    }
    let col_w = seq
        .participants
        .iter()
        .map(|(_, l)| (display_width(l) + 4).clamp(12, 22))
        .max()
        .unwrap_or(14);
    let gap = 4usize;
    let stride = col_w + gap;
    let center = |i: usize| i * stride + col_w / 2;
    let p_map: HashMap<&str, usize> = seq
        .participants
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (id.as_str(), i))
        .collect();

    // Header boxes
    let mut top = String::from("  ");
    let mut mid = String::from("  ");
    let mut bot = String::from("  ");
    for (i, (_, label)) in seq.participants.iter().enumerate() {
        if i > 0 {
            top.push_str(&" ".repeat(gap));
            mid.push_str(&" ".repeat(gap));
            bot.push_str(&" ".repeat(gap));
        }
        let inner = pad_or_clip(label, col_w - 2);
        top.push_str(&format!("╭{}╮", "─".repeat(col_w - 2)));
        mid.push_str(&format!("│{inner}│"));
        bot.push_str(&format!("╰{}╯", "─".repeat(col_w - 2)));
    }
    lines.push(Line::from(Span::styled(
        top,
        Style::default().fg(pal.accent),
    )));
    lines.push(Line::from(Span::styled(
        mid,
        Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        bot,
        Style::default().fg(pal.accent),
    )));

    let total_w = (count - 1) * stride + col_w;
    let make_lifeline_chars = || -> Vec<char> {
        let mut row = vec![' '; total_w];
        for i in 0..count {
            let c = center(i);
            if c < row.len() {
                row[c] = '│';
            }
        }
        row
    };

    for (ev_idx, ev) in seq.events.iter().enumerate() {
        for (n_idx, n_text) in &seq.notes {
            if *n_idx == ev_idx {
                lines.push(Line::from(Span::styled(
                    format!("  ▸ {n_text}"),
                    Style::default().fg(pal.warn).add_modifier(Modifier::ITALIC),
                )));
            }
        }
        let Some(&from_i) = p_map.get(ev.from.as_str()) else {
            continue;
        };
        let Some(&to_i) = p_map.get(ev.to.as_str()) else {
            continue;
        };

        // Label row above arrow
        let mut lbl_row = make_lifeline_chars();
        let lo = center(from_i.min(to_i));
        let hi = center(from_i.max(to_i));
        if !ev.label.is_empty() {
            let start = (lo + 2).min(total_w.saturating_sub(1));
            for (k, ch) in ev.label.chars().enumerate() {
                let pos = start + k;
                if pos >= total_w {
                    break;
                }
                lbl_row[pos] = ch;
            }
        }
        lines.push(Line::from(Span::styled(
            format!("  {}", lbl_row.into_iter().collect::<String>()),
            Style::default().fg(pal.muted),
        )));

        // Arrow row
        let mut arr_row = make_lifeline_chars();
        let stroke = if ev.dashed { '╌' } else { '─' };
        if from_i == to_i {
            let c = center(from_i);
            for (k, ch) in "──╮ self".chars().enumerate() {
                if c + k < arr_row.len() {
                    arr_row[c + k] = ch;
                }
            }
        } else if from_i < to_i {
            for cell in arr_row.iter_mut().take(hi).skip(lo + 1) {
                *cell = stroke;
            }
            if hi > 0 && hi - 1 < arr_row.len() {
                arr_row[hi - 1] = '▶';
            }
        } else {
            for cell in arr_row.iter_mut().take(hi).skip(lo + 1) {
                *cell = stroke;
            }
            if lo + 1 < arr_row.len() {
                arr_row[lo + 1] = '◀';
            }
        }
        lines.push(Line::from(Span::styled(
            format!("  {}", arr_row.into_iter().collect::<String>()),
            Style::default().fg(pal.tir),
        )));
    }

    // Trailing lifeline
    let ll: String = make_lifeline_chars().into_iter().collect();
    lines.push(Line::from(Span::styled(
        format!("  {ll}"),
        Style::default().fg(pal.border),
    )));
    lines
}

fn parse_pie(code: &str) -> PieChart {
    let mut title = "Pie Chart".to_string();
    let mut slices = Vec::new();
    for raw in code.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "pie") {
            if let Some(tpos) = rest.to_ascii_lowercase().find("title ") {
                title = sanitize_single_line(rest[tpos + 6..].trim().trim_matches('"'));
            }
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "title ") {
            title = sanitize_single_line(rest.trim().trim_matches('"'));
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let label = sanitize_single_line(k.trim().trim_matches('"'));
            if let Ok(val) = v.trim().parse::<f64>() {
                if val.is_finite() && val >= 0.0 && !label.is_empty() {
                    slices.push((label, val));
                }
            }
        }
    }
    PieChart { title, slices }
}

fn draw_pie(pie: &PieChart, max_width: usize, pal: Palette) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(vec![
            Span::styled(" ◔ ", Style::default().fg(pal.accent)),
            Span::styled(
                pie.title.clone(),
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
    ];
    let total: f64 = pie.slices.iter().map(|(_, v)| *v).sum();
    let total_safe = if total > 0.0 { total } else { 1.0 };
    let label_w = pie
        .slices
        .iter()
        .map(|(l, _)| display_width(l))
        .max()
        .unwrap_or(10)
        .clamp(8, 24);
    let bar_max = max_width.saturating_sub(label_w + 18).clamp(10, 44);
    let denom = pie.slices.len().saturating_sub(1).max(1) as f32;

    for (idx, (label, val)) in pie.slices.iter().enumerate() {
        let pct = (*val / total_safe) * 100.0;
        let filled = ((pct / 100.0) * bar_max as f64).round() as usize;
        let fg = lerp_rgb(pal.accent, pal.tir, idx as f32 / denom);
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {} ", pad_or_clip(label, label_w)),
                Style::default().fg(pal.text),
            ),
            Span::styled("█".repeat(filled.max(1)), Style::default().fg(fg)),
            Span::styled(
                "░".repeat(bar_max.saturating_sub(filled.max(1))),
                Style::default().fg(pal.border),
            ),
            Span::styled(
                format!(" {:>5.1}% ({val})", pct),
                Style::default().fg(pal.muted),
            ),
        ]));
    }
    lines
}

// ---------------------------------------------------------------------------
// Offline SVG Generators for Mermaid Pixel Mode
// ---------------------------------------------------------------------------

fn esc_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn flowchart_to_svg(graph: &FlowGraph) -> String {
    let layers = compute_layers(graph);
    let box_w = 176usize;
    let box_h = 54usize;
    let gap_x = 52usize;
    let gap_y = 64usize;
    let pad = 40usize;

    let mut positions: HashMap<String, (usize, usize)> = HashMap::new();
    let (svg_w, svg_h) = if graph.dir == FlowDir::LeftRight {
        let max_rows = layers.iter().map(Vec::len).max().unwrap_or(1);
        for (c, layer) in layers.iter().enumerate() {
            for (r, &ni) in layer.iter().enumerate() {
                let x = pad + c * (box_w + gap_x);
                let y = pad + r * (box_h + gap_y);
                positions.insert(graph.nodes[ni].id.clone(), (x, y));
            }
        }
        (
            pad * 2 + layers.len().max(1) * (box_w + gap_x) - gap_x,
            pad * 2 + max_rows * (box_h + gap_y) - gap_y,
        )
    } else {
        let max_cols = layers.iter().map(Vec::len).max().unwrap_or(1);
        for (r, layer) in layers.iter().enumerate() {
            let row_w = layer.len() * (box_w + gap_x) - gap_x;
            let total_w = max_cols * (box_w + gap_x) - gap_x;
            let x_off = pad + total_w.saturating_sub(row_w) / 2;
            for (c, &ni) in layer.iter().enumerate() {
                let x = x_off + c * (box_w + gap_x);
                let y = pad + r * (box_h + gap_y);
                positions.insert(graph.nodes[ni].id.clone(), (x, y));
            }
        }
        (
            pad * 2 + max_cols * (box_w + gap_x) - gap_x,
            pad * 2 + layers.len().max(1) * (box_h + gap_y) - gap_y,
        )
    };

    let w = svg_w.max(420);
    let h = svg_h.max(240);
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<defs>
  <marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
    <path d="M 0 1 L 10 5 L 0 9 z" fill="#3fbdb6"/>
  </marker>
</defs>
<rect width="100%" height="100%" fill="#16171b"/>
"##
    );

    // Draw edges first
    for e in &graph.edges {
        let (Some(&(x1, y1)), Some(&(x2, y2))) = (positions.get(&e.from), positions.get(&e.to))
        else {
            continue;
        };
        let (sx, sy, ex, ey) = if graph.dir == FlowDir::LeftRight {
            (x1 + box_w, y1 + box_h / 2, x2, y2 + box_h / 2)
        } else {
            (x1 + box_w / 2, y1 + box_h, x2 + box_w / 2, y2)
        };
        let dash = if e.dashed {
            r#" stroke-dasharray="6,4""#
        } else {
            ""
        };
        let sw = if e.thick { "3.2" } else { "2" };
        let mx = (sx + ex) / 2;
        let my = (sy + ey) / 2;
        svg.push_str(&format!(
            r##"<path d="M {sx} {sy} Q {mx} {sy} {mx} {my} T {ex} {ey}" fill="none" stroke="#3fbdb6" stroke-width="{sw}"{dash} marker-end="url(#arrow)"/>
"##
        ));
        if let Some(lbl) = &e.label {
            svg.push_str(&format!(
                r##"<rect x="{}" y="{}" width="{}" height="20" rx="4" fill="#23262e" stroke="#3c404d"/>
<text x="{mx}" y="{}" fill="#e9e6dd" font-family="sans-serif" font-size="11" text-anchor="middle">{}</text>
"##,
                mx.saturating_sub(lbl.len() * 4 + 6),
                my.saturating_sub(11),
                lbl.len() * 8 + 12,
                my + 3,
                esc_xml(lbl)
            ));
        }
    }

    // Draw nodes
    for node in &graph.nodes {
        let Some(&(x, y)) = positions.get(&node.id) else {
            continue;
        };
        let rx = match node.shape {
            NodeShape::Rounded | NodeShape::Stadium | NodeShape::Circle => 18,
            _ => 6,
        };
        let stroke = match node.shape {
            NodeShape::Diamond => "#ff6556",
            NodeShape::Database => "#3fbdb6",
            _ => "#e09b52",
        };
        if node.shape == NodeShape::Diamond {
            let cx = x + box_w / 2;
            let cy = y + box_h / 2;
            svg.push_str(&format!(
                r##"<polygon points="{cx},{y} {},{cy} {cx},{} {x},{cy}" fill="#23262e" stroke="{stroke}" stroke-width="2.2"/>
"##,
                x + box_w,
                y + box_h
            ));
        } else {
            svg.push_str(&format!(
                r##"<rect x="{x}" y="{y}" width="{box_w}" height="{box_h}" rx="{rx}" fill="#23262e" stroke="{stroke}" stroke-width="2"/>
"##
            ));
        }
        let clipped: String = node.label.chars().take(24).collect();
        svg.push_str(&format!(
            r##"<text x="{}" y="{}" fill="#e9e6dd" font-family="sans-serif" font-size="13" font-weight="600" text-anchor="middle">{}</text>
"##,
            x + box_w / 2,
            y + box_h / 2 + 5,
            esc_xml(&clipped)
        ));
    }

    svg.push_str("</svg>");
    svg
}

fn sequence_to_svg(seq: &SequenceDiagram) -> String {
    let count = seq.participants.len().max(1);
    let col_w = 148usize;
    let gap = 36usize;
    let pad = 32usize;
    let w = pad * 2 + count * col_w + (count - 1) * gap;
    let h = 110 + seq.events.len() * 48 + 32;
    let center = |i: usize| pad + i * (col_w + gap) + col_w / 2;
    let p_map: HashMap<&str, usize> = seq
        .participants
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (id.as_str(), i))
        .collect();

    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<defs>
  <marker id="sarr" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
    <path d="M 0 1 L 10 5 L 0 9 z" fill="#3fbdb6"/>
  </marker>
</defs>
<rect width="100%" height="100%" fill="#16171b"/>
"##
    );

    for (i, (_, label)) in seq.participants.iter().enumerate() {
        let x = pad + i * (col_w + gap);
        let cx = center(i);
        svg.push_str(&format!(
            r##"<line x1="{cx}" y1="68" x2="{cx}" y2="{}" stroke="#3c404d" stroke-width="1.5" stroke-dasharray="5,5"/>
<rect x="{x}" y="24" width="{col_w}" height="42" rx="8" fill="#23262e" stroke="#ff6556" stroke-width="2"/>
<text x="{cx}" y="50" fill="#e9e6dd" font-family="sans-serif" font-size="13" font-weight="600" text-anchor="middle">{}</text>
"##,
            h - 24,
            esc_xml(&label.chars().take(18).collect::<String>())
        ));
    }

    for (idx, ev) in seq.events.iter().enumerate() {
        let (Some(&fi), Some(&ti)) = (p_map.get(ev.from.as_str()), p_map.get(ev.to.as_str()))
        else {
            continue;
        };
        let y = 104 + idx * 48;
        let x1 = center(fi);
        let x2 = center(ti);
        let dash = if ev.dashed {
            r#" stroke-dasharray="6,4""#
        } else {
            ""
        };
        svg.push_str(&format!(
            r##"<line x1="{x1}" y1="{y}" x2="{x2}" y2="{y}" stroke="#3fbdb6" stroke-width="2"{dash} marker-end="url(#sarr)"/>
<text x="{}" y="{}" fill="#e9e6dd" font-family="sans-serif" font-size="12" text-anchor="middle">{}</text>
"##,
            (x1 + x2) / 2,
            y - 8,
            esc_xml(&ev.label)
        ));
    }

    svg.push_str("</svg>");
    svg
}

fn pie_to_svg(pie: &PieChart) -> String {
    let w = 640usize;
    let h = 360usize;
    let cx = 180.0f64;
    let cy = 195.0f64;
    let r = 125.0f64;
    let total: f64 = pie.slices.iter().map(|(_, v)| *v).sum();
    let total_safe = if total > 0.0 { total } else { 1.0 };
    let colors = [
        "#ff6556", "#3fbdb6", "#e09b52", "#7aa2f7", "#bb9af7", "#9ece6a", "#f7768e", "#73daca",
    ];
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<rect width="100%" height="100%" fill="#16171b"/>
<text x="320" y="34" fill="#e9e6dd" font-family="sans-serif" font-size="18" font-weight="700" text-anchor="middle">{}</text>
"##,
        esc_xml(&pie.title)
    );
    let mut angle = -std::f64::consts::FRAC_PI_2;
    for (idx, (label, val)) in pie.slices.iter().enumerate() {
        let frac = *val / total_safe;
        let sweep = frac * std::f64::consts::TAU;
        let next = angle + sweep;
        let x1 = cx + r * angle.cos();
        let y1 = cy + r * angle.sin();
        let x2 = cx + r * next.cos();
        let y2 = cy + r * next.sin();
        let large = if sweep > std::f64::consts::PI { 1 } else { 0 };
        let color = colors[idx % colors.len()];
        svg.push_str(&format!(
            r##"<path d="M {cx:.1} {cy:.1} L {x1:.1} {y1:.1} A {r:.1} {r:.1} 0 {large} 1 {x2:.1} {y2:.1} Z" fill="{color}" stroke="#16171b" stroke-width="2"/>
"##
        ));
        let ly = 96 + idx * 28;
        svg.push_str(&format!(
            r##"<rect x="356" y="{}" width="14" height="14" rx="3" fill="{color}"/>
<text x="380" y="{}" fill="#e9e6dd" font-family="sans-serif" font-size="13">{} ({:.1}%)</text>
"##,
            ly - 12,
            ly,
            esc_xml(label),
            frac * 100.0
        ));
        angle = next;
    }
    svg.push_str("</svg>");
    svg
}

// ---------------------------------------------------------------------------
// ASCII / Box Diagram Highlighter
// ---------------------------------------------------------------------------

pub(crate) fn render_ascii_diagram(code: &str, pal: Palette) -> Vec<Line<'static>> {
    let clean = sanitize_terminal_text(code);
    clean
        .split('\n')
        .map(|raw| {
            let mut spans = vec![Span::raw(" ")];
            let mut buf = String::new();
            let mut cur_kind = 0u8; // 0 = text, 1 = box, 2 = arrow
            let flush = |spans: &mut Vec<Span<'static>>, buf: &mut String, kind: u8| {
                if buf.is_empty() {
                    return;
                }
                let style = match kind {
                    1 => Style::default().fg(pal.accent),
                    2 => Style::default().fg(pal.tir).add_modifier(Modifier::BOLD),
                    _ => Style::default().fg(pal.text),
                };
                spans.push(Span::styled(std::mem::take(buf), style));
            };
            for ch in raw.chars() {
                let k = if matches!(
                    ch,
                    '┌' | '┐'
                        | '└'
                        | '┘'
                        | '├'
                        | '┤'
                        | '┬'
                        | '┴'
                        | '┼'
                        | '─'
                        | '│'
                        | '╭'
                        | '╮'
                        | '╰'
                        | '╯'
                        | '╔'
                        | '╗'
                        | '╚'
                        | '╝'
                        | '═'
                        | '║'
                        | '+'
                        | '|'
                ) {
                    1
                } else if matches!(
                    ch,
                    '▶' | '◀' | '▲' | '▼' | '→' | '←' | '↑' | '↓' | '>' | '<'
                ) {
                    2
                } else {
                    0
                };
                if k != cur_kind {
                    flush(&mut spans, &mut buf, cur_kind);
                    cur_kind = k;
                }
                buf.push(ch);
            }
            flush(&mut spans, &mut buf, cur_kind);
            Line::from(spans)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// SVG Text Outline (for Reader mode)
// ---------------------------------------------------------------------------

pub(crate) fn render_svg_summary(svg: &str, pal: Palette) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(vec![
            Span::styled(" ◇ ", Style::default().fg(pal.accent)),
            Span::styled(
                "SVG Vector Graphic",
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  (Press [1] for Pixel view or [3] for Source)",
                Style::default().fg(pal.dim),
            ),
        ]),
        Line::from(""),
    ];

    let count_tag = |tag: &str| svg.to_ascii_lowercase().matches(tag).count();
    let rects = count_tag("<rect");
    let paths = count_tag("<path");
    let circles = count_tag("<circle") + count_tag("<ellipse");
    let lines_n = count_tag("<line") + count_tag("<polyline") + count_tag("<polygon");
    let texts = count_tag("<text");

    lines.push(Line::from(vec![
        Span::styled("  Elements: ", Style::default().fg(pal.dim)),
        Span::styled(
            format!(
                "{rects} rects · {paths} paths · {circles} circles · {lines_n} lines/polys · {texts} text labels"
            ),
            Style::default().fg(pal.text),
        ),
    ]));

    // Extract text labels inside `<text ...>...</text>`
    let mut labels = Vec::new();
    let lower = svg.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("<text") {
        let start = pos + rel;
        let Some(gt) = svg[start..].find('>') else {
            break;
        };
        let body_start = start + gt + 1;
        let Some(end) = lower[body_start..].find("</text>") else {
            break;
        };
        let raw_txt = &svg[body_start..body_start + end];
        // Strip inner `<tspan>` tags
        let mut stripped = String::new();
        let mut in_tag = false;
        for ch in raw_txt.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => stripped.push(ch),
                _ => {}
            }
        }
        let clean = sanitize_single_line(stripped.trim());
        if !clean.is_empty() && labels.len() < 40 {
            labels.push(clean);
        }
        pos = body_start + end + 7;
    }

    if !labels.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  ── Text Labels ──",
            Style::default().fg(pal.dim),
        )));
        for lbl in labels {
            lines.push(Line::from(vec![
                Span::styled("  • ", Style::default().fg(pal.tir)),
                Span::styled(lbl, Style::default().fg(pal.text)),
            ]));
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// Structured Document (`.sdoc`) Terminal Renderer
// ---------------------------------------------------------------------------

pub(crate) fn render_sdoc_reader(sdoc: &str, max_width: usize, pal: Palette) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let width = max_width.max(32);

    let mut cur_type: Option<String> = None;
    let mut cur_attrs: Vec<(String, String)> = Vec::new();
    let mut cur_body: Vec<String> = Vec::new();

    let flush_block =
        |out: &mut Vec<Line<'static>>, btype: &str, attrs: &[(String, String)], body: &[String]| {
            let attr = |k: &str| {
                attrs
                    .iter()
                    .find(|(ak, _)| ak == k)
                    .map(|(_, v)| v.as_str())
            };
            match btype {
                "doc" => {
                    let title = attr("title")
                        .or_else(|| {
                            body.iter()
                                .find_map(|l| l.strip_prefix("title:").map(str::trim))
                        })
                        .unwrap_or("Structured Document");
                    let chars: Vec<char> = title.chars().collect();
                    let denom = chars.len().saturating_sub(1).max(1) as f32;
                    let mut spans = vec![Span::styled(" ◆ ", Style::default().fg(pal.accent))];
                    for (i, ch) in chars.into_iter().enumerate() {
                        spans.push(Span::styled(
                            ch.to_string(),
                            Style::default()
                                .fg(lerp_rgb(pal.accent, pal.secondary, i as f32 / denom))
                                .add_modifier(Modifier::BOLD),
                        ));
                    }
                    out.push(Line::from(spans));
                    for line in body {
                        let t = line.trim();
                        if t.is_empty() || t.starts_with("title:") {
                            continue;
                        }
                        out.push(Line::from(Span::styled(
                            format!("   {}", sanitize_single_line(t)),
                            Style::default().fg(pal.muted),
                        )));
                    }
                    out.push(Line::from(Span::styled(
                        format!(" {}", "━".repeat(width.saturating_sub(2).min(68))),
                        Style::default().fg(pal.border),
                    )));
                    out.push(Line::from(""));
                }
                "section" => {
                    let title = attr("title").unwrap_or("Section");
                    out.push(Line::from(vec![
                        Span::styled(" ▸ ", Style::default().fg(pal.accent)),
                        Span::styled(
                            sanitize_single_line(title),
                            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
                        ),
                    ]));
                    for line in body {
                        out.push(Line::from(Span::styled(
                            format!("   {}", sanitize_single_line(line)),
                            Style::default().fg(pal.text),
                        )));
                    }
                    out.push(Line::from(""));
                }
                "callout" | "status" => {
                    let level = attr("level").or_else(|| attr("kind")).unwrap_or("info");
                    let title = attr("title").unwrap_or(level);
                    let accent = match level.to_ascii_lowercase().as_str() {
                        "ok" | "pass" | "green" => pal.ok,
                        "warn" | "warning" | "amber" => pal.warn,
                        "err" | "error" | "red" | "fail" => pal.err,
                        _ => pal.tir,
                    };
                    out.push(Line::from(vec![
                        Span::styled(" ▎ ", Style::default().fg(accent)),
                        Span::styled(
                            format!(
                                "[{}] {}",
                                level.to_ascii_uppercase(),
                                sanitize_single_line(title)
                            ),
                            Style::default().fg(accent).add_modifier(Modifier::BOLD),
                        ),
                    ]));
                    for line in body {
                        out.push(Line::from(vec![
                            Span::styled(" ▎ ", Style::default().fg(accent)),
                            Span::styled(sanitize_single_line(line), Style::default().fg(pal.text)),
                        ]));
                    }
                    out.push(Line::from(""));
                }
                "table" => {
                    let mut rows: Vec<(bool, Vec<String>)> = Vec::new();
                    for (ri, line) in body.iter().enumerate() {
                        let t = line.trim();
                        if t.is_empty() {
                            continue;
                        }
                        let cells: Vec<String> = t
                            .trim_matches('|')
                            .split('|')
                            .map(|c| c.trim().to_string())
                            .collect();
                        rows.push((ri == 0, cells));
                    }
                    render_unicode_table(&rows, width.saturating_sub(2), pal, out);
                    out.push(Line::from(""));
                }
                "code" => {
                    let lang = attr("lang").unwrap_or("code");
                    out.push(Line::from(Span::styled(
                        format!(" ┌─ {lang}"),
                        Style::default().fg(pal.dim),
                    )));
                    for line in body {
                        out.push(Line::from(vec![
                            Span::styled(" │ ", Style::default().fg(pal.dim)),
                            Span::styled(
                                sanitize_single_line(line),
                                Style::default().fg(pal.code_fg).bg(pal.code_bg),
                            ),
                        ]));
                    }
                    out.push(Line::from(Span::styled(
                        " └─",
                        Style::default().fg(pal.dim),
                    )));
                    out.push(Line::from(""));
                }
                "diagram" => {
                    let joined = body.join("\n");
                    let low = joined.to_ascii_lowercase();
                    if low.contains("flowchart")
                        || low.contains("sequencediagram")
                        || low.contains("graph ")
                    {
                        out.extend(render_mermaid_ascii(&joined, width, pal));
                    } else {
                        out.extend(render_ascii_diagram(&joined, pal));
                    }
                    out.push(Line::from(""));
                }
                other => {
                    let title = attr("title").unwrap_or(other);
                    out.push(Line::from(Span::styled(
                        format!(" [{other}] {}", sanitize_single_line(title)),
                        Style::default().fg(pal.tir).add_modifier(Modifier::BOLD),
                    )));
                    for line in body {
                        out.push(Line::from(Span::styled(
                            format!("   {}", sanitize_single_line(line)),
                            Style::default().fg(pal.text),
                        )));
                    }
                    out.push(Line::from(""));
                }
            }
        };

    for raw in sdoc.lines() {
        let trimmed = raw.trim();
        if let Some(ref btype) = cur_type {
            if trimmed == "@end" {
                flush_block(&mut out, btype, &cur_attrs, &cur_body);
                cur_type = None;
                cur_attrs.clear();
                cur_body.clear();
            } else if btype == "doc" && trimmed.starts_with('@') && trimmed != "@end" {
                let (next_name, next_attrs) = parse_sdoc_header_line(&trimmed[1..]);
                if !next_name.is_empty() {
                    flush_block(&mut out, btype, &cur_attrs, &cur_body);
                    cur_type = Some(next_name);
                    cur_attrs = next_attrs;
                    cur_body.clear();
                } else {
                    cur_body.push(raw.to_string());
                }
            } else {
                cur_body.push(raw.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix('@') {
            if rest.is_empty() || rest == "end" {
                continue;
            }
            let (name, attrs) = parse_sdoc_header_line(rest);
            if !name.is_empty() {
                cur_type = Some(name);
                cur_attrs = attrs;
                cur_body.clear();
            }
        }
    }

    if let Some(ref btype) = cur_type {
        flush_block(&mut out, btype, &cur_attrs, &cur_body);
    }

    out
}

fn parse_sdoc_header_line(rest: &str) -> (String, Vec<(String, String)>) {
    let mut parts = rest.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let attr_str = parts.next().unwrap_or("").trim();
    let mut attrs = Vec::new();
    let bytes = attr_str.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let k_start = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            continue;
        }
        let key = attr_str[k_start..i].to_string();
        i += 1;
        let val = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let v_start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            let v = attr_str[v_start..i].to_string();
            if i < bytes.len() {
                i += 1;
            }
            v
        } else {
            let v_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            attr_str[v_start..i].to_string()
        };
        if !key.is_empty() {
            attrs.push((key, val));
        }
    }
    (name, attrs)
}

// ---------------------------------------------------------------------------
// Inline Data Charts (Bar / Line / Sparkline) + SVG Generator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ParsedChart {
    title: String,
    is_line: bool,
    points: Vec<(String, f64)>,
}

fn parse_chart(code: &str) -> ParsedChart {
    let mut title = "Chart".to_string();
    let mut is_line = false;
    let mut points: Vec<(String, f64)> = Vec::new();

    // Try JSON object/array first (`{"title": "...", "type": "line", "data": [{"label": "A", "value": 10}]}`)
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(code.trim()) {
        if let Some(t) = val.get("title").and_then(|v| v.as_str()) {
            title = sanitize_single_line(t);
        }
        if val
            .get("type")
            .and_then(|v| v.as_str())
            .is_some_and(|t| t.eq_ignore_ascii_case("line"))
        {
            is_line = true;
        }
        if let Some(arr) = val
            .get("data")
            .and_then(|v| v.as_array())
            .or_else(|| val.as_array())
        {
            for (idx, el) in arr.iter().enumerate() {
                if let Some(n) = el.as_f64() {
                    points.push((format!("#{}", idx + 1), n));
                } else if let Some(obj) = el.as_object() {
                    let lbl = obj
                        .get("label")
                        .or_else(|| obj.get("name"))
                        .or_else(|| obj.get("x"))
                        .and_then(|v| v.as_str())
                        .map(sanitize_single_line)
                        .unwrap_or_else(|| format!("#{}", idx + 1));
                    if let Some(v) = obj
                        .get("value")
                        .or_else(|| obj.get("y"))
                        .and_then(|v| v.as_f64())
                    {
                        if v.is_finite() {
                            points.push((lbl, v));
                        }
                    }
                }
            }
        }
        if !points.is_empty() {
            return ParsedChart {
                title,
                is_line,
                points,
            };
        }
    }

    for raw in code.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "title:") {
            title = sanitize_single_line(rest.trim().trim_matches('"'));
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "type:") {
            is_line = rest.trim().eq_ignore_ascii_case("line");
            continue;
        }
        let pair = line
            .split_once(':')
            .or_else(|| line.split_once('='))
            .or_else(|| line.split_once(','));
        if let Some((k, v)) = pair {
            let lbl = sanitize_single_line(k.trim().trim_matches('"'));
            let cleaned_v = v.trim().trim_end_matches('%');
            if let Ok(num) = cleaned_v.parse::<f64>() {
                if num.is_finite() && !lbl.is_empty() {
                    points.push((lbl, num));
                }
            }
        }
    }

    ParsedChart {
        title,
        is_line,
        points,
    }
}

/// Render a data chart cleanly inline using Unicode bars and sparklines.
pub(crate) fn render_chart_ascii(code: &str, max_width: usize, pal: Palette) -> Vec<Line<'static>> {
    let chart = parse_chart(code);
    if chart.points.is_empty() {
        return render_ascii_diagram(code, pal);
    }
    let mut out = vec![
        Line::from(vec![
            Span::styled(" ▊ ", Style::default().fg(pal.accent)),
            Span::styled(
                chart.title.clone(),
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
    ];
    let max_val = chart
        .points
        .iter()
        .map(|(_, v)| v.abs())
        .fold(0.0f64, f64::max)
        .max(1e-9);
    let lbl_w = chart
        .points
        .iter()
        .map(|(l, _)| display_width(l))
        .max()
        .unwrap_or(8)
        .clamp(6, 22);
    let bar_w = max_width.saturating_sub(lbl_w + 16).clamp(10, 44);
    let denom = chart.points.len().saturating_sub(1).max(1) as f32;

    for (idx, (lbl, val)) in chart.points.iter().enumerate() {
        let filled = ((val.abs() / max_val) * bar_w as f64).round() as usize;
        let fg = lerp_rgb(pal.accent, pal.tir, idx as f32 / denom);
        out.push(Line::from(vec![
            Span::styled(
                format!("  {} ", pad_or_clip(lbl, lbl_w)),
                Style::default().fg(pal.text),
            ),
            Span::styled("█".repeat(filled.max(1)), Style::default().fg(fg)),
            Span::styled(
                "░".repeat(bar_w.saturating_sub(filled.max(1))),
                Style::default().fg(pal.border),
            ),
            Span::styled(format!(" {val:.2}"), Style::default().fg(pal.muted)),
        ]));
    }
    out
}

/// Generate a crisp dark-themed SVG bar or line chart for native Sixel/Kitty rendering.
pub(crate) fn chart_to_svg(code: &str) -> String {
    let chart = parse_chart(code);
    if chart.points.is_empty() {
        return mermaid_to_svg(code);
    }
    let w = 880usize;
    let h = 420usize;
    let pad_l = 72usize;
    let pad_r = 36usize;
    let pad_t = 58usize;
    let pad_b = 76usize;
    let plot_w = w - pad_l - pad_r;
    let plot_h = h - pad_t - pad_b;

    let max_val = chart
        .points
        .iter()
        .map(|(_, v)| *v)
        .fold(0.0f64, f64::max)
        .max(1e-9);
    let min_val = chart
        .points
        .iter()
        .map(|(_, v)| *v)
        .fold(0.0f64, f64::min)
        .min(0.0);
    let span = (max_val - min_val).max(1e-9);

    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<rect width="100%" height="100%" fill="#16171b"/>
<text x="440" y="34" fill="#e9e6dd" font-family="sans-serif" font-size="18" font-weight="700" text-anchor="middle">{}</text>
"##,
        esc_xml(&chart.title)
    );

    // Horizontal gridlines
    for step in 0..=4 {
        let frac = step as f64 / 4.0;
        let y = pad_t as f64 + plot_h as f64 * (1.0 - frac);
        let tick_val = min_val + span * frac;
        svg.push_str(&format!(
            r##"<line x1="{pad_l}" y1="{y:.1}" x2="{}" y2="{y:.1}" stroke="#2b2e38" stroke-width="1"/>
<text x="{}" y="{:.1}" fill="#8b90a0" font-family="monospace" font-size="11" text-anchor="end">{tick_val:.1}</text>
"##,
            w - pad_r,
            pad_l - 8,
            y + 4.0
        ));
    }

    let n = chart.points.len().max(1);
    let colors = [
        "#ff6556", "#3fbdb6", "#e09b52", "#7aa2f7", "#bb9af7", "#9ece6a",
    ];

    if chart.is_line && n >= 2 {
        let mut path_d = String::new();
        for (i, (lbl, val)) in chart.points.iter().enumerate() {
            let x = pad_l as f64 + (i as f64 / (n - 1) as f64) * plot_w as f64;
            let y = pad_t as f64 + plot_h as f64 * (1.0 - (*val - min_val) / span);
            if i == 0 {
                path_d.push_str(&format!("M {x:.1} {y:.1}"));
            } else {
                path_d.push_str(&format!(" L {x:.1} {y:.1}"));
            }
            svg.push_str(&format!(
                r##"<circle cx="{x:.1}" cy="{y:.1}" r="5" fill="#ff6556" stroke="#16171b" stroke-width="2"/>
<text x="{x:.1}" y="{:.1}" fill="#e9e6dd" font-family="sans-serif" font-size="11" text-anchor="middle">{val:.1}</text>
<text x="{x:.1}" y="{}" fill="#a9aebc" font-family="sans-serif" font-size="11" text-anchor="middle">{}</text>
"##,
                y - 10.0,
                h - pad_b + 24,
                esc_xml(&lbl.chars().take(12).collect::<String>())
            ));
        }
        svg.push_str(&format!(
            r##"<path d="{path_d}" fill="none" stroke="#3fbdb6" stroke-width="3"/>
"##
        ));
    } else {
        let slot = plot_w as f64 / n as f64;
        let bar_w = (slot * 0.64).clamp(12.0, 72.0);
        let zero_y = pad_t as f64 + plot_h as f64 * (1.0 - (0.0 - min_val) / span);
        for (i, (lbl, val)) in chart.points.iter().enumerate() {
            let cx = pad_l as f64 + (i as f64 + 0.5) * slot;
            let vy = pad_t as f64 + plot_h as f64 * (1.0 - (*val - min_val) / span);
            let top = vy.min(zero_y);
            let bh = (vy - zero_y).abs().max(2.0);
            let color = colors[i % colors.len()];
            svg.push_str(&format!(
                r##"<rect x="{:.1}" y="{top:.1}" width="{bar_w:.1}" height="{bh:.1}" rx="4" fill="{color}"/>
<text x="{cx:.1}" y="{:.1}" fill="#e9e6dd" font-family="sans-serif" font-size="11" text-anchor="middle">{val:.1}</text>
<text x="{cx:.1}" y="{}" fill="#a9aebc" font-family="sans-serif" font-size="11" text-anchor="middle">{}</text>
"##,
                cx - bar_w / 2.0,
                top - 7.0,
                h - pad_b + 24,
                esc_xml(&lbl.chars().take(12).collect::<String>())
            ));
        }
    }

    svg.push_str("</svg>");
    svg
}

// ---------------------------------------------------------------------------
// LaTeX Math Pretty-Printer (Unicode + Crisp Serif SVG)
// ---------------------------------------------------------------------------

/// Convert common LaTeX math expressions into clean Unicode mathematical notation.
pub(crate) fn latex_to_unicode(raw: &str) -> String {
    let mut s = raw
        .trim()
        .trim_start_matches("$$")
        .trim_end_matches("$$")
        .trim()
        .to_string();

    // Expand simple `\frac{a}{b}` -> `(a)/(b)` and `\sqrt{x}` -> `√(x)`
    for _ in 0..8 {
        if let Some(pos) = s.find("\\frac{") {
            let after = &s[pos + 6..];
            if let Some((num, rest)) = take_brace_group(after) {
                if let Some(after_den) = rest.strip_prefix('{') {
                    if let Some((den, tail)) = take_brace_group(after_den) {
                        let repl = format!("({num})/({den})");
                        s = format!("{}{repl}{tail}", &s[..pos]);
                        continue;
                    }
                }
            }
        }
        if let Some(pos) = s.find("\\sqrt{") {
            let after = &s[pos + 6..];
            if let Some((inner, tail)) = take_brace_group(after) {
                s = format!("{}√({inner}){tail}", &s[..pos]);
                continue;
            }
        }
        break;
    }

    let replacements: &[(&str, &str)] = &[
        ("\\alpha", "α"),
        ("\\beta", "β"),
        ("\\gamma", "γ"),
        ("\\delta", "δ"),
        ("\\epsilon", "ε"),
        ("\\varepsilon", "ε"),
        ("\\zeta", "ζ"),
        ("\\eta", "η"),
        ("\\theta", "θ"),
        ("\\lambda", "λ"),
        ("\\mu", "μ"),
        ("\\nu", "ν"),
        ("\\xi", "ξ"),
        ("\\pi", "π"),
        ("\\rho", "ρ"),
        ("\\sigma", "σ"),
        ("\\tau", "τ"),
        ("\\phi", "φ"),
        ("\\varphi", "φ"),
        ("\\chi", "χ"),
        ("\\psi", "ψ"),
        ("\\omega", "ω"),
        ("\\Gamma", "Γ"),
        ("\\Delta", "Δ"),
        ("\\Theta", "Θ"),
        ("\\Lambda", "Λ"),
        ("\\Pi", "Π"),
        ("\\Sigma", "Σ"),
        ("\\Phi", "Φ"),
        ("\\Psi", "Ψ"),
        ("\\Omega", "Ω"),
        ("\\sum", "∑"),
        ("\\prod", "∏"),
        ("\\int", "∫"),
        ("\\oint", "∮"),
        ("\\infty", "∞"),
        ("\\partial", "∂"),
        ("\\nabla", "∇"),
        ("\\approx", "≈"),
        ("\\equiv", "≡"),
        ("\\neq", "≠"),
        ("\\ne", "≠"),
        ("\\leq", "≤"),
        ("\\le", "≤"),
        ("\\geq", "≥"),
        ("\\ge", "≥"),
        ("\\pm", "±"),
        ("\\mp", "∓"),
        ("\\times", "×"),
        ("\\cdot", "·"),
        ("\\div", "÷"),
        ("\\Rightarrow", "⇒"),
        ("\\Leftarrow", "⇐"),
        ("\\Leftrightarrow", "⇔"),
        ("\\rightarrow", "→"),
        ("\\leftarrow", "←"),
        ("\\to", "→"),
        ("\\mapsto", "↦"),
        ("\\in", "∈"),
        ("\\notin", "∉"),
        ("\\subset", "⊂"),
        ("\\subseteq", "⊆"),
        ("\\cup", "∪"),
        ("\\cap", "∩"),
        ("\\forall", "∀"),
        ("\\exists", "∃"),
        ("\\emptyset", "∅"),
        ("\\mathbb{R}", "ℝ"),
        ("\\mathbb{N}", "ℕ"),
        ("\\mathbb{Z}", "ℤ"),
        ("\\mathbb{C}", "ℂ"),
        ("\\mathbb{E}", "𝔼"),
        ("\\left", ""),
        ("\\right", ""),
        ("\\,", " "),
        ("\\;", " "),
        ("\\quad", "  "),
    ];
    for &(from, to) in replacements {
        s = s.replace(from, to);
    }

    // Apply superscripts/subscripts for single chars or short `{...}` groups
    apply_scripts(&s)
}

fn take_brace_group(s: &str) -> Option<(String, &str)> {
    let mut depth = 1usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((s[..idx].to_string(), &s[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn sup_char(ch: char) -> Option<char> {
    match ch {
        '0' => Some('⁰'),
        '1' => Some('¹'),
        '2' => Some('²'),
        '3' => Some('³'),
        '4' => Some('⁴'),
        '5' => Some('⁵'),
        '6' => Some('⁶'),
        '7' => Some('⁷'),
        '8' => Some('⁸'),
        '9' => Some('⁹'),
        '+' => Some('⁺'),
        '-' => Some('⁻'),
        '=' => Some('⁼'),
        '(' => Some('⁽'),
        ')' => Some('⁾'),
        'n' => Some('ⁿ'),
        'i' => Some('ⁱ'),
        'T' => Some('ᵀ'),
        _ => None,
    }
}

fn sub_char(ch: char) -> Option<char> {
    match ch {
        '0' => Some('₀'),
        '1' => Some('₁'),
        '2' => Some('₂'),
        '3' => Some('₃'),
        '4' => Some('₄'),
        '5' => Some('₅'),
        '6' => Some('₆'),
        '7' => Some('₇'),
        '8' => Some('₈'),
        '9' => Some('₉'),
        '+' => Some('₊'),
        '-' => Some('₋'),
        '=' => Some('₌'),
        '(' => Some('₍'),
        ')' => Some('₎'),
        'i' => Some('ᵢ'),
        'j' => Some('ⱼ'),
        'k' => Some('ₖ'),
        'n' => Some('ₙ'),
        'x' => Some('ₓ'),
        _ => None,
    }
}

fn apply_scripts(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if (chars[i] == '^' || chars[i] == '_') && i + 1 < chars.len() {
            let is_sup = chars[i] == '^';
            if chars[i + 1] == '{' {
                let mut end = i + 2;
                while end < chars.len() && chars[end] != '}' {
                    end += 1;
                }
                if end < chars.len() {
                    let group = &chars[i + 2..end];
                    let mapped: Option<String> = group
                        .iter()
                        .map(|&c| if is_sup { sup_char(c) } else { sub_char(c) })
                        .collect();
                    if let Some(m) = mapped {
                        out.push_str(&m);
                        i = end + 1;
                        continue;
                    }
                }
            } else if let Some(m) = if is_sup {
                sup_char(chars[i + 1])
            } else {
                sub_char(chars[i + 1])
            } {
                out.push(m);
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub(crate) fn render_math_unicode(code: &str, pal: Palette) -> Vec<Line<'static>> {
    let pretty = latex_to_unicode(code);
    pretty
        .lines()
        .map(|l| {
            Line::from(vec![
                Span::styled("  ", Style::default()),
                Span::styled(
                    sanitize_single_line(l),
                    Style::default()
                        .fg(pal.accent)
                        .add_modifier(Modifier::BOLD | Modifier::ITALIC),
                ),
            ])
        })
        .collect()
}

pub(crate) fn math_to_svg(code: &str) -> String {
    let pretty = latex_to_unicode(code);
    let lines: Vec<&str> = pretty.lines().take(20).collect();
    let max_len = lines.iter().map(|l| l.chars().count()).max().unwrap_or(16);
    let w = (max_len * 16 + 72).clamp(420, 1200);
    let h = (lines.len() * 38 + 52).clamp(110, 800);
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<rect width="100%" height="100%" fill="#16171b"/>
<rect x="10" y="10" width="{}" height="{}" rx="10" fill="#1e2026" stroke="#3fbdb6" stroke-width="1.5"/>
"##,
        w - 20,
        h - 20
    );
    for (idx, line) in lines.iter().enumerate() {
        let y = 52 + idx * 38;
        svg.push_str(&format!(
            r##"<text x="{}" y="{y}" fill="#f0ece3" font-family="serif" font-style="italic" font-size="24" text-anchor="middle">{}</text>
"##,
            w / 2,
            esc_xml(line)
        ));
    }
    svg.push_str("</svg>");
    svg
}
