use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
    Frame,
};

use crate::app::{
    App, BottomPhase, BottomView, DocKind, Entry, ImagePickView, OutputMsg, Pane, TopPhase,
};
use crate::browser::{DirBrowser, Preview};
use crate::docker::Container;
use crate::images::DevboxImage;
use crate::prune::{Category, Item, Phase, Plan, PruneResult, PruneView};
use crate::remote::{self, ProbeState, RemoteDevbox};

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
    app.pane_rects[0] = top_area;
    app.pane_rects[2] = images_area;
    app.pane_rects[3] = devboxes_area;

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
            // The selected row may be a local container or a remote devbox.
            if let Some(entry) = app.selected.and_then(|i| app.entry_at(i)) {
                let lines = menu_lines(&app.bottom, entry);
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

// --- top pane: workspaces (line 1 = CWD, line 2+ = browse Miller columns) ----

fn render_workspaces_pane(frame: &mut Frame, app: &mut App, area: Rect) {
    // The up-console replaces the top pane while an `up` is open.
    if app.console.is_some() {
        app.pane_rects[1] = Rect::default();
        let focused = matches!(app.focus, Pane::Workspaces | Pane::Browse);
        render_console(frame, app, area, focused);
        return;
    }

    let ws_focused = app.focus == Pane::Workspaces;
    let browse_focused = app.focus == Pane::Browse;
    let block = pane_block(" workspaces ".to_string(), ws_focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        app.pane_rects[1] = Rect::default();
        return;
    }

    let vchunks = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(inner);
    let (line1_area, browse_area) = (vchunks[0], vchunks[1]);

    // Line 1: implicit CWD target + default image.
    let default_image = app
        .images
        .iter()
        .find(|i| i.is_default)
        .map(|i| i.reference.as_str())
        .unwrap_or("devbox-base:latest");
    let mut line1_spans = vec![
        Span::styled(format!(" {}", app.cwd), Style::new()),
        Span::styled(
            format!("  ({default_image})"),
            Style::new().fg(Color::Yellow),
        ),
    ];
    if ws_focused {
        for span in &mut line1_spans {
            span.style = span.style.add_modifier(Modifier::REVERSED);
        }
    }
    frame.render_widget(Paragraph::new(Line::from(line1_spans)), line1_area);

    // Line 2+: always-loaded ranger Miller-column directory browser.
    app.pane_rects[1] = browse_area;
    if browse_area.height > 0 {
        render_dir_browser(
            frame,
            &mut app.browser,
            browse_area,
            browse_focused,
            app.top_phase == TopPhase::DirFilter,
        );
    }
}

/// Ranger-style 3-column Miller directory browser rendered inside the top pane
/// below line 1: Left = parent dirs (1), Middle = current dirs (3), Right =
/// preview of highlighted dir including files (4).
fn render_dir_browser(
    frame: &mut Frame,
    browser: &mut DirBrowser,
    area: Rect,
    focused: bool,
    filtering: bool,
) {
    let cwd_str = browser.cwd.to_string_lossy();
    let mut title = " browse ".to_string();
    if browser.show_hidden {
        title.push_str("[hidden] ");
    }
    if !browser.filter.is_empty() && !filtering {
        title.push_str(&format!("/{} ", browser.filter));
    }
    let block = pane_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    // Top 1-line header bar (breadcrumb or filter prompt), rest = 3 Miller columns.
    let vchunks = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(inner);
    let (header_area, cols_area) = (vchunks[0], vchunks[1]);

    // Header bar.
    let header_line = if filtering {
        Line::from(vec![
            Span::styled(
                format!(" /{}", browser.filter),
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED)),
        ])
    } else {
        let mut spans = vec![Span::styled(
            format!(" {}", cwd_str),
            Style::new().fg(Color::DarkGray),
        )];
        if let Some(entry) = browser.current() {
            if !cwd_str.ends_with('/') {
                spans.push(Span::styled("/", Style::new().fg(Color::DarkGray)));
            }
            spans.push(Span::styled(
                entry.name.clone(),
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ));
            if browser.preview_has_devcontainer {
                spans.push(Span::styled(
                    "  [devcontainer]",
                    Style::new().fg(Color::Green),
                ));
            }
        }
        Line::from(spans)
    };
    frame.render_widget(Paragraph::new(header_line), header_area);

    // Three Miller columns in ranger's 1:3:4 ratio.
    let cols = Layout::horizontal([
        Constraint::Ratio(1, 8),
        Constraint::Ratio(3, 8),
        Constraint::Ratio(4, 8),
    ])
    .split(cols_area);
    let (left_area, mid_area, right_area) = (cols[0], cols[1], cols[2]);
    let sep_style = Style::new().fg(Color::DarkGray);

    // --- Left column: parent directories ---
    let left_block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(sep_style);
    let left_inner = left_block.inner(left_area);
    frame.render_widget(left_block, left_area);
    render_parent_column(frame, browser, left_inner);

    // --- Middle column: current directories (active) ---
    let mid_block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(sep_style);
    let mid_inner = mid_block.inner(mid_area);
    frame.render_widget(mid_block, mid_area);
    render_current_column(frame, browser, mid_inner, focused);

    // --- Right column: preview of highlighted directory (dirs + files) ---
    render_preview_column(frame, browser, right_area);
}

fn render_parent_column(frame: &mut Frame, browser: &DirBrowser, area: Rect) {
    let height = area.height as usize;
    let width = area.width as usize;
    if height == 0 || width == 0 {
        return;
    }
    if browser.parent_entries.is_empty() {
        return;
    }
    // Center the active parent entry inside the left column when possible.
    let sel = browser.parent_selected.unwrap_or(0);
    let scroll = if browser.parent_entries.len() <= height {
        0
    } else {
        sel.saturating_sub(height / 2)
            .min(browser.parent_entries.len() - height)
    };
    let rows: Vec<Line> = browser
        .parent_entries
        .iter()
        .enumerate()
        .skip(scroll)
        .take(height)
        .map(|(idx, entry)| {
            let label = format!(" {}/", entry.name);
            let text = trunc(&label, width);
            let style = if Some(idx) == browser.parent_selected {
                Style::new()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::REVERSED)
            } else {
                Style::new().fg(Color::DarkGray)
            };
            Line::from(Span::styled(text, style))
        })
        .collect();
    frame.render_widget(Paragraph::new(rows), area);
}

fn render_current_column(
    frame: &mut Frame,
    browser: &mut DirBrowser,
    area: Rect,
    focused: bool,
) {
    let height = area.height as usize;
    let width = area.width as usize;
    browser.page = height;
    if height == 0 || width == 0 {
        return;
    }

    if let Some(err) = &browser.read_error {
        let msg = trunc(&format!(" ({err})"), width);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                msg,
                Style::new().fg(Color::Red),
            ))),
            area,
        );
        return;
    }

    let vis_len = browser.visible().len();
    if vis_len == 0 {
        let msg = if !browser.filter.is_empty() {
            " (no matching directories)"
        } else {
            " (no subdirs — enter selects cwd)"
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                trunc(msg, width),
                Style::new().fg(Color::DarkGray),
            ))),
            area,
        );
        return;
    }

    // Keep cursor inside the scroll window.
    browser.scroll = browser.scroll.min(vis_len.saturating_sub(1));
    if browser.cursor < browser.scroll {
        browser.scroll = browser.cursor;
    } else if browser.cursor >= browser.scroll + height {
        browser.scroll = browser.cursor + 1 - height;
    }

    let scroll = browser.scroll;
    let cursor = browser.cursor;
    let rows: Vec<Line> = browser
        .visible()
        .iter()
        .enumerate()
        .skip(scroll)
        .take(height)
        .map(|(idx, entry)| {
            let suffix = if entry.is_symlink { "@/" } else { "/" };
            let label = format!(" {}{}", entry.name, suffix);
            let padded = format!("{:<width$}", trunc(&label, width), width = width);
            let mut style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
            if idx == cursor {
                style = style.add_modifier(Modifier::REVERSED);
                if !focused {
                    style = Style::new()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::REVERSED);
                }
            }
            Line::from(Span::styled(padded, style))
        })
        .collect();
    frame.render_widget(Paragraph::new(rows), area);
}

fn render_preview_column(frame: &mut Frame, browser: &DirBrowser, area: Rect) {
    let height = area.height as usize;
    let width = area.width as usize;
    if height == 0 || width == 0 {
        return;
    }
    let dim = Style::new().fg(Color::DarkGray);
    match &browser.preview {
        Preview::None => {}
        Preview::Empty => {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(trunc(" (empty)", width), dim))),
                area,
            );
        }
        Preview::Error(err) => {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    trunc(&format!(" ({err})"), width),
                    Style::new().fg(Color::Red),
                ))),
                area,
            );
        }
        Preview::Entries { items, truncated } => {
            let take = if *truncated && items.len() >= height {
                height.saturating_sub(1)
            } else {
                height
            };
            let mut rows: Vec<Line> = items
                .iter()
                .take(take)
                .map(|entry| {
                    let suffix = if entry.is_dir {
                        if entry.is_symlink {
                            "@/"
                        } else {
                            "/"
                        }
                    } else if entry.is_symlink {
                        "@"
                    } else {
                        ""
                    };
                    let text = trunc(&format!(" {}{}", entry.name, suffix), width);
                    let style = if entry.is_dir {
                        Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD)
                    } else {
                        dim
                    };
                    Line::from(Span::styled(text, style))
                })
                .collect();
            if *truncated && rows.len() < height {
                rows.push(Line::from(Span::styled(trunc(" …", width), dim)));
            }
            frame.render_widget(Paragraph::new(rows), area);
        }
    }
}

/// The up-console: the captured `devbox up` stream, plus the Tailscale info
/// block once the run finishes. Interactive: the log is a scrollable doc —
/// one screen row per line (truncated with an ellipsis, so a screen row maps
/// 1:1 to a doc line) — scrolled with the wheel or j/k/d/u/PageUp/PageDown/
/// g/G, with a mouse-drag line selection that `y` copies.
fn render_console(frame: &mut Frame, app: &mut App, area: Rect, focused: bool) {
    let Some(console) = app.console.as_mut() else {
        return;
    };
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
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    // The hint line is pinned to the bottom; the rest is the doc viewport.
    let doc_h = inner.height.saturating_sub(1) as usize;
    console.viewport = doc_h;
    // Follow mode sticks to the stream while it runs.
    if console.follow && console.running {
        console.scroll = console.doc_len().saturating_sub(doc_h);
    }
    console.clamp_scroll();

    let dim = Style::new().fg(Color::DarkGray);
    let width = inner.width as usize;
    let hint = if console.running {
        Line::from(Span::styled(
            " j/k/d/u/wheel: scroll | drag: select | y: copy | ctrl-c: quit ",
            dim,
        ))
    } else {
        Line::from(Span::styled(
            " j/k/d/u: scroll | drag: select | v/y: copy | a: attach | enter/q: back ",
            dim,
        ))
    };

    let end = (console.scroll + doc_h).min(console.doc_len());
    let mut lines: Vec<Line> = Vec::with_capacity(doc_h + 1);
    for doc_idx in console.scroll..end {
        let Some(text) = console.doc_text(doc_idx) else {
            continue;
        };
        let base = match console.doc_kind(doc_idx) {
            DocKind::Cmd => dim,
            DocKind::Summary => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            DocKind::Log | DocKind::Blank => Style::new(),
        };
        // Selection highlight (mouse drag or `v`).
        let style = if console.is_selected(doc_idx) {
            base.add_modifier(Modifier::REVERSED)
        } else {
            base
        };
        lines.push(Line::from(Span::styled(trunc(&text, width), style)));
    }
    lines.push(hint);

    frame.render_widget(Paragraph::new(lines), inner);
}

// --- middle pane: images -----------------------------------------------------

fn render_images_pane(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Pane::Images;
    let block = pane_block(" devbox images ".to_string(), focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.images.is_empty() {
        app.image_scroll = 0;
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
    let scroll = if height > 0 && app.image_cursor >= height {
        app.image_cursor + 1 - height
    } else {
        0
    };
    app.image_scroll = scroll;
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
    let block = pane_block(" devboxes ".to_string(), focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.containers.is_empty() && app.remote.is_empty() {
        let mut message = String::from(
            "No devbox containers.\n\nStart one from the workspaces pane (enter).",
        );
        if let Some(err) = &app.remote_error {
            message.push_str(&format!("\n\nremote devboxes: {}", trunc(err, 96)));
        }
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
    let local_len = app.containers.len();
    for (idx, c) in app.containers.iter().enumerate() {
        if Some(idx) == app.selected {
            cursor_row = Some(rows.len());
        }
        rows.push(devbox_line(c, Some(idx) == app.selected));
    }
    // Remote devboxes (devboxes running on other tailnet machines) follow
    // behind a separator; when discovery failed, note why instead.
    if !app.remote.is_empty() {
        rows.push(Line::from(Span::styled(
            " ── remote (tailscale) ──",
            dim_bold,
        )));
        for (i, r) in app.remote.iter().enumerate() {
            let idx = local_len + i;
            if Some(idx) == app.selected {
                cursor_row = Some(rows.len());
            }
            rows.push(remote_devbox_line(r, Some(idx) == app.selected));
        }
    } else if let Some(err) = &app.remote_error {
        rows.push(Line::from(Span::styled(
            format!(" remote devboxes unavailable: {}", trunc(err, 48)),
            Style::new().fg(Color::DarkGray).add_modifier(Modifier::ITALIC),
        )));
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

/// One remote devbox row: same columns as a local container, with the
/// tailnet peer state (online/offline), the rex probe result (sessions,
/// uptime, or why it is unreachable) and the rex HTTPS URL in place of the
/// workspace.
fn remote_devbox_line(r: &RemoteDevbox, cursor: bool) -> Line<'static> {
    let dim = Style::new().fg(Color::DarkGray);
    let (state, state_style) = if r.online {
        ("online", Style::new().fg(Color::Green))
    } else {
        ("offline", Style::new().fg(Color::DarkGray))
    };
    // Offline peers are never probed; their last result is stale by definition.
    let (status, status_style) = if !r.online {
        ("-".to_string(), Style::new().fg(Color::DarkGray))
    } else {
        match &r.probe {
            ProbeState::Unprobed => ("probing…".to_string(), Style::new().fg(Color::Yellow)),
            ProbeState::Ok {
                sessions,
                started_at,
                ..
            } => (uptime_summary(*sessions, started_at), Style::new()),
            ProbeState::Unreachable(msg) => (trunc(msg, 22), Style::new().fg(Color::Red)),
        }
    };
    let url = match &r.probe {
        ProbeState::Ok { url, .. } => url.clone(),
        _ => format!("https://{}", r.dns_name),
    };
    let mut spans = vec![
        Span::styled(
            format!(" {:<24}", trunc(&r.hostname, 24)),
            Style::new(),
        ),
        Span::styled(format!("{:<8}", state), state_style),
        Span::styled(format!(" {:<22}", trunc(&status, 22)), status_style),
        Span::styled(format!(" {}", trunc(&url, 60)), dim),
    ];
    if cursor {
        for span in &mut spans {
            span.style = span.style.add_modifier(Modifier::REVERSED);
        }
    }
    Line::from(spans)
}

/// "2 sess · up 5h 12m" summary for a probed remote devbox (the uptime half
/// is skipped when `started_at` is missing or unparseable).
fn uptime_summary(sessions: usize, started_at: &str) -> String {
    let mut parts = vec![format!("{sessions} sess")];
    if let Some(start) = remote::started_unix(started_at) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(start);
        parts.push(format!("up {}", format_duration((now - start).max(0))));
    }
    parts.join(" · ")
}

/// Compact duration: "42s", "12m", "5h 12m"… capped at days ("3d 4h").
fn format_duration(secs: i64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h {}m", s / 3600, (s % 3600) / 60),
        s => format!("{}d {}h", s / 86_400, (s % 86_400) / 3600),
    }
}

// --- popups ------------------------------------------------------------------

fn image_pick_lines(pick: &ImagePickView) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![
        Line::from(Span::styled("Start devbox with image:", bold)),
        Line::from(Span::styled(
            format!(" path: {}", trunc(&pick.path, 56)),
            dim,
        )),
    ];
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

fn menu_lines(menu: &BottomView, entry: Entry<'_>) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(Color::DarkGray);
    let (name, remote, ip) = match entry {
        Entry::Local(c) => (c.name.as_str(), false, ""),
        Entry::Remote(r) => (r.hostname.as_str(), true, r.tailscale_ip.as_str()),
    };
    let mut lines = vec![Line::from(Span::styled(
        if remote {
            format!("Actions for {name} (remote)")
        } else {
            format!("Actions for {name}")
        },
        bold,
    ))];
    if remote {
        let ip_note = if ip.is_empty() {
            String::new()
        } else {
            format!(" ({ip})")
        };
        lines.push(Line::from(Span::styled(
            format!(
                " runs on another tailnet machine{ip_note}; docker actions live there"
            ),
            dim,
        )));
    }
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
    } else if matches!(app.focus, Pane::Workspaces | Pane::Browse)
        && app.top_phase == TopPhase::Console
    {
        if app.console.as_ref().is_some_and(|c| c.running) {
            " up is running - output streams here | scroll: j/k/d/u/wheel | select: drag | y: copy | ctrl-c: quit "
        } else {
            " scroll: j/k/d/u/wheel | drag/v: select | y: copy | a: attach | enter/q: back | tab: panes "
        }
    } else if app.focus == Pane::Workspaces {
        " tab: browse | enter/u: up | q: quit "
    } else if app.focus == Pane::Browse {
        match app.top_phase {
            TopPhase::DirFilter => {
                " type: filter | enter: pick | ←/→: nav | ↑/↓: move | esc: clear "
            }
            _ => {
                " tab: panes | h/l: parent/enter | j/k/gg/G: move | enter: pick | space: pick cwd | /: filter | .: hidden | esc: back "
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
    } else if !app.quant.is_empty() {
        // Numeric prefix in progress (ranger-style `10j`, `30%`, ...).
        Line::from(Span::styled(
            format!(" {} ", app.quant),
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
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
#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{CompletedFrame, Terminal};

    /// The rendered screen as plain text (one string per row).
    fn screen(completed: &CompletedFrame<'_>) -> String {
        let buf = completed.buffer;
        let area = buf.area;
        (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn local(name: &str) -> Container {
        Container {
            id: format!("id-{name}"),
            name: name.to_string(),
            state: "running".to_string(),
            status: "Up 5m".to_string(),
            workspace: format!("/ws/{name}"),
            hostname: name.to_string(),
        }
    }

    fn remote(hostname: &str, online: bool, probe: ProbeState) -> RemoteDevbox {
        RemoteDevbox {
            hostname: hostname.to_string(),
            dns_name: format!("{hostname}.tailnet.ts.net"),
            tailscale_ip: "100.64.0.9".to_string(),
            online,
            probe,
        }
    }

    #[test]
    fn devboxes_pane_renders_local_remote_and_separator() {
        let mut app = App::new();
        app.containers = vec![local("devbox-local")];
        app.remote = vec![
            remote(
                "devbox-remote-a",
                true,
                ProbeState::Ok {
                    url: "https://devbox-remote-a.tailnet.ts.net".to_string(),
                    sessions: 1,
                    started_at: "2020-01-01T00:00:00Z".to_string(),
                },
            ),
            remote("devbox-remote-b", false, ProbeState::Unprobed),
        ];
        // Tall enough that every row of the bottom pane stays in view.
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(110, 40)).unwrap();
        let completed = term.draw(|f| render(f, &mut app)).unwrap();
        let text = screen(&completed);
        assert!(text.contains("devbox-local"));
        assert!(text.contains("── remote (tailscale) ──"));
        // Probed peer: online, session count, HTTPS URL.
        assert!(text.contains("devbox-remote-a"));
        assert!(text.contains("online"));
        assert!(text.contains("1 sess"));
        assert!(text.contains("https://devbox-remote-a.tailnet.ts.net"));
        // Offline peer: state and empty status.
        assert!(text.contains("devbox-remote-b"));
        assert!(text.contains("offline"));
    }

    #[test]
    fn devboxes_pane_notes_remote_discovery_failure() {
        let mut app = App::new();
        app.containers = vec![local("devbox-local")];
        app.remote_error = Some("tailscale status failed: not logged in".to_string());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(110, 40)).unwrap();
        let completed = term.draw(|f| render(f, &mut app)).unwrap();
        let text = screen(&completed);
        assert!(text.contains("devbox-local"));
        assert!(text.contains("remote devboxes unavailable"));
    }

    #[test]
    fn devboxes_pane_empty_state_mentions_remote_error() {
        let mut app = App::new();
        app.remote_error = Some("failed to run tailscale: no such file".to_string());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(110, 40)).unwrap();
        let completed = term.draw(|f| render(f, &mut app)).unwrap();
        let text = screen(&completed);
        assert!(text.contains("No devbox containers"));
        assert!(text.contains("failed to run tailscale"));
    }
}
