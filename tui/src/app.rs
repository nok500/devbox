use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use crate::docker::{self, Container};
use crate::prune::{self, Phase, PruneView};
use crate::ui;

/// Outcome of a background docker action, reported to the UI.
pub enum Outcome {
    Ok(String),
    Err(String),
    /// Prune candidate collection finished (background thread).
    PruneItems(Result<Vec<prune::Item>, String>),
    /// Prune plan execution finished (background thread).
    PruneDone(Vec<prune::PruneResult>),
}

/// How long a success message (e.g. "Started foo") stays in the footer
/// before it is replaced by the default keybinding hint.
const STATUS_TTL: Duration = Duration::from_secs(3);

/// Origin of the current footer error: list errors clear on the next
/// successful refresh, action errors persist until the next outcome.
#[derive(Clone, Copy, PartialEq)]
enum ErrorKind {
    List,
    Action,
}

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
    error_kind: ErrorKind,
    pub should_quit: bool,
    /// Some while the prune view is open.
    pub prune: Option<PruneView>,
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
            error_kind: ErrorKind::List,
            should_quit: false,
            prune: None,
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
                if self.error_kind == ErrorKind::List {
                    self.error = None;
                }
            }
            Err(err) => {
                self.error = Some(err);
                self.error_kind = ErrorKind::List;
            }
        }
        let len = self.containers.len();
        if len == 0 {
            self.selected = None;
        } else {
            let idx = self.selected.unwrap_or(0).min(len - 1);
            self.selected = Some(idx);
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
                    self.error_kind = ErrorKind::Action;
                }
                Outcome::PruneItems(Ok(items)) => {
                    if let Some(pv) = &mut self.prune {
                        pv.items = items;
                        pv.cursor = 0;
                        pv.scroll = 0;
                        pv.phase = Phase::Selecting;
                        self.error = None;
                    }
                }
                Outcome::PruneItems(Err(err)) => {
                    if let Some(pv) = &mut self.prune {
                        pv.phase = Phase::Selecting;
                    }
                    self.error = Some(err);
                    self.error_kind = ErrorKind::Action;
                }
                Outcome::PruneDone(results) => {
                    if let Some(pv) = &mut self.prune {
                        pv.results = results;
                        pv.phase = Phase::Done;
                    }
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
        self.error = None;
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

    // --- prune view ---------------------------------------------------------

    fn open_prune(&mut self) {
        self.prune = Some(PruneView::loading());
        self.error = None;
        self.spawn_prune_collect();
    }

    fn spawn_prune_collect(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let outcome = match prune::collect() {
                Ok(items) => Outcome::PruneItems(Ok(items)),
                Err(err) => Outcome::PruneItems(Err(err)),
            };
            let _ = tx.send(outcome);
        });
    }

    pub fn on_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        if code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL) {
            self.should_quit = true;
            return;
        }
        if self.prune.is_some() {
            self.on_prune_key(code);
            return;
        }
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('j') | KeyCode::Down => self.move_down(),
            KeyCode::Char('k') | KeyCode::Up => self.move_up(),
            KeyCode::Char('s') | KeyCode::Enter => self.toggle(),
            KeyCode::Char('p') => self.open_prune(),
            _ => {}
        }
    }

    fn on_prune_key(&mut self, code: KeyCode) {
        let phase = match &self.prune {
            Some(pv) => pv.phase,
            None => return,
        };
        // Flags let us leave the view borrow before touching the rest of App.
        let mut close = false;
        let mut execute = false;
        let mut rescan = false;
        let mut nothing_selected = false;
        if let Some(pv) = &mut self.prune {
            match phase {
                Phase::Loading | Phase::Executing => {} // busy; ctrl-c still quits
                Phase::Selecting => match code {
                    KeyCode::Char('j') | KeyCode::Down => pv.move_down(),
                    KeyCode::Char('k') | KeyCode::Up => pv.move_up(),
                    KeyCode::Char(' ') => pv.toggle_cursor(),
                    KeyCode::Char('a') => pv.toggle_all(),
                    KeyCode::Enter => {
                        if pv.selected_count() == 0 {
                            nothing_selected = true;
                        } else {
                            // Plan building is pure over the collected
                            // snapshot, so it runs synchronously here.
                            let plan = prune::build_plan(&pv.items);
                            pv.plan = Some(plan);
                            pv.phase = Phase::Confirming;
                        }
                    }
                    KeyCode::Char('q') | KeyCode::Esc => close = true,
                    _ => {}
                },
                Phase::Confirming => match code {
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        execute = pv.plan.is_some();
                        if execute {
                            pv.phase = Phase::Executing;
                        }
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Char('q') => {
                        pv.plan = None;
                        pv.phase = Phase::Selecting;
                    }
                    _ => {}
                },
                Phase::Done => match code {
                    KeyCode::Enter | KeyCode::Char('r') => rescan = true,
                    KeyCode::Char('q') | KeyCode::Esc => close = true,
                    _ => {}
                },
            }
        }
        if close {
            self.prune = None;
            self.refresh();
            return;
        }
        if nothing_selected {
            self.status =
                Some("nothing selected - press space to toggle items".to_string());
            self.status_set_at = Some(Instant::now());
        }
        if execute {
            self.error = None;
            let plan = match &self.prune {
                Some(pv) => pv.plan.clone(),
                None => return,
            };
            if let Some(plan) = plan {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let results = prune::execute(&plan);
                    let _ = tx.send(Outcome::PruneDone(results));
                });
            }
            return;
        }
        if rescan {
            if let Some(pv) = &mut self.prune {
                pv.reset_for_scan();
            }
            self.spawn_prune_collect();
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