use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
    Frame,
};

use crate::app::{
    App, BottomPhase, BottomView, ImagePickView, OutputMsg, Pane, TopPhase, UpConsole,
};
use crate::docker::Container;
use crate::images::DevboxImage;
use crate::prune::{Category, Item, Phase, Plan, PruneResult, PruneView};
use crate::workspace::{Source, Workspace, WorkspaceList};

fn state_style(state: &str) -> Style {
    match state {
        "running" => Style::new().fg(Color::Green),
        "exited" => Style::new().fg(Color::Yellow),
        "created" => Style::new().fg(Color::Cyan),
        _ => Style::new(),
    }
}

/// Truncate to `width` characters, marking the cut with an ellipsis.
fn trunc(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if s.chars().count() <= width {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Pane border: cyan + bold when focused, dark gray otherwise.
fn pane_block(title: String, focused: bool) -> Block<'static> {
    let style = if focused {
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(Color::DarkGray)
    };
    Block::bordered()
        .title(Line::from(Span::styled(title, style)))
        .border_style(style)
}

pub fn render(frame: &mut Frame, app: &mut App) {
    let chunks =
        Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).split(frame.area());
    let (body, footer_area) = (chunks[0], chunks[1]);

    let had_error = app.error.is_some();
    if let Some(pv) = &mut app.prune {
        render_prune(frame, pv, body, had_error);
    } else {
        render_panes(frame, app, body);
    }
    render_footer(frame, app, footer_area);
}

/// The three stacked panes: workspaces (50%), images (25%), devboxes (25%).
fn render_panes(frame: &mut Frame, app: &mut App, body: Rect) {
    let panes = Layout::vertical([
        Constraint::Percentage(50),
        Constraint::Percentage(25),
        Constraint::Percentage(25),
    ])
    .split(body);
    let (top_area, images_area, devboxes_area) = (panes[0], panes[1], panes[2]);

    render_workspaces_pane(frame, app, top_area);
    render_images_pane(frame, app, images_area);
    render_devboxes_pane(frame, app, devboxes_area);

    // Popups centered over the whole body (they can outgrow a single pane).
    if app.top_phase == TopPhase::ImagePick {
        if let Some(pick) = &app.image_pick {
            let lines = image_pick_lines(pick);
            render_popup(frame, body, " select image ", lines);
        }
    }
    match app.bottom.phase {
        BottomPhase::Menu => {
            if let Some(c) = app.selected.and_then(|i| app.containers.get(i)) {
                let lines = menu_lines(&app.bottom, c);
                render_popup(frame, body, " actions ", lines);
            }
        }
        BottomPhase::ConfirmRm => {
            let container = app.selected.and_then(|i| app.containers.get(i));
            let lines = confirm_rm_lines(container);
            render_popup(frame, body, " remove container? ", lines);
        }
        BottomPhase::Output => {
            if let Some(out) = app.bottom.output.clone() {
                let title = out.title.clone();
                let lines = output_lines(&out);
                render_popup(frame, body, &title, lines);
            }
        }
        BottomPhase::Browse => {}
    }
}

// --- top pane: workspaces ----------------------------------------------------

fn render_workspaces_pane(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Pane::Workspaces;

    // The up-console replaces the list while an `up` is open.
    if let Some(console) = app.console.as_ref() {
        render_console(frame, console, area, focused);
        return;
    }

    if app.top.visible().is_empty() {
        let title = if app.top.filter.is_empty() {
            " workspaces (0) ".to_string()
        } else {
            format!(" workspaces - /{} (0) ", app.top.filter)
        };
        let message = if !app.top.filter.is_empty() {
            format!(
                "No workspaces match '{}'.\n\nPress esc to clear the filter.",
                app.top.filter
            )
        } else {
            "No workspaces found.".to_string()
        };
        let block = pane_block(title, focused);
        frame.render_widget(Paragraph::new(message).block(block), area);
        return;
    }
    render_workspace_list(
        frame,
        &mut app.top,
        area,
        focused,
        app.top_phase == TopPhase::Filter,
    );
}

fn render_workspace_list(
    frame: &mut Frame,
    lv: &mut WorkspaceList,
    area: Rect,
    focused: bool,
    filtering: bool,
) {
    let title = if lv.filter.is_empty() {
        format!(" workspaces ({}) ", lv.items.len())
    } else {
        format!(" workspaces - /{} ({}) ", lv.filter, lv.visible().len())
    };
    let block = pane_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut rows: Vec<Line> = Vec::new();
    // Filter prompt line while typing a filter.
    if filtering {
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

    // Keep the cursor row inside the visible window.
    let visible = inner.height as usize;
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
    frame.render_widget(Paragraph::new(window), inner);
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

/// The up-console: the captured `devbox up` stream, plus the Tailscale info
/// block once the run finishes.
fn render_console(frame: &mut Frame, console: &UpConsole, area: Rect, focused: bool) {
    let border = if focused {
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(Color::DarkGray)
    };
    let status = if console.running {
        Span::styled(
            "running...",
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        )
    } else {
        match console.exit_code {
            Some(0) => Span::styled(
                "done",
                Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
            ),
            Some(code) => Span::styled(
                format!("failed (exit {code})"),
                Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            None => Span::styled(
                "terminated",
                Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
        }
    };
    let block = Block::bordered()
        .title(Line::from(vec![
            Span::styled(
                " workspaces: up ",
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::styled("· ", Style::new().fg(Color::DarkGray)),
            status,
        ]))
        .border_style(border);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let dim = Style::new().fg(Color::DarkGray);
    let mut lines: Vec<Line> = vec![Line::from(Span::styled(
        format!(" $ devbox up {} --image={}", console.workspace, console.image),
        dim,
    ))];
    let hint = if console.running {
        Line::from(Span::styled(" ctrl-c: quit (stops up) ", dim))
    } else {
        Line::from(Span::styled(
            " a: attach (shell) | enter/q: back | tab: panes ",
            dim,
        ))
    };

    let height = inner.height as usize;
    if console.running {
        // Follow the stream: the last lines that fit above the hint.
        let take = height.saturating_sub(1);
        let start = console.lines.len().saturating_sub(take);
        for line in &console.lines[start..] {
            lines.push(Line::from(line.clone()));
        }
    } else {
        let summary: Vec<Line> = console
            .summary
            .iter()
            .map(|l| {
                Line::from(Span::styled(
                    l.clone(),
                    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ))
            })
            .collect();
        // Reserve room for the summary block (+ blank line) and the hint.
        let log_space = height.saturating_sub(summary.len() + 2);
        let start = console.lines.len().saturating_sub(log_space);
        for line in &console.lines[start..] {
            lines.push(Line::from(line.clone()));
        }
        if !summary.is_empty() {
            lines.push(Line::from(""));
            lines.extend(summary);
        }
    }
    lines.push(hint);

    frame.render_widget(Paragraph::new(lines), inner);
}

// --- middle pane: images -----------------------------------------------------

fn render_images_pane(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Pane::Images;
    let title = format!(" devbox images ({}) ", app.images.len());
    let block = pane_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.images.is_empty() {
        let message = "No devbox images found.\n\nBuild one with: devbox build [--template <name>]";
        frame.render_widget(Paragraph::new(message), inner);
        return;
    }

    let mut rows: Vec<Line> = Vec::new();
    for (idx, img) in app.images.iter().enumerate() {
        rows.push(image_line(img, idx == app.image_cursor));
    }

    // The list is short; keep the cursor in view with a simple window.
    let height = inner.height as usize;
    let scroll = if app.image_cursor >= height {
        app.image_cursor + 1 - height
    } else {
        0
    };
    let window: Vec<Line> = rows.into_iter().skip(scroll).take(height).collect();
    frame.render_widget(Paragraph::new(window), inner);
}

fn image_line(img: &DevboxImage, cursor: bool) -> Line<'static> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut spans =
        vec![Span::styled(format!(" {}", img.reference), Style::new())];
    if img.is_default {
        spans.push(Span::styled(
            "  (default)",
            Style::new().fg(Color::Yellow),
        ));
    }
    if img.local {
        spans.push(Span::styled(
            "  local",
            Style::new().fg(Color::Green),
        ));
        spans.push(Span::styled(
            format!("  {}  {}", img.id, img.size),
            dim,
        ));
    } else {
        spans.push(Span::styled("  registry", dim));
    }
    if cursor {
        for span in &mut spans {
            span.style = span.style.add_modifier(Modifier::REVERSED);
        }
    }
    Line::from(spans)
}

// --- bottom pane: devboxes ---------------------------------------------------

fn render_devboxes_pane(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Pane::Devboxes;
    let title = format!(" devboxes ({}) ", app.containers.len());
    let block = pane_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.containers.is_empty() {
        let message =
            "No devbox containers.\n\nStart one from the workspaces pane (enter).";
        app.bottom.scroll = 0;
        frame.render_widget(Paragraph::new(message), inner);
        return;
    }

    let dim_bold = Style::new().fg(Color::DarkGray).add_modifier(Modifier::BOLD);
    let header = Line::from(vec![
        Span::styled(format!(" {:<24}", "NAME"), dim_bold),
        Span::styled(format!("{:<8}", "STATE"), dim_bold),
        Span::styled(format!(" {:<22}", "STATUS"), dim_bold),
        Span::styled(" WORKSPACE", dim_bold),
    ]);
    let mut rows: Vec<Line> = vec![header];
    let mut cursor_row = None;
    for (idx, c) in app.containers.iter().enumerate() {
        if Some(idx) == app.selected {
            cursor_row = Some(rows.len());
        }
        rows.push(devbox_line(c, Some(idx) == app.selected));
    }

    // Keep the cursor row inside the visible window.
    let height = inner.height as usize;
    if height > 0 {
        if let Some(cr) = cursor_row {
            if cr < app.bottom.scroll {
                app.bottom.scroll = cr;
            } else if cr >= app.bottom.scroll + height {
                app.bottom.scroll = cr + 1 - height;
            }
        }
        app.bottom.scroll = app.bottom.scroll.min(rows.len().saturating_sub(1));
    }
    let window: Vec<Line> = rows
        .into_iter()
        .skip(app.bottom.scroll)
        .take(height)
        .collect();
    frame.render_widget(Paragraph::new(window), inner);
}

fn devbox_line(c: &Container, cursor: bool) -> Line<'static> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut spans = vec![
        Span::styled(
            format!(" {:<24}", trunc(&c.name, 24)),
            Style::new(),
        ),
        Span::styled(
            format!("{:<8}", trunc(&c.state, 8)),
            state_style(&c.state),
        ),
        Span::styled(format!(" {:<22}", trunc(&c.status, 22)), Style::new()),
        Span::styled(format!(" {}", trunc(&c.workspace, 60)), dim),
    ];
    if cursor {
        for span in &mut spans {
            span.style = span.style.add_modifier(Modifier::REVERSED);
        }
    }
    Line::from(spans)
}

// --- popups ------------------------------------------------------------------

fn image_pick_lines(pick: &ImagePickView) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![Line::from(Span::styled(
        "Start devbox with image:",
        bold,
    ))];
    for (i, img) in pick.images.iter().enumerate() {
        let selected = i == pick.cursor;
        let label_style = if selected {
            bold.add_modifier(Modifier::REVERSED)
        } else {
            bold
        };
        let mut spans = vec![Span::styled(
            format!(" {:<26} ", img.reference),
            label_style,
        )];
        if img.is_default {
            let mut style = dim;
            if selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            spans.push(Span::styled("(default)", style));
        }
        if img.local {
            let mut style = Style::new().fg(Color::Green);
            if selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            spans.push(Span::styled("  local", style));
        } else {
            let mut style = dim;
            if selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            spans.push(Span::styled("  registry", style));
        }
        lines.push(Line::from(spans));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " enter: start up | j/k: move | esc/q: cancel ",
        dim,
    )));
    lines
}

fn menu_lines(menu: &BottomView, c: &Container) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![Line::from(Span::styled(
        format!("Actions for {}", c.name),
        bold,
    ))];
    for (i, action) in menu.menu.iter().enumerate() {
        let selected = i == menu.menu_cursor;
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

fn confirm_rm_lines(container: Option<&Container>) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let Some(c) = container else {
        return vec![Line::from("No container selected.")];
    };
    let workspace = if c.workspace.is_empty() {
        "(unknown)".to_string()
    } else {
        c.workspace.clone()
    };
    vec![
        Line::from(format!("Remove container {}?", c.name)),
        Line::from(format!("  workspace: {workspace}")),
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
    } else if app.image_pick.is_some() {
        " j/k: move | enter: start up | esc/q: cancel "
    } else if app.bottom.phase == BottomPhase::Menu {
        " j/k: move | enter: run | q/esc: back "
    } else if app.bottom.phase == BottomPhase::ConfirmRm {
        " y/enter: remove | n/esc/q: back "
    } else if app.bottom.phase == BottomPhase::Output {
        " enter/q: back "
    } else if app.focus == Pane::Workspaces {
        match app.top_phase {
            TopPhase::Filter => {
                " type: filter | enter: up | up/down: move | esc: clear filter | ctrl-c: quit "
            }
            TopPhase::Console => {
                if app.console.as_ref().is_some_and(|c| c.running) {
                    " up is running - output streams here | ctrl-c: quit (stops up) "
                } else {
                    " a: attach (shell) | enter/q: back | tab: panes "
                }
            }
            TopPhase::Browse | TopPhase::ImagePick => {
                " tab: panes | j/k: move | enter/u: up | /: filter | q: quit "
            }
        }
    } else if app.focus == Pane::Images {
        " tab: panes | j/k: move | q: quit "
    } else {
        " tab: panes | j/k: move | enter: actions | p: prune | q: quit "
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
            lines.push(Line::from(format!(
                "  {}  (still attached to a container that is not being removed)",
                truncate_name(v)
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
        lines.push(Line::from(
            Span::styled(
                "Keeping volumes (still attached to a container that stays):",
                dim,
            ),
        ));
        for v in &plan.kept_volumes {
            lines.push(Line::from(format!("  {}", truncate_name(v))));
        }
    }
    if plan.note_auto_containers {
        lines.push(Line::from(
            Span::styled(
                "Note: * added automatically because a selected volume/image references it.",
                dim,
            ),
        ));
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