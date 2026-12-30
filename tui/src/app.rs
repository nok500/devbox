use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use crate::docker::{self, Container};
use crate::ui;

/// Outcome of a background docker action (start/stop), reported to the UI.
pub enum Outcome {
    Ok(String),
    Err(String),
}

/// How long a success message (e.g. "Started foo") stays in the footer
/// before it is replaced by the default keybinding hint.
const STATUS_TTL: Duration = Duration::from_secs(3);

pub struct App {
    pub containers: Vec<Container>,
    pub selected: Option<usize>,
    /// Transient success message shown in the footer.
    pub status: Option<String>,
    /// When `status` was set; dropped from the footer after `STATUS_TTL`.
    status_set_at: Option<Instant>,
    /// Set while a start/stop action is running in the background.
    pub pending: Option<String>,
    /// Error message (docker failure or action failure) shown in the footer.
    pub error: Option<String>,
    pub should_quit: bool,
    tx: mpsc::Sender<Outcome>,
    rx: mpsc::Receiver<Outcome>,
}

impl App {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            containers: Vec::new(),
            selected: None,
            status: None,
            status_set_at: None,
            pending: None,
            error: None,
            should_quit: false,
            tx,
            rx,
        }
    }

    /// Re-read the devbox container list from docker, keeping the selection
    /// valid when the list changes underneath us.
    pub fn refresh(&mut self) {
        match docker::list() {
            Ok(containers) => {
                self.containers = containers;
                self.error = None;
                let len = self.containers.len();
                if len == 0 {
                    self.selected = None;
                } else {
                    let idx = self.selected.unwrap_or(0).min(len - 1);
                    self.selected = Some(idx);
                }
            }
            Err(err) => self.error = Some(err),
        }
    }

    fn drain_outcomes(&mut self) {
        while let Ok(outcome) = self.rx.try_recv() {
            self.pending = None;
            match outcome {
                Outcome::Ok(msg) => {
                    self.status = Some(msg);
                    self.status_set_at = Some(Instant::now());
                    self.error = None;
                }
                Outcome::Err(msg) => {
                    self.status = None;
                    self.status_set_at = None;
                    self.error = Some(msg);
                }
            }
            self.refresh();
        }
    }

    /// Drop the footer success message once it has aged out, so "Started foo"
    /// does not linger forever.
    fn expire_status(&mut self) {
        if let Some(at) = self.status_set_at {
            if at.elapsed() >= STATUS_TTL {
                self.status = None;
                self.status_set_at = None;
            }
        }
    }

    fn move_down(&mut self) {
        let len = self.containers.len();
        if len == 0 {
            return;
        }
        self.selected = Some(match self.selected {
            Some(i) if i + 1 < len => i + 1,
            _ => 0,
        });
    }

    fn move_up(&mut self) {
        let len = self.containers.len();
        if len == 0 {
            return;
        }
        self.selected = Some(match self.selected {
            Some(i) if i > 0 => i - 1,
            _ => len - 1,
        });
    }

    /// Start or stop the selected container depending on its current state.
    /// Runs docker in a background thread so the UI keeps rendering; further
    /// toggles are ignored while one is in flight.
    fn toggle(&mut self) {
        if self.pending.is_some() {
            return;
        }
        let Some(idx) = self.selected else { return };
        let Some(container) = self.containers.get(idx) else {
            return;
        };
        let verb = if container.state == "running" {
            "stop"
        } else {
            "start"
        };
        let id = container.id.clone();
        let name = container.name.clone();
        self.pending = Some(format!("{verb}ing {name}..."));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let outcome = match docker::run_action(verb, &id, &name) {
                Ok(msg) => Outcome::Ok(msg),
                Err(err) => Outcome::Err(err),
            };
            let _ = tx.send(outcome);
        });
    }

    pub fn on_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => self.should_quit = true,
            KeyCode::Char('j') | KeyCode::Down => self.move_down(),
            KeyCode::Char('k') | KeyCode::Up => self.move_up(),
            KeyCode::Char('s') | KeyCode::Enter => self.toggle(),
            _ => {}
        }
    }

    pub fn run(&mut self, terminal: &mut ratatui::DefaultTerminal) -> std::io::Result<()> {
        loop {
            self.expire_status();
            terminal.draw(|frame| ui::render(frame, self))?;
            if self.should_quit {
                return Ok(());
            }
            self.drain_outcomes();
            // Poll for keys, but wake early once a status message is about
            // to expire so the footer reverts to the hint on time.
            let timeout = match self.status_set_at {
                Some(at) => STATUS_TTL
                    .saturating_sub(at.elapsed())
                    .min(Duration::from_secs(2)),
                None => Duration::from_secs(2),
            };
            if event::poll(timeout)? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        self.on_key(key.code, key.modifiers);
                    }
                }
            } else {
                // Idle tick (or status-expiry wake): keep the dashboard fresh.
                self.refresh();
            }
        }
    }
}