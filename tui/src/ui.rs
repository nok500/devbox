use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Cell, Paragraph, Row, Table},
    Frame,
};

use crate::app::App;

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

pub fn render(frame: &mut Frame, app: &App) {
    let chunks =
        Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).split(frame.area());
    let (body, footer_area) = (chunks[0], chunks[1]);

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
        Line::from(Span::styled(
            " j/k or arrows: move | s/enter: start-stop | q: quit | refreshes every 2s ",
            Style::new().fg(Color::DarkGray),
        ))
    };
    frame.render_widget(footer, footer_area);
}