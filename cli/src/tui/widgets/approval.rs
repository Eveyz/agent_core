use crate::tui::state::{APPROVAL_CHOICES, AppState};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget, Wrap},
};

const TOOL_COLOR: Color = Color::Rgb(86, 182, 194);
const CODE_BG: Color = Color::Rgb(22, 24, 29);
const WARN_COLOR: Color = Color::Rgb(229, 192, 123);
const DANGER_COLOR: Color = Color::Rgb(224, 108, 117);
const ADD_COLOR: Color = Color::Rgb(152, 195, 121);
const MUTED: Color = Color::Rgb(128, 136, 150);

fn centered_responsive(screen: Rect) -> Rect {
    let width = ((screen.width as u32 * 84) / 100)
        .clamp(48, 104)
        .min(screen.width.saturating_sub(2) as u32) as u16;
    let height = ((screen.height as u32 * 80) / 100)
        .clamp(16, 36)
        .min(screen.height.saturating_sub(2) as u32) as u16;
    let popup = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(screen.height.saturating_sub(height) / 2),
            Constraint::Length(height),
            Constraint::Min(0),
        ])
        .split(screen);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(screen.width.saturating_sub(width) / 2),
            Constraint::Length(width),
            Constraint::Min(0),
        ])
        .split(popup[1])[1]
}

fn danger_color(level: &str) -> Color {
    match level.to_ascii_lowercase().as_str() {
        "destructive" => DANGER_COLOR,
        "system" => Color::Rgb(209, 154, 102),
        "network" => Color::Rgb(97, 175, 239),
        "readwrite" => WARN_COLOR,
        _ => ADD_COLOR,
    }
}

fn render_tool_preview(tool_name: &str, tool_input: &serde_json::Value) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    match tool_name {
        "shell" | "bash" => {
            if let Some(cwd) = tool_input
                .get("working_dir")
                .or_else(|| tool_input.get("cwd"))
                .and_then(|v| v.as_str())
            {
                out.push(Line::from(vec![
                    Span::styled("cwd: ", Style::default().fg(MUTED)),
                    Span::styled(cwd.to_string(), Style::default().fg(Color::White)),
                ]));
            }
            if let Some(cmd) = tool_input.get("command").and_then(|v| v.as_str()) {
                for (idx, line) in cmd.lines().enumerate() {
                    let prefix = if idx == 0 { "$ " } else { "  " };
                    out.push(Line::from(vec![
                        Span::styled(prefix, Style::default().fg(ADD_COLOR)),
                        Span::styled(
                            line.to_string(),
                            Style::default()
                                .fg(Color::White)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]));
                }
                return out;
            }
        }
        "edit" => {
            if let Some(path) = tool_input
                .get("file_path")
                .or_else(|| tool_input.get("path"))
                .and_then(|v| v.as_str())
            {
                out.push(Line::from(vec![
                    Span::styled("file: ", Style::default().fg(MUTED)),
                    Span::styled(
                        path.to_string(),
                        Style::default().fg(TOOL_COLOR).add_modifier(Modifier::BOLD),
                    ),
                ]));
            }
            if let Some(old_str) = tool_input.get("old_string").and_then(|v| v.as_str()) {
                for line in old_str.lines().take(24) {
                    out.push(Line::from(Span::styled(
                        format!("- {line}"),
                        Style::default().fg(DANGER_COLOR),
                    )));
                }
            }
            if let Some(new_str) = tool_input.get("new_string").and_then(|v| v.as_str()) {
                for line in new_str.lines().take(24) {
                    out.push(Line::from(Span::styled(
                        format!("+ {line}"),
                        Style::default().fg(ADD_COLOR),
                    )));
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        "write_file" | "write_to_file" => {
            if let Some(path) = tool_input
                .get("path")
                .or_else(|| tool_input.get("file_path"))
                .and_then(|v| v.as_str())
            {
                out.push(Line::from(vec![
                    Span::styled("file: ", Style::default().fg(MUTED)),
                    Span::styled(path.to_string(), Style::default().fg(TOOL_COLOR)),
                ]));
            }
            if let Some(content) = tool_input.get("content").and_then(|v| v.as_str()) {
                let total = content.lines().count();
                for line in content.lines().take(20) {
                    out.push(Line::from(Span::styled(
                        format!("+ {line}"),
                        Style::default().fg(ADD_COLOR),
                    )));
                }
                if total > 20 {
                    out.push(Line::from(Span::styled(
                        format!("… ({} more lines)", total - 20),
                        Style::default().fg(MUTED),
                    )));
                }
                return out;
            }
        }
        "webfetch" => {
            if let Some(url) = tool_input.get("url").and_then(|v| v.as_str()) {
                out.push(Line::from(vec![
                    Span::styled("GET ", Style::default().fg(Color::Rgb(97, 175, 239))),
                    Span::styled(url.to_string(), Style::default().fg(Color::White)),
                ]));
                return out;
            }
        }
        _ => {}
    }

    let args =
        serde_json::to_string_pretty(tool_input).unwrap_or_else(|_| tool_input.to_string());
    for l in args.lines().take(32) {
        out.push(Line::from(Span::styled(
            l.to_string(),
            Style::default().fg(MUTED),
        )));
    }
    out
}

pub struct ApprovalModal<'a> {
    state: &'a AppState,
}

impl<'a> ApprovalModal<'a> {
    pub fn new(state: &'a AppState) -> Self {
        Self { state }
    }
}

impl<'a> Widget for ApprovalModal<'a> {
    fn render(self, screen: Rect, buf: &mut Buffer) {
        let (
            tool_name,
            tool_input,
            danger_level,
            explanation,
            suggested_prefix_rule,
            suggested_exact_rule,
            risk_flags,
            selected,
            scroll,
            use_prefix,
            feedback_mode,
            feedback_input,
            subagent_id,
        ) = match &self.state.modal {
            crate::tui::state::ModalState::Approval {
                tool_name,
                tool_input,
                danger_level,
                explanation,
                suggested_prefix_rule,
                suggested_exact_rule,
                risk_flags,
                selected,
                scroll,
                use_prefix,
                feedback_mode,
                feedback_input,
                subagent_id,
                ..
            } => (
                tool_name,
                tool_input,
                danger_level,
                explanation,
                suggested_prefix_rule,
                suggested_exact_rule,
                risk_flags,
                *selected,
                *scroll,
                *use_prefix,
                *feedback_mode,
                feedback_input,
                subagent_id,
            ),
            _ => return,
        };

        let area = centered_responsive(screen);
        Clear.render(area, buf);

        let accent = danger_color(danger_level);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(accent))
            .title(Span::styled(
                format!(" Approval Required [{danger_level}] "),
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ))
            .style(Style::default().bg(CODE_BG));
        let inner = block.inner(area);
        block.render(area, buf);

        let footer_height = if feedback_mode { 5 } else { 10 };
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(4),
                Constraint::Length(footer_height),
            ])
            .split(inner);

        // 1. Header: tool name + subagent + risk flags + explanation
        let mut header_spans = vec![
            Span::styled("Tool: ", Style::default().fg(MUTED)),
            Span::styled(
                tool_name.clone(),
                Style::default().fg(TOOL_COLOR).add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(sid) = subagent_id {
            header_spans.push(Span::styled(
                format!("  [subagent: {}]", &sid[..sid.len().min(8)]),
                Style::default().fg(WARN_COLOR),
            ));
        }
        for flag in risk_flags.iter().take(4) {
            header_spans.push(Span::raw(" "));
            header_spans.push(Span::styled(
                format!("#{flag}"),
                Style::default().fg(DANGER_COLOR),
            ));
        }
        let header_lines = vec![
            Line::from(header_spans),
            Line::from(Span::styled(
                explanation.clone(),
                Style::default().fg(Color::White),
            )),
        ];
        Paragraph::new(Text::from(header_lines))
            .wrap(Wrap { trim: false })
            .render(chunks[0], buf);

        // 2. Scrollable tool-specific preview (diff / shell / write / JSON)
        let preview_lines = render_tool_preview(tool_name, tool_input);
        let preview_block = Block::default()
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_style(Style::default().fg(Color::Rgb(56, 62, 74)));
        Paragraph::new(Text::from(preview_lines))
            .block(preview_block)
            .scroll((scroll as u16, 0))
            .wrap(Wrap { trim: false })
            .render(chunks[1], buf);

        // 3. Footer: either inline feedback editor or rule preview + choices
        if feedback_mode {
            let fb_lines = vec![
                Line::from(Span::styled(
                    "Tell the agent what to do instead (Deny with feedback):",
                    Style::default().fg(WARN_COLOR).add_modifier(Modifier::BOLD),
                )),
                Line::from(vec![
                    Span::styled("> ", Style::default().fg(TOOL_COLOR)),
                    Span::styled(
                        format!("{feedback_input}▌"),
                        Style::default().fg(Color::White),
                    ),
                ]),
                Line::raw(""),
                Line::from(Span::styled(
                    " Enter send guidance   Esc back to choices ",
                    Style::default().fg(MUTED),
                )),
            ];
            Paragraph::new(Text::from(fb_lines)).render(chunks[2], buf);
        } else {
            let mut footer_lines = Vec::new();
            let active_rule = if use_prefix {
                suggested_prefix_rule.as_deref().or(suggested_exact_rule.as_deref())
            } else {
                suggested_exact_rule.as_deref()
            };
            if let Some(rule) = active_rule {
                let mode_tag = if use_prefix { "PREFIX" } else { "EXACT" };
                footer_lines.push(Line::from(vec![
                    Span::styled("Rule ", Style::default().fg(MUTED)),
                    Span::styled(
                        format!("[{mode_tag}] "),
                        Style::default().fg(WARN_COLOR).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(rule.to_string(), Style::default().fg(TOOL_COLOR)),
                ]));
            }
            for (i, (key, label)) in APPROVAL_CHOICES.iter().enumerate() {
                let prefix = if i == selected { "▶ " } else { "  " };
                let style = if i == selected {
                    Style::default()
                        .fg(Color::Black)
                        .bg(TOOL_COLOR)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                footer_lines.push(Line::from(Span::styled(
                    format!("{prefix}{key}. {label}"),
                    style,
                )));
            }
            let prefix_hint = if suggested_prefix_rule.is_some()
                && !danger_level.eq_ignore_ascii_case("destructive")
            {
                "  p toggle prefix"
            } else {
                ""
            };
            footer_lines.push(Line::from(Span::styled(
                format!(" ↑↓/1-6 select  Enter confirm  f feedback  j/k scroll{prefix_hint}  Esc deny"),
                Style::default().fg(MUTED),
            )));
            Paragraph::new(Text::from(footer_lines)).render(chunks[2], buf);
        }
    }
}
