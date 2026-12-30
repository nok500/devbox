use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Cell, Clear, Paragraph, Row, Table},
    Frame,
};

use crate::app::{App, Mode};
use crate::prune::{Category, Item, Phase, Plan, PruneResult, PruneView};
use crate::workspace::{OutputMsg, Phase as LauncherPhase, Source, Workspace};

const WIDTHS: [Constraint; 5] = [
    Constraint::Percentage(20),
    Constraint::Percentage(10),
    Constraint::Percentage(22),
    Constraint::Percentage(23),
    Constraint::Percentage(25),
];

fn state_style(state: &str) -> Style {
    match state {
        "running" => Style::new().fg(Color::Green),
        "exited" => Style::new().fg(Color::Yellow),
        "created" => Style::new().fg(Color::Cyan),
        _ => Style::new(),
    }
}

pub fn render(frame: &mut Frame, app: &mut App) {
    let chunks =
        Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).split(frame.area());
    let (body, footer_area) = (chunks[0], chunks[1]);

    let had_error = app.error.is_some();
    if let Some(pv) = &mut app.prune {
        render_prune(frame, pv, body, had_error);
    } else if app.mode == Mode::Launcher {
        render_launcher(frame, app, body);
    } else {
        render_dashboard(frame, app, body);
    }
    render_footer(frame, app, footer_area);
}

fn render_dashboard(frame: &mut Frame, app: &App, body: Rect) {
    let title = format!(" devbox ({}) ", app.containers.len());
    if app.containers.is_empty() {
        let paragraph = Paragraph::new(
            "No devbox containers found.\n\nStart one with: devbox up <workspace>",
        )
        .block(Block::bordered().title(title));
        frame.render_widget(paragraph, body);
    } else {
        let selected = app.selected;
        let rows: Vec<Row> = app
            .containers
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let row_selected = Some(i) == selected;
                let cell = |text: &str, style: Style| -> Cell {
                    let style = if row_selected {
                        style.add_modifier(Modifier::REVERSED)
                    } else {
                        style
                    };
                    Cell::from(Span::styled(text.to_string(), style))
                };
                Row::new(vec![
                    cell(&c.name, Style::new()),
                    cell(&c.state, state_style(&c.state)),
                    cell(&c.status, Style::new()),
                    cell(&c.image, Style::new()),
                    cell(&c.workspace, Style::new()),
                ])
            })
            .collect();
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let header = Row::new(vec![
            Cell::from(Span::styled("Name", bold)),
            Cell::from(Span::styled("State", bold)),
            Cell::from(Span::styled("Status", bold)),
            Cell::from(Span::styled("Image", bold)),
            Cell::from(Span::styled("Workspace", bold)),
        ]);
        let table = Table::new(rows, WIDTHS)
            .header(header)
            .block(Block::bordered().title(title))
            .column_spacing(1);
        frame.render_widget(table, body);
    }
}

// --- launcher view ------------------------------------------------------------

fn launcher_title(lv: &crate::workspace::LauncherView) -> String {
    if lv.filter.is_empty() {
        format!(" devbox workspaces ({}) ", lv.items.len())
    } else {
        format!(" devbox workspaces - /{} ({}) ", lv.filter, lv.visible().len())
    }
}

fn render_launcher(frame: &mut Frame, app: &mut App, body: Rect) {
    let phase = app.launcher.phase;
    if app.launcher.visible().is_empty() {
        let message = if !app.launcher.filter.is_empty() {
            format!(
                "No workspaces match '{}'.\n\nPress esc to clear the filter.",
                app.launcher.filter
            )
        } else {
            "No workspaces found.\n\nStart one with: devbox up <workspace>".to_string()
        };
        let block = Block::bordered().title(launcher_title(&app.launcher));
        frame.render_widget(Paragraph::new(message).block(block), body);
    } else {
        render_launcher_list(frame, &mut app.launcher, body);
    }

    // Popups layered over the list.
    match phase {
        LauncherPhase::Menu => {
            if let Some(ws) = app.launcher.current() {
                let lines = menu_lines(&app.launcher, ws);
                render_popup(frame, body, " actions ", lines);
            }
        }
        LauncherPhase::ConfirmRm => {
            let lines = confirm_rm_lines(&app.launcher);
            render_popup(frame, body, " remove container? ", lines);
        }
        LauncherPhase::Output => {
            if let Some(out) = app.launcher.output.clone() {
                let title = out.title.clone();
                let lines = output_lines(&out);
                render_popup(frame, body, &title, lines);
            }
        }
        _ => {}
    }
}

fn render_launcher_list(frame: &mut Frame, lv: &mut crate::workspace::LauncherView, body: Rect) {
    let mut rows: Vec<Line> = Vec::new();
    // Filter prompt line while typing a filter.
    if lv.phase == LauncherPhase::Filter {
        rows.push(Line::from(vec![
            Span::styled(format!(" /{}", lv.filter), Style::new().fg(Color::Cyan)),
            Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED)),
        ]));
    }
    let mut cursor_row = None;
    for (idx, ws) in lv.visible().iter().enumerate() {
        if idx == lv.cursor {
            cursor_row = Some(rows.len());
        }
        rows.push(workspace_line(ws, idx == lv.cursor));
    }

    // Keep the cursor row inside the visible window (block borders take 2).
    let visible = body.height.saturating_sub(2) as usize;
    lv.scroll = lv.scroll.min(rows.len().saturating_sub(1));
    if visible > 0 {
        if let Some(cr) = cursor_row {
            if cr < lv.scroll {
                lv.scroll = cr;
            } else if cr >= lv.scroll + visible {
                lv.scroll = cr + 1 - visible;
            }
        }
    }
    let window: Vec<Line> = rows.into_iter().skip(lv.scroll).take(visible).collect();
    let paragraph = Paragraph::new(window).block(Block::bordered().title(launcher_title(lv)));
    frame.render_widget(paragraph, body);
}

fn workspace_line(ws: &Workspace, cursor: bool) -> Line<'static> {
    let mut spans = vec![Span::styled(format!(" {}", ws.path), Style::new())];
    match ws.state() {
        Some(state) => {
            spans.push(Span::styled(format!("  {state}"), state_style(state)));
            if let Some(c) = &ws.container {
                spans.push(Span::styled(
                    format!("  {}", c.name),
                    Style::new().fg(Color::DarkGray),
                ));
            }
        }
        None => spans.push(Span::styled(
            "  no container",
            Style::new().fg(Color::DarkGray),
        )),
    }
    if ws.source == Source::Cwd {
        spans.push(Span::styled(
            "  (current)",
            Style::new().fg(Color::Yellow),
        ));
    }
    if cursor {
        for span in &mut spans {
            span.style = span.style.add_modifier(Modifier::REVERSED);
        }
    }
    Line::from(spans)
}

fn menu_lines<'a>(lv: &crate::workspace::LauncherView, ws: &'a Workspace) -> Vec<Line<'a>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![Line::from(Span::styled(
        format!("Actions for {}", ws.path),
        bold,
    ))];
    for (i, action) in lv.menu.iter().enumerate() {
        let selected = i == lv.menu_cursor;
        let label_style = if selected {
            bold.add_modifier(Modifier::REVERSED)
        } else {
            bold
        };
        let desc_style = if selected {
            dim.add_modifier(Modifier::REVERSED)
        } else {
            dim
        };
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<10} ", action.label()), label_style),
            Span::styled(action.description(), desc_style),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " enter: run | j/k: move | q: back ",
        dim,
    )));
    lines
}

fn confirm_rm_lines(lv: &crate::workspace::LauncherView) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let Some(ws) = lv.current() else {
        return vec![Line::from("No workspace selected.")];
    };
    let name = ws
        .container
        .as_ref()
        .map(|c| c.name.clone())
        .unwrap_or_else(|| "?".to_string());
    vec![
        Line::from(format!("Remove container {name}?")),
        Line::from(format!("  workspace: {}", ws.path)),
        Line::from("  stops rex and removes the container"),
        Line::from(""),
        Line::from(Span::styled("Remove? [y/N]", bold)),
    ]
}

fn output_lines(out: &OutputMsg) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines: Vec<Line> = if out.lines.is_empty() {
        vec![Line::from(Span::styled("(no output)", dim))]
    } else {
        out.lines.iter().map(|l| Line::from(l.clone())).collect()
    };
    lines.push(Line::from(""));
    let (summary, style) = if out.ok {
        (
            "done (exit 0)",
            Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
        )
    } else {
        ("failed", Style::new().fg(Color::Red).add_modifier(Modifier::BOLD))
    };
    lines.push(Line::from(Span::styled(summary, style)));
    lines.push(Line::from(Span::styled(" enter/q: back ", dim)));
    lines
}

fn render_footer(frame: &mut Frame, app: &App, area: Rect) {
    let hint = if let Some(pv) = &app.prune {
        match pv.phase {
            Phase::Loading => " collecting prune candidates... ",
            Phase::Selecting => {
                " j/k: move | space: select | a: all | enter: review | q: back "
            }
            Phase::Confirming => " y/enter: remove | n/esc/q: back ",
            Phase::Executing => " removing... ",
            Phase::Done => " enter/r: rescan | q: back ",
        }
    } else if app.mode == Mode::Launcher {
        match app.launcher.phase {
            LauncherPhase::Browse => {
                " j/k: move | enter: actions | u: up | s: start/stop | /: filter | d: dashboard | q: quit "
            }
            LauncherPhase::Filter => {
                " type: filter | enter: actions | up/down: move | esc: clear filter | ctrl-c: quit "
            }
            LauncherPhase::Menu => " j/k: move | enter: run | q: back ",
            LauncherPhase::ConfirmRm => " y/enter: remove | n/esc/q: back ",
            LauncherPhase::Output => " enter/q: back ",
        }
    } else {
        " j/k or arrows: move | s/enter: start-stop | p: prune | q: back | refreshes every 2s "
    };
    let footer = if let Some(pending) = &app.pending {
        Line::from(Span::styled(
            format!(" {pending} "),
            Style::new().fg(Color::Yellow),
        ))
    } else if let Some(err) = &app.error {
        Line::from(Span::styled(
            format!(" error: {err} "),
            Style::new().fg(Color::Red),
        ))
    } else if let Some(msg) = &app.status {
        Line::from(Span::styled(
            format!(" {msg} "),
            Style::new().fg(Color::Green),
        ))
    } else {
        Line::from(Span::styled(hint, Style::new().fg(Color::DarkGray)))
    };
    frame.render_widget(footer, area);
}

// --- prune view -------------------------------------------------------------

fn render_prune(frame: &mut Frame, pv: &mut PruneView, body: Rect, had_error: bool) {
    match pv.phase {
        Phase::Loading => {
            let paragraph = Paragraph::new("Collecting prune candidates...")
                .block(Block::bordered().title(" devbox prune "));
            frame.render_widget(paragraph, body);
        }
        Phase::Selecting | Phase::Executing => {
            render_prune_list(frame, pv, body, had_error);
        }
        Phase::Confirming => {
            render_prune_list(frame, pv, body, had_error);
            if let Some(plan) = pv.plan.clone() {
                render_popup(frame, body, " remove as planned? ", plan_lines(&plan));
            }
        }
        Phase::Done => {
            let paragraph = Paragraph::new("")
                .block(Block::bordered().title(" devbox prune "));
            frame.render_widget(paragraph, body);
            let results = pv.results.clone();
            render_popup(frame, body, " prune results ", result_lines(&results));
        }
    }
}

fn render_prune_list(frame: &mut Frame, pv: &mut PruneView, body: Rect, had_error: bool) {
    let title = if pv.selected_count() > 0 {
        format!(" devbox prune - {} selected ", pv.selected_count())
    } else {
        " devbox prune ".to_string()
    };
    if pv.items.is_empty() {
        let message = if had_error {
            "Could not collect prune candidates (see error below)."
        } else {
            "Nothing to prune: no stopped devbox containers,\norphaned volumes, or unused devbox build images."
        };
        let paragraph = Paragraph::new(message).block(Block::bordered().title(title));
        frame.render_widget(paragraph, body);
        return;
    }

    // Build rows: a category header before each non-empty category, then the
    // items. Remember which row the cursor sits on for scrolling.
    let mut rows: Vec<Line> = Vec::new();
    let mut cursor_row = None;
    for category in [Category::Container, Category::Volume, Category::Image] {
        let cat_items: Vec<(usize, &Item)> = pv
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.category == category)
            .collect();
        if cat_items.is_empty() {
            continue;
        }
        let header_style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
        rows.push(Line::from(vec![
            Span::styled(
                format!("{} ({})", category.label(), cat_items.len()),
                header_style,
            ),
            Span::styled(
                format!("  {}", category.description()),
                Style::new().fg(Color::DarkGray),
            ),
        ]));
        for (idx, item) in cat_items {
            if idx == pv.cursor {
                cursor_row = Some(rows.len());
            }
            rows.push(item_line(item, idx == pv.cursor));
        }
    }

    // Keep the cursor row inside the visible window (block borders take 2).
    let visible = body.height.saturating_sub(2) as usize;
    if visible > 0 {
        if let Some(cr) = cursor_row {
            if cr < pv.scroll {
                pv.scroll = cr;
            } else if cr >= pv.scroll + visible {
                pv.scroll = cr + 1 - visible;
            }
        }
    }
    let window: Vec<Line> = rows.into_iter().skip(pv.scroll).take(visible).collect();
    let paragraph = Paragraph::new(window).block(Block::bordered().title(title));
    frame.render_widget(paragraph, body);
}

fn item_line(item: &Item, cursor: bool) -> Line<'_> {
    let (check, check_style) = if item.selected {
        ("[x]", Style::new().fg(Color::Green))
    } else {
        ("[ ]", Style::new().fg(Color::DarkGray))
    };
    let mut spans = vec![
        Span::styled(format!(" {check} "), check_style),
        Span::styled(item.name.clone(), Style::new()),
    ];
    match item.category {
        Category::Container => {
            spans.push(Span::styled(
                format!("  {}", item.id),
                Style::new().fg(Color::DarkGray),
            ));
            spans.push(Span::styled(
                format!("  {}", item.detail),
                Style::new().fg(Color::Yellow),
            ));
        }
        Category::Volume => {
            spans.push(Span::styled(
                format!("  {}", item.detail),
                Style::new().fg(Color::DarkGray),
            ));
        }
        Category::Image => {
            spans.push(Span::styled(
                format!("  {}  {}", item.image_id, item.detail),
                Style::new().fg(Color::DarkGray),
            ));
            if item.untag_only {
                spans.push(Span::styled(
                    "  (untag only: image data still in use)",
                    Style::new().fg(Color::Yellow),
                ));
            }
        }
    }
    if cursor {
        for span in &mut spans {
            span.style = span.style.add_modifier(Modifier::REVERSED);
        }
    }
    Line::from(spans)
}

fn plan_lines(plan: &Plan) -> Vec<Line<'_>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let warn = Style::new().fg(Color::Yellow);
    let mut lines = Vec::new();

    if !plan.containers.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("Containers to remove ({}):", plan.containers.len()),
            bold,
        )));
        for c in &plan.containers {
            let auto = if c.auto { " *" } else { "" };
            // Bash prints the container ID truncated to 12 chars.
            let id12: String = c.id.chars().take(12).collect();
            lines.push(Line::from(format!(
                "  {}{}  {}  {}",
                c.name, auto, id12, c.status
            )));
        }
    }
    if !plan.volumes.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("Volumes to remove ({}):", plan.volumes.len()),
            bold,
        )));
        for v in &plan.volumes {
            lines.push(Line::from(format!("  {}", truncate_name(v))));
        }
    }
    if !plan.skipped_volumes.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("Skipped volumes ({}):", plan.skipped_volumes.len()),
            warn,
        )));
        for v in &plan.skipped_volumes {
            lines.push(Line::from(Span::styled(
                format!(
                    "  {}  (still attached to a container that is not being removed)",
                    truncate_name(v)
                ),
                warn,
            )));
        }
    }
    if !plan.images.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("Images to remove ({}):", plan.images.len()),
            bold,
        )));
        for i in &plan.images {
            let untag = if i.untag {
                "  (untag only: image data still in use)"
            } else {
                ""
            };
            lines.push(Line::from(format!(
                "  {}  {}  {}{}",
                i.repo_tag, i.id, i.size, untag
            )));
        }
    }
    if !plan.kept_volumes.is_empty() {
        lines.push(Line::from(Span::styled(
            "Keeping volumes (still attached to a container that stays):",
            dim,
        )));
        for v in &plan.kept_volumes {
            lines.push(Line::from(Span::styled(
                format!("  {}", truncate_name(v)),
                dim,
            )));
        }
    }
    if plan.note_auto_containers {
        lines.push(Line::from(Span::styled(
            "Note: * added automatically because a selected volume/image references it.",
            dim,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Remove as planned? [y/N]",
        bold,
    )));
    lines
}

fn result_lines(results: &[PruneResult]) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut failures = 0;
    for r in results {
        if !r.ok {
            failures += 1;
        }
        let style = if r.ok {
            Style::new().fg(Color::Green)
        } else {
            Style::new().fg(Color::Red)
        };
        let mark = if r.ok { "ok" } else { "FAIL" };
        lines.push(Line::from(Span::styled(
            format!("[{mark}] {}", r.message),
            style,
        )));
    }
    if results.is_empty() {
        lines.push(Line::from("Nothing to remove."));
    }
    lines.push(Line::from(""));
    if failures == 0 {
        lines.push(Line::from(Span::styled(
            "Prune complete.",
            Style::new().fg(Color::Green),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            format!(
                "Prune finished with errors: {} item(s) failed.",
                failures
            ),
            Style::new().fg(Color::Red),
        )));
    }
    lines
}

/// Mirror the bash plan printer: names longer than 24 chars are truncated.
fn truncate_name(name: &str) -> String {
    if name.chars().count() > 24 {
        format!("{}...", name.chars().take(12).collect::<String>())
    } else {
        name.to_string()
    }
}

fn render_popup(frame: &mut Frame, body: Rect, title: &str, lines: Vec<Line>) {
    let max_w = lines.iter().map(|l| l.width()).max().unwrap_or(20);
    let w_limit = body.width.saturating_sub(2).max(20) as usize;
    let h_limit = body.height.saturating_sub(2).max(6) as usize;
    let w = (max_w + 4).clamp(20, w_limit) as u16;
    let h = (lines.len() + 4).clamp(6, h_limit) as u16;
    let area = Rect {
        x: body.x + body.width.saturating_sub(w) / 2,
        y: body.y + body.height.saturating_sub(h) / 2,
        width: w,
        height: h,
    };
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .title(title)
        .border_style(Style::new().fg(Color::Yellow));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}