//! Drawing: the OpenCode-style dark palette (Focus Code brand), the
//! frame layout, and the widgets.
//! The team and spawned-agent panels share [`draw_agent_card`].

use super::state::{wrap_n, App, EntryKind, MissionPicker, PendingEdit, SessionsOverlay, TeamPhase, TeamStatus};
use crate::commands::{builtins, help_text};
use ratatui::{
    prelude::*,
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};

// ---- OpenCode-style dark palette (Focus Code brand) ----
/// Page background: near-black.
const OC_BG: Color = Color::Rgb(0x0a, 0x0a, 0x0a);
/// Bar / panel / input background.
const OC_SURFACE: Color = Color::Rgb(0x14, 0x14, 0x14);
/// Panel borders.
const OC_BORDER: Color = Color::Rgb(0x2a, 0x2a, 0x2a);
/// Main text.
const OC_FG: Color = Color::Rgb(0xee, 0xee, 0xee);
/// Dimmed text: thinking, placeholders, footer hints.
const OC_MUTED: Color = Color::Rgb(0x80, 0x80, 0x80);
/// Secondary text: system notes, model name.
const OC_SECONDARY: Color = Color::Rgb(0x9e, 0x9e, 0x9e);
/// Orange accent: brand chip, user lines, focused input border,
/// palette selection (OpenCode's accent family).
const OC_ACCENT: Color = Color::Rgb(0xfa, 0xb2, 0x83);
/// Near-black text used ON accent fills.
const OC_INK: Color = Color::Rgb(0x0a, 0x0a, 0x0a);
/// Tool lines.
const OC_AI: Color = Color::Rgb(0x6e, 0x6e, 0x6e);
const OC_SUCCESS: Color = Color::Rgb(0x5f, 0xd6, 0x8a);
const OC_ERROR: Color = Color::Rgb(0xf8, 0x71, 0x71);
const OC_WARNING: Color = Color::Rgb(0xf5, 0xc5, 0x42);
/// Per-agent accents for team cards (existing palette only).
const TEAM_ACCENTS: [Color; 4] = [OC_ACCENT, OC_SECONDARY, OC_WARNING, OC_AI];
/// Fixed team-panel height: outer borders + 6-row cards.
const TEAM_H: u16 = 8;
pub fn draw(f: &mut Frame, app: &App) {
    // OpenCode-dark page background behind everything.
    f.render_widget(Block::default().style(Style::default().bg(OC_BG)), f.area());
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3), Constraint::Length(3), Constraint::Length(1)])
        .split(f.area());

    draw_header(f, app, chunks[0]);
    let transcript_area = draw_panels(f, app, chunks[1]);
    draw_transcript(f, app, transcript_area);
    draw_input(f, app, chunks[2]);
    draw_palette(f, app, chunks[2]);
    draw_footer(f, app, chunks[3]);

    // Approval overlay — centered box on top (rendered last = on top).
    // B-15: the overlays below are skipped while one that gets the keys
    // first (state.rs `on_key`) is open, so nothing ever covers it.
    draw_approval(f, app);

    let covered = app.approval.is_some() || app.pending_edit.is_some();
    if let Some(mp) = app.mission_picker.as_ref().filter(|_| !covered) {
        draw_mission_picker(f, mp);
    }
    // M3: inline-edit diff preview overlay (B-15: never over an approval).
    if let Some(pe) = app.pending_edit.as_ref().filter(|_| app.approval.is_none()) {
        draw_edit_preview(f, app, pe);
    }
    if app.help && !covered && app.mission_picker.is_none() && app.sessions.is_none() {
        draw_help(f, app);
    }
    if let Some(ov) = app.sessions.as_ref().filter(|_| !covered && app.mission_picker.is_none()) {
        draw_sessions(f, ov);
    }
}

/// Header — OpenCode style: dark surface bar, orange Focus Code
/// wordmark chip on the left, model + connection status on the right.
/// Busy spinner: while busy the loop ticks and redraws every 100 ms (T-062).
fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    const SPIN: [&str; 4] = ["◐", "◓", "◑", "◒"];
    let status =
        if app.busy { format!("{} working", SPIN[app.tick as usize % SPIN.len()]) } else { "ready".to_string() };
    // T-100: a short id; the full one pushed the api status off narrow
    // terminals.
    let session = app.session_id.as_deref().map_or("-", short_session_id);
    let api = match app.api {
        Some((true, ms)) => Span::styled(format!("api ok {ms}ms"), Style::default().fg(OC_SUCCESS)),
        Some((false, _)) if !app.api_label.is_empty() => {
            Span::styled(format!("api: {}", app.api_label.to_lowercase()), Style::default().fg(OC_ERROR))
        }
        Some((false, _)) => Span::styled("api DOWN", Style::default().fg(OC_ERROR)),
        None => Span::styled("api …", Style::default().fg(OC_MUTED)),
    };
    let sep = || Span::styled(" │ ", Style::default().fg(OC_BORDER));
    // Left: who/where/state. Right: connection and model facts, right-aligned
    // so the bar reads as a status strip instead of a word pile.
    let mut left = vec![
        Span::styled(" Focus Code ", Style::default().fg(OC_INK).bg(OC_ACCENT).add_modifier(Modifier::BOLD)),
        sep(),
        Span::styled(format!("session {session}"), Style::default().fg(OC_MUTED)),
        sep(),
        Span::styled(format!("mode {}", app.mode.as_str()), Style::default().fg(OC_MUTED)),
        sep(),
        Span::styled(status, Style::default().fg(if app.busy { OC_WARNING } else { OC_SUCCESS })),
    ];
    if app.turbo {
        left.push(sep());
        left.push(Span::styled(" TURBO ", Style::default().fg(OC_INK).bg(OC_WARNING).add_modifier(Modifier::BOLD)));
    }
    let mut right: Vec<Span> = Vec::new();
    if let Some(m) = &app.model {
        right.push(Span::styled(format!("model {m}"), Style::default().fg(OC_SECONDARY)));
        right.push(sep());
    }
    right.push(api);
    if let Some((added, deleted, hints)) = app.stats {
        right.push(sep());
        right.push(Span::styled(
            format!("debt +{added} −{deleted} · {hints} hint(s)"),
            Style::default().fg(OC_SECONDARY),
        ));
    }
    // B-35: terminal columns, not characters.
    let right_w = right.iter().map(|s| s.width()).sum::<usize>().min(u16::MAX as usize) as u16;
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(0), Constraint::Length(right_w)])
        .split(area);
    f.render_widget(Paragraph::new(Line::from(left)).style(Style::default().bg(OC_SURFACE)), cols[0]);
    f.render_widget(Paragraph::new(Line::from(right)).style(Style::default().bg(OC_SURFACE)), cols[1]);
}

/// Live panels above the transcript: team cards and/or spawned-agent
/// cards (the transcript below doubles as the activity log). The agents
/// panel wins contested space. Returns the area left for the transcript.
fn draw_panels(f: &mut Frame, app: &App, area: Rect) -> Rect {
    let show_agents = !app.agents.is_empty() && area.height >= TEAM_H + 6;
    let show_team = app.team.is_some() && area.height >= TEAM_H + 6 + if show_agents { TEAM_H } else { 0 };
    if show_team || show_agents {
        let mut cons: Vec<Constraint> = Vec::new();
        if show_team {
            cons.push(Constraint::Length(TEAM_H));
        }
        if show_agents {
            cons.push(Constraint::Length(TEAM_H));
        }
        cons.push(Constraint::Min(3));
        let parts = Layout::default().direction(Direction::Vertical).constraints(cons).split(area);
        let mut i = 0;
        if show_team {
            draw_team(f, app, parts[i]);
            i += 1;
        }
        if show_agents {
            draw_agents(f, app, parts[i]);
            i += 1;
        }
        parts[i]
    } else {
        area
    }
}

/// The transcript: one styled row per line, scrolled in screen rows.
fn draw_transcript(f: &mut Frame, app: &App, transcript_area: Rect) {
    let mut lines: Vec<Line> = Vec::new();
    for e in &app.entries {
        let style = match e.kind {
            EntryKind::User => Style::default().fg(OC_ACCENT).add_modifier(Modifier::BOLD),
            EntryKind::Assistant => Style::default().fg(OC_FG),
            EntryKind::Thinking => Style::default().fg(OC_MUTED).add_modifier(Modifier::ITALIC),
            EntryKind::Tool => Style::default().fg(OC_AI),
            EntryKind::System => Style::default().fg(OC_SECONDARY),
            EntryKind::Error => Style::default().fg(OC_ERROR).add_modifier(Modifier::BOLD),
        };
        // Uniform 2-space gutter; user turns get a `›` marker in it.
        let marker = if e.kind == EntryKind::User { "› " } else { "  " };
        for l in e.text.lines() {
            lines.push(Line::from(format!("{marker}{l}")).style(style));
        }
    }
    // B-14: scroll by screen rows AFTER wrapping. Counting logical lines
    // hid the newest output whenever long lines wrapped onto several rows.
    let inner_w = transcript_area.width.saturating_sub(2);
    let view_h = transcript_area.height.saturating_sub(2) as usize;
    let paragraph = Paragraph::new(lines).style(Style::default().bg(OC_BG)).wrap(Wrap { trim: false });
    let total = paragraph.line_count(inner_w); // rows; no block set yet
    let max_scroll = total.saturating_sub(view_h);
    app.scroll_max.set(max_scroll.min(u16::MAX as usize) as u16);
    let up = (app.scroll as usize).min(max_scroll);
    let top = max_scroll - up; // first row shown
                               // The title counts the scrollback so nobody wonders where the rest went.
    let title = if top > 0 { format!(" transcript · ↑{top} earlier ") } else { " transcript ".to_string() };
    let transcript = paragraph
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(OC_BORDER))
                .title(title),
        )
        .scroll((top.min(u16::MAX as usize) as u16, 0));
    f.render_widget(transcript, transcript_area);
}

/// The message box, with the terminal cursor placed in it when idle.
fn draw_input(f: &mut Frame, app: &App, area: Rect) {
    let placeholder = if app.busy {
        " working — Esc stops, input queued until ready"
    } else {
        " Ask anything…  (/ commands · /free models · /pack packs)"
    };
    // B-35: show the slice around the cursor, measured in terminal columns.
    let input_w = area.width.saturating_sub(2) as usize;
    let (input_text, cursor_col) = if app.input.is_empty() {
        (placeholder.to_string(), 0)
    } else {
        super::state::input_view(&app.input, app.cursor, input_w)
    };
    let input =
        Paragraph::new(Span::styled(input_text, Style::default().fg(if app.input.is_empty() { OC_AI } else { OC_FG })))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(if app.busy { OC_BORDER } else { OC_ACCENT }))
                    .style(Style::default().bg(OC_SURFACE))
                    .title(" Focus Code "),
            );
    f.render_widget(input, area);
    if !app.busy {
        let x = area.x + 1 + cursor_col.min(u16::MAX as usize) as u16;
        let y = area.y + 1;
        if x < area.right().saturating_sub(1) {
            f.set_cursor_position((x, y));
        }
    }
}

/// M6: command palette — floats directly above the input box (`input`).
fn draw_palette(f: &mut Frame, app: &App, input: Rect) {
    let Some(pal) = &app.palette else { return };
    let want = pal.matches.len() as u16 + 2;
    let h = want.min(input.y.saturating_sub(1));
    if h >= 3 {
        let area = Rect { x: input.x, y: input.y - h, width: input.width.min(64), height: h };
        f.render_widget(Clear, area);
        let mut lines: Vec<Line> = Vec::new();
        // B-41: scroll the list so the selected row is always drawn.
        let rows = h as usize - 2;
        let first = pal.sel.saturating_sub(rows.saturating_sub(1));
        for (i, &idx) in pal.matches.iter().enumerate().skip(first).take(rows) {
            let b = &builtins()[idx];
            let sel = i == pal.sel;
            lines.push(Line::from(format!(" {:<26} {}", b.usage(), b.help)).style(if sel {
                Style::default().fg(OC_INK).bg(OC_ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(OC_FG)
            }));
        }
        let block = Paragraph::new(lines).style(Style::default().bg(OC_SURFACE)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(OC_BORDER))
                .title(" commands "),
        );
        f.render_widget(block, area);
    }
}

/// Footer hint — inverted accent bar when action is required.
fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let (hint, attention) = if app.approval.is_some() {
        (" APPROVAL NEEDED: [y] once  [a] always  [n/Esc] deny ", true)
    } else if app.pending_edit.is_some() {
        (" EDIT PREVIEW: [y] apply  [n/Esc] reject ", true)
    } else if app.mission_picker.is_some() {
        (" ↑↓ mission   ←→ effort   Enter run   Esc cancel ", false)
    } else if app.sessions.is_some() {
        (" ↑↓ select   Enter switch   Esc close ", false)
    } else if app.help {
        (" ↑↓ scroll   any other key closes ", false)
    } else if app.palette.is_some() {
        (" ↑↓ select   Tab complete   Enter run   Esc dismiss ", false)
    } else {
        (" Enter send · / commands · /free · /pack · /reset · F1 help · ↑↓ scroll · getfocuscode.xyz ", false)
    };
    let footer = Paragraph::new(hint).style(if attention {
        Style::default().fg(OC_INK).bg(OC_ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(OC_MUTED).bg(OC_SURFACE)
    });
    f.render_widget(footer, area);
}

/// Mission picker overlay — missions dialog layout:
/// mission list with the chosen one checked, effort row underneath.
fn draw_mission_picker(f: &mut Frame, mp: &MissionPicker) {
    let area = centered_rect(60, 45, f.area());
    f.render_widget(Clear, area);
    let mut lines: Vec<Line> =
        vec![Line::from("Missions").style(Style::default().fg(OC_FG).add_modifier(Modifier::BOLD)), Line::from("")];
    for (i, k) in crate::mission::MissionKind::all().iter().enumerate() {
        let checked = if i == mp.kind_idx { "✓" } else { " " };
        lines.push(Line::from(format!("  {checked} {}", k.label())).style(if i == mp.kind_idx {
            Style::default().fg(OC_ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(OC_FG)
        }));
    }
    lines.push(Line::from(""));
    lines.push(Line::from("Mission effort").style(Style::default().fg(OC_FG).add_modifier(Modifier::BOLD)));
    let row: Vec<Span> = crate::mission::Effort::all()
        .iter()
        .enumerate()
        .flat_map(|(i, e)| {
            let sel = i == mp.effort_idx;
            let mut v = vec![Span::styled(
                format!(" {} ", e.label()),
                if sel {
                    Style::default().fg(OC_INK).bg(OC_ACCENT).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(OC_MUTED)
                },
            )];
            if i + 1 < crate::mission::Effort::all().len() {
                v.push(Span::styled("·", Style::default().fg(OC_BORDER)));
            }
            v
        })
        .collect();
    lines.push(Line::from(row));
    lines.push(Line::from(""));
    lines
        .push(Line::from("[↑↓] mission  [←→] effort  [Enter] run  [Esc] cancel").style(Style::default().fg(OC_ACCENT)));
    let block = Paragraph::new(lines)
        .style(Style::default().bg(OC_SURFACE))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(OC_BORDER))
                .title(" mission "),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(block, area);
}

/// M3: inline-edit diff preview overlay.
fn draw_edit_preview(f: &mut Frame, app: &App, pe: &PendingEdit) {
    let area = centered_rect(80, 70, f.area());
    f.render_widget(Clear, area);
    let mut lines: Vec<Line> = vec![
        Line::from(format!(" edit {}  (first change at line {})", pe.path, pe.line))
            .style(Style::default().fg(OC_ACCENT).add_modifier(Modifier::BOLD)),
        Line::from(""),
    ];
    for d in &pe.diff {
        let style = if d.starts_with('+') {
            Style::default().fg(OC_SUCCESS)
        } else if d.starts_with('-') {
            Style::default().fg(OC_ERROR)
        } else {
            Style::default().fg(OC_MUTED)
        };
        lines.push(Line::from(d.clone()).style(style));
    }
    // B-41: the key hint sits on the border, so a long diff that is
    // scrolled can never push it off screen. Scrolling stops at the end
    // (rows counted after wrapping, before the block is set — see B-14).
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let end = paragraph
        .line_count(area.width.saturating_sub(2))
        .saturating_sub(area.height.saturating_sub(2) as usize)
        .min(u16::MAX as usize) as u16;
    app.edit_scroll_max.set(end);
    let block = paragraph
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(OC_BORDER))
                .title(" edit preview ")
                .title_bottom(
                    Line::from(" [y] apply   [n/Esc] reject   [↑↓] scroll ").style(Style::default().fg(OC_ACCENT)),
                ),
        )
        .scroll((app.edit_scroll.min(end), 0));
    f.render_widget(block, area);
}

/// M6: `/help` reference overlay (also F1). Any key closes it.
fn draw_help(f: &mut Frame, app: &App) {
    let area = centered_rect(76, 84, f.area());
    f.render_widget(Clear, area);
    // B-41: scrollable, stopping at the end (rows counted as in B-14).
    let paragraph = Paragraph::new(help_text()).style(Style::default().bg(OC_SURFACE)).wrap(Wrap { trim: false });
    let end = paragraph
        .line_count(area.width.saturating_sub(2))
        .saturating_sub(area.height.saturating_sub(2) as usize)
        .min(u16::MAX as usize) as u16;
    app.help_scroll_max.set(end);
    let block = paragraph
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(OC_BORDER))
                .title(" help — any key to close "),
        )
        .scroll((app.help_scroll.min(end), 0));
    f.render_widget(block, area);
}

/// M6: `/sessions` browser (newest first; ↳ marks a fork of another session).
fn draw_sessions(f: &mut Frame, ov: &SessionsOverlay) {
    let area = centered_rect(72, 70, f.area());
    f.render_widget(Clear, area);
    let rows = area.height.saturating_sub(4) as usize;
    let mut lines: Vec<Line> = Vec::new();
    if ov.items.is_empty() {
        lines.push(Line::from("no sessions yet").style(Style::default().fg(OC_MUTED)));
    }
    // B-41: scroll the list so the selected session is always drawn.
    let first = ov.sel.saturating_sub(rows.max(1) - 1);
    for (i, s) in ov.items.iter().enumerate().skip(first).take(rows.max(1)) {
        let sel = i == ov.sel;
        let fork = if s.parent_id.is_some() { "↳" } else { " " };
        lines.push(
            Line::from(format!(
                " {fork} {} {}",
                truncate_str(&s.id, 20),
                // B-35: one row per session — line breaks would merge text.
                truncate_str(&s.title.replace(['\r', '\n'], " "), 44)
            ))
            .style(if sel {
                Style::default().fg(OC_INK).bg(OC_ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(OC_FG)
            }),
        );
    }
    lines.push(Line::from(""));
    lines.push(Line::from("[↑↓] select   [Enter] switch   [Esc] close").style(Style::default().fg(OC_ACCENT)));
    let block = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(OC_BORDER))
                .title(" sessions "),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(block, area);
}

/// Team panel body: header (goal + phase + verdict) with one card per
/// worker underneath. Medium cards, honest status — no fake progress bars.
fn draw_team(f: &mut Frame, app: &App, area: Rect) {
    let Some(team) = &app.team else { return };
    let mut title = format!(" team · {} · {} ", truncate_str(&team.goal, 40), team.phase.label());
    if team.phase == TeamPhase::Reviewing || team.phase == TeamPhase::Done {
        if let Some(v) = &team.verdict {
            title =
                format!(" team · {} · {} — {} ", truncate_str(&team.goal, 30), team.phase.label(), truncate_str(v, 40));
        }
    }
    let outer = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(OC_BORDER))
        .title(title);
    let inner = outer.inner(area);
    f.render_widget(outer, area);
    if inner.height < 4 || inner.width < 12 {
        return;
    }
    if team.agents.is_empty() {
        f.render_widget(Paragraph::new("spawning agents…").style(Style::default().fg(OC_MUTED)), inner);
        return;
    }
    let n = team.agents.len().min(4);
    let cards = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(vec![Constraint::Ratio(1, n as u32); n])
        .split(inner);
    for (i, card_area) in cards.iter().enumerate() {
        let a = &team.agents[i];
        let accent = TEAM_ACCENTS[i % TEAM_ACCENTS.len()];
        let (mark, border) = match a.status {
            TeamStatus::Working => ("● working", accent),
            TeamStatus::Done => ("✓ done", OC_SUCCESS),
            TeamStatus::Failed => ("✗ failed", OC_ERROR),
        };
        let w = card_area.width.saturating_sub(2) as usize;
        draw_agent_card(
            f,
            *card_area,
            accent,
            border,
            &format!("Agent {} · {}", i + 1, truncate_str(&a.title, w.saturating_sub(10).max(4))),
            mark,
            &a.task,
        );
    }
}

/// M7: spawned-subagent panel — one medium card per agent with live status,
/// shown while the spawns work in parallel. Same card style as team mode.
fn draw_agents(f: &mut Frame, app: &App, area: Rect) {
    let running = app.agents.iter().filter(|a| a.state == TeamStatus::Working).count();
    let title = if running == 0 {
        format!(" agents · {} finished ", app.agents.len())
    } else {
        format!(" agents · {running} running / {} ", app.agents.len())
    };
    let outer = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(OC_BORDER))
        .title(title);
    let inner = outer.inner(area);
    f.render_widget(outer, area);
    if inner.height < 4 || inner.width < 12 {
        return;
    }
    // The strip fits 4 cards. B-41: running agents first, then the newest
    // finished ones, so a live agent is never hidden behind old cards.
    let mut order: Vec<usize> = (0..app.agents.len()).collect();
    order.sort_by_key(|&i| {
        let a = &app.agents[i];
        (a.state != TeamStatus::Working, std::cmp::Reverse(a.started))
    });
    order.truncate(4);
    let n = order.len();
    let cards = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(vec![Constraint::Ratio(1, n as u32); n])
        .split(inner);
    for (card_area, &i) in cards.iter().zip(&order) {
        let a = &app.agents[i];
        let accent = TEAM_ACCENTS[i % TEAM_ACCENTS.len()];
        let (mark, border) = match a.state {
            TeamStatus::Working => ("● working", accent),
            TeamStatus::Done => ("✓ done", OC_SUCCESS),
            TeamStatus::Failed => ("✗ failed", OC_ERROR),
        };
        let w = card_area.width.saturating_sub(2) as usize;
        // B-41: a finished card's clock stops when it finished.
        let secs = a.finished.unwrap_or_else(std::time::Instant::now).duration_since(a.started).as_secs();
        draw_agent_card(
            f,
            *card_area,
            accent,
            border,
            &truncate_str(&a.name, w.max(4)),
            &format!("{mark} {secs}s · {}", truncate_str(&a.detail, w.saturating_sub(14).max(3))),
            &a.task,
        );
    }
}

/// One medium card, shared by the team and agents panels: accent title,
/// status line, wrapped muted body. The status color does the border too.
fn draw_agent_card(f: &mut Frame, area: Rect, accent: Color, border: Color, title: &str, mark: &str, body: &str) {
    let w = area.width.saturating_sub(2) as usize;
    let body_rows = area.height.saturating_sub(4).max(1) as usize;
    let mut lines = vec![
        Line::from(title.to_string()).style(Style::default().fg(accent).add_modifier(Modifier::BOLD)),
        Line::from(mark.to_string()).style(Style::default().fg(border)),
    ];
    for t in wrap_n(body, w.max(1), body_rows) {
        lines.push(Line::from(t).style(Style::default().fg(OC_MUTED)));
    }
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(border)),
        ),
        area,
    );
}

/// Cut `s` to at most `max` terminal columns and add `…` when something was
/// cut (B-35: display width, so wide characters count double).
pub(super) fn truncate_str(s: &str, max: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if s.width() <= max {
        return s.to_string();
    }
    let mut cut = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > max {
            break;
        }
        cut.push(c);
        used += w;
    }
    format!("{cut}…")
}

fn centered_rect(pct_x: u16, pct_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - pct_y) / 2),
            Constraint::Percentage(pct_y),
            Constraint::Percentage((100 - pct_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - pct_x) / 2),
            Constraint::Percentage(pct_x),
            Constraint::Percentage((100 - pct_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

/// B-15: the approval overlay — the WHOLE tool input, scrollable, with the
/// keys in the bottom border so they stay visible.
fn draw_approval(f: &mut Frame, app: &App) {
    let Some(ap) = &app.approval else { return };
    let area = centered_rect(80, 70, f.area());
    f.render_widget(Clear, area);
    let mut text = vec![
        Line::from("Tool approval required").style(Style::default().fg(OC_ERROR).add_modifier(Modifier::BOLD)),
        Line::from(format!("Tool:  {}", ap.tool)).style(Style::default().fg(OC_FG)),
        Line::from("Input:").style(Style::default().fg(OC_FG)),
    ];
    for l in approval_detail_lines(&ap.detail) {
        text.push(Line::from(l).style(Style::default().fg(OC_MUTED)));
    }
    let title = match app.approval_queue.len() {
        0 => " approval ".to_string(),
        n => format!(" approval · {n} more waiting "),
    };
    let keys = " [y] allow once  [a] always (this workspace)  [n/Esc] deny  [↑↓] scroll ";
    // T-099: the furthest useful scroll is wrapped rows minus visible rows
    // (as help does), so scrolling never runs into blank space.
    let paragraph = Paragraph::new(text).wrap(Wrap { trim: false });
    let end = paragraph
        .line_count(area.width.saturating_sub(2))
        .saturating_sub(area.height.saturating_sub(2) as usize)
        .min(u16::MAX as usize) as u16;
    app.approval_scroll_max.set(end);
    let scroll = app.approval_scroll.min(end);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(OC_BORDER))
        .title(title)
        .title_bottom(Line::from(keys).style(Style::default().fg(OC_ACCENT)));
    let widget = paragraph.block(block).scroll((scroll, 0));
    f.render_widget(widget, area);
}

/// B-15: one row per line of the detail; a tab becomes four spaces and any
/// other control character `\u{..}`, so nothing is hidden or merged.
pub fn approval_detail_lines(detail: &str) -> Vec<String> {
    detail
        .split('\n')
        .map(|line| {
            line.chars()
                .map(|c| match c {
                    '\t' => "    ".to_string(),
                    c if c.is_control() => format!("\\u{{{:x}}}", c as u32),
                    c => c.to_string(),
                })
                .collect()
        })
        .collect()
}

/// The first 12 characters of a session id (`ses_` + 8): enough to tell
/// chats apart in the header.
fn short_session_id(id: &str) -> &str {
    id.char_indices().nth(12).map_or(id, |(i, _)| &id[..i])
}

#[cfg(test)]
mod t100_tests {
    use super::*;

    /// At 80 columns the header still shows the api status next to a long
    /// session id, a model and the debt counter.
    #[test]
    fn the_header_fits_80_columns() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = App::new();
        app.session_id = Some("ses_0123456789abcdef0123456789".into());
        app.model = Some("qwen3-coder".into());
        app.api = Some((true, 42));
        app.stats = Some((12, 3, 1));
        let header = |width: u16| {
            let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
            terminal.draw(|f| draw(f, &app)).unwrap();
            let buf = terminal.backend().buffer().clone();
            (0..width).map(|x| buf[(x, 0)].symbol().to_string()).collect::<String>()
        };
        let narrow = header(80);
        assert!(narrow.contains("api ok 42ms"), "{narrow}");
        let wide = header(160);
        assert!(wide.contains("session ses_01234567 "), "{wide}");
        assert!(!wide.contains("89abcdef"), "the id is shortened: {wide}");
    }

    /// Focus Code branding: orange wordmark chip in the header, site in
    /// the footer, near-black page background.
    #[test]
    fn focus_code_brand_and_opencode_dark_theme() {
        use ratatui::{backend::TestBackend, Terminal};
        let app = App::new();
        let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let row = |y: u16| (0..120).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>();
        assert!(row(0).contains("Focus Code"), "{}", row(0));
        assert!(!row(0).contains("opencode-rust"), "old brand gone: {}", row(0));
        assert!(row(19).contains("getfocuscode.xyz"), "{}", row(19));
        // The wordmark chip is accent-filled; the page behind is OC_BG.
        assert_eq!(buf[(1, 0)].bg, OC_ACCENT);
        assert_eq!(buf[(60, 5)].bg, OC_BG);
    }
}
