use std::io::Write;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use crate::docker::{self, Container};
use crate::prune::{self, Phase, PruneView};
use crate::ui;
use crate::workspace::{self, Action, LauncherView, OutputMsg, Phase as LauncherPhase};

/// Outcome of a background docker action, reported to the UI.
pub enum Outcome {
    Ok(String),
    Err(String),
    /// Prune candidate collection finished (background thread).
    PruneItems(Result<Vec<prune::Item>, String>),
    /// Prune plan execution finished (background thread).
    PruneDone(Vec<prune::PruneResult>),
    /// Captured output of a bash CLI invocation (stop/rm/status).
    CmdOutput {
        title: String,
        output: String,
        ok: bool,
    },
}

/// Top-level view: the workspace launcher is the root; the container
/// dashboard lives one level down (`d` from the launcher, `q` back).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Launcher,
    Dashboard,
}

/// A bash CLI invocation to run with the terminal suspended (stdio
/// inherited), e.g. `devbox up <path>` or `devbox logs <path> -f`.
pub struct ExecSpec {
    pub args: Vec<String>,
    /// Stay on the main screen after the child exits and wait for Enter, so
    /// long output (up, logs) can be read and scrolled before returning.
    pub pause_after: bool,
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
    pub mode: Mode,
    pub launcher: LauncherView,
    /// devbox bash CLI path used for suspend-exec actions; exported as
    /// `DEVBOX_CLI` by the CLI when it launches the TUI.
    cli_path: String,
    /// Set by key handling, consumed by the event loop where the terminal
    /// is available for suspending it around the child process.
    pending_exec: Option<ExecSpec>,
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
        let cli_path = std::env::var("DEVBOX_CLI").unwrap_or_else(|_| "devbox".to_string());
        Self {
            mode: Mode::Launcher,
            launcher: LauncherView::new(),
            cli_path,
            pending_exec: None,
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
    /// valid when the list changes underneath us, and rebuild the launcher's
    /// workspace list (keeping the focused workspace focused).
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
        let focus = self.launcher.current().map(|w| w.path.clone());
        self.launcher.items = workspace::build(&self.containers);
        if !self.launcher.filter.is_empty() {
            self.launcher.recompute_filtered();
        }
        if let Some(path) = focus {
            self.launcher.focus_path(&path);
        }
        // Defensive: keep the cursor inside the (possibly shrunken) list.
        let vis_len = self.launcher.visible().len();
        if self.launcher.cursor >= vis_len {
            self.launcher.cursor = vis_len.saturating_sub(1);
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
                    // A stopped container just got started from the launcher
                    // menu: continue with the shell that was waiting on it.
                    if let Some(path) = self.launcher.start_then_shell.take() {
                        self.pending_exec = Some(ExecSpec {
                            args: vec!["shell".to_string(), path],
                            pause_after: false,
                        });
                    }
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
                Outcome::CmdOutput { title, output, ok } => {
                    self.launcher.output = Some(OutputMsg {
                        title,
                        lines: output.lines().map(str::to_string).collect(),
                        ok,
                    });
                    self.launcher.phase = LauncherPhase::Output;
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

    /// Run `docker <verb> <id>` in a background thread so the UI keeps
    /// rendering; further actions are ignored while one is in flight.
    fn spawn_docker_action(&mut self, verb: &str, id: &str, name: &str) {
        if self.pending.is_some() {
            return;
        }
        let participle = match verb {
            "start" => "Starting",
            "stop" => "Stopping",
            _ => "Running",
        };
        self.error = None;
        self.pending = Some(format!("{participle} {name}..."));
        let tx = self.tx.clone();
        let verb = verb.to_string();
        let id = id.to_string();
        let name = name.to_string();
        std::thread::spawn(move || {
            let outcome = match docker::run_action(&verb, &id, &name) {
                Ok(msg) => Outcome::Ok(msg),
                Err(err) => Outcome::Err(err),
            };
            let _ = tx.send(outcome);
        });
    }

    /// Start or stop the selected dashboard container depending on its state.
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
        self.spawn_docker_action(verb, &id, &name);
    }

    /// Start or stop the highlighted launcher workspace's container.
    fn toggle_launcher_container(&mut self) {
        if self.pending.is_some() {
            return;
        }
        let target = self
            .launcher
            .current()
            .and_then(|ws| ws.container.as_ref())
            .map(|c| (c.state == "running", c.id.clone(), c.name.clone()));
        let Some((running, id, name)) = target else {
            return;
        };
        let verb = if running { "stop" } else { "start" };
        self.spawn_docker_action(verb, &id, &name);
    }

    /// Run `devbox <verb> <path>` in the background with captured output
    /// (stop/rm/status). These need no terminal interaction, and going
    /// through the bash CLI keeps its exact semantics (e.g. the graceful
    /// rex stop before docker stop/rm).
    fn spawn_cli_capture(&mut self, verb: &str, path: &str) {
        let cli = self.cli_path.clone();
        let verb = verb.to_string();
        let path = path.to_string();
        let tx = self.tx.clone();
        self.error = None;
        self.pending = Some(format!("{verb} {path}..."));
        std::thread::spawn(move || {
            let outcome = match std::process::Command::new(&cli)
                .arg(&verb)
                .arg(&path)
                .output()
            {
                Ok(out) => {
                    let mut text = String::from_utf8_lossy(&out.stdout)
                        .trim_end()
                        .to_string();
                    let stderr = String::from_utf8_lossy(&out.stderr)
                        .trim_end()
                        .to_string();
                    if !stderr.is_empty() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&stderr);
                    }
                    Outcome::CmdOutput {
                        title: format!("devbox {verb}"),
                        output: text,
                        ok: out.status.success(),
                    }
                }
                Err(err) => Outcome::CmdOutput {
                    title: format!("devbox {verb}"),
                    output: err.to_string(),
                    ok: false,
                },
            };
            let _ = tx.send(outcome);
        });
    }

    // --- launcher -----------------------------------------------------------

    fn on_launcher_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        match self.launcher.phase {
            LauncherPhase::Browse => match code {
                KeyCode::Char('j') | KeyCode::Down => self.launcher.move_down(),
                KeyCode::Char('k') | KeyCode::Up => self.launcher.move_up(),
                KeyCode::Char('/') => self.launcher.enter_filter(),
                KeyCode::Enter => {
                    self.launcher.open_menu();
                }
                KeyCode::Char('u') => self.start_action(Action::Up),
                KeyCode::Char('s') => self.toggle_launcher_container(),
                KeyCode::Char('d') => {
                    self.mode = Mode::Dashboard;
                    self.refresh();
                }
                KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
                _ => {}
            },
            LauncherPhase::Filter => match code {
                // Ctrl-combos are navigation/quit, not filter characters.
                KeyCode::Char(_) if modifiers.contains(KeyModifiers::CONTROL) => {}
                KeyCode::Char(c) => self.launcher.push_filter_char(c),
                KeyCode::Backspace => self.launcher.pop_filter_char(),
                KeyCode::Esc => self.launcher.clear_filter(),
                KeyCode::Down => self.launcher.move_down(),
                KeyCode::Up => self.launcher.move_up(),
                KeyCode::Enter => {
                    self.launcher.open_menu();
                }
                _ => {}
            },
            LauncherPhase::Menu => match code {
                KeyCode::Char('j') | KeyCode::Down => self.launcher.move_menu_down(),
                KeyCode::Char('k') | KeyCode::Up => self.launcher.move_menu_up(),
                KeyCode::Enter => self.run_menu_action(),
                KeyCode::Char('q') | KeyCode::Esc => self.launcher.close_menu(),
                _ => {}
            },
            LauncherPhase::ConfirmRm => match code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.confirm_rm(),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Char('q') => {
                    self.launcher.phase = LauncherPhase::Menu;
                }
                _ => {}
            },
            LauncherPhase::Output => match code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') => {
                    self.launcher.output = None;
                    self.launcher.close_menu();
                }
                _ => {}
            },
        }
    }

    fn run_menu_action(&mut self) {
        let Some(action) = self.launcher.menu_action() else {
            return;
        };
        let Some(ws) = self.launcher.current().cloned() else {
            return;
        };
        self.dispatch_action(action, ws);
    }

    /// Quick-key entry point: run an action directly on the highlighted
    /// workspace when it is available there.
    fn start_action(&mut self, action: Action) {
        let Some(ws) = self.launcher.current().cloned() else {
            return;
        };
        if !action.available(&ws) {
            self.status = Some(format!("{}: not available for this workspace", action.label()));
            self.status_set_at = Some(Instant::now());
            return;
        }
        self.dispatch_action(action, ws);
    }

    fn dispatch_action(&mut self, action: Action, ws: workspace::Workspace) {
        match action {
            Action::Rm => {
                self.launcher.phase = LauncherPhase::ConfirmRm;
            }
            Action::Up => {
                self.launcher.close_menu();
                self.pending_exec = Some(ExecSpec {
                    args: vec!["up".to_string(), ws.path],
                    pause_after: true,
                });
            }
            Action::Shell => {
                self.launcher.close_menu();
                if ws.running() {
                    self.pending_exec = Some(ExecSpec {
                        args: vec!["shell".to_string(), ws.path],
                        pause_after: false,
                    });
                } else if let Some(c) = &ws.container {
                    // Stopped container: start it in the background; the
                    // outcome handler picks up the pending shell exec.
                    self.launcher.start_then_shell = Some(ws.path);
                    self.spawn_docker_action("start", &c.id, &c.name);
                }
            }
            Action::Start => {
                self.launcher.close_menu();
                if let Some(c) = &ws.container {
                    self.spawn_docker_action("start", &c.id, &c.name);
                }
            }
            Action::Logs => {
                self.launcher.close_menu();
                self.pending_exec = Some(ExecSpec {
                    args: vec!["logs".to_string(), ws.path],
                    pause_after: true,
                });
            }
            Action::LogsFollow => {
                self.launcher.close_menu();
                self.pending_exec = Some(ExecSpec {
                    args: vec!["logs".to_string(), ws.path, "-f".to_string()],
                    pause_after: true,
                });
            }
            Action::Status => {
                self.launcher.close_menu();
                self.spawn_cli_capture("status", &ws.path);
            }
            Action::Stop => {
                self.launcher.close_menu();
                self.spawn_cli_capture("stop", &ws.path);
            }
        }
    }

    fn confirm_rm(&mut self) {
        let Some(ws) = self.launcher.current().cloned() else {
            return;
        };
        self.launcher.close_menu();
        self.spawn_cli_capture("rm", &ws.path);
    }

    /// Suspend the TUI (leave raw mode + alternate screen), run the bash CLI
    /// with inherited stdio so it can own the terminal, then re-enter and
    /// force a full redraw.
    fn suspend_exec(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        spec: &ExecSpec,
    ) -> std::io::Result<()> {
        // While the child owns the terminal in canonical mode, Ctrl-C
        // signals the whole foreground process group - including this TUI
        // (the child shares our process group). Ignore SIGINT here; the
        // child resets it to the default disposition in pre_exec below.
        #[cfg(unix)]
        let saved_sigint = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };

        // Leave raw mode + alternate screen so the child can use the
        // terminal natively (prompts, ^C, scrollback for long output).
        crossterm::terminal::disable_raw_mode()?;
        crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::LeaveAlternateScreen,
            crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
            crossterm::cursor::MoveTo(0, 0),
            crossterm::cursor::Show,
        )?;
        std::io::stdout().flush()?;

        let mut cmd = std::process::Command::new(&self.cli_path);
        cmd.args(&spec.args);
        cmd.stdin(std::process::Stdio::inherit());
        cmd.stdout(std::process::Stdio::inherit());
        cmd.stderr(std::process::Stdio::inherit());
        // SAFETY: the closure only calls async-signal-safe functions
        // (signal, sigemptyset, sigaddset, sigprocmask), as required when
        // running after fork() in a multi-threaded process.
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                // fork+exec inherits our SIG_IGN disposition; restore the
                // default so the child sees Ctrl-C normally.
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGINT);
                libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
                Ok(())
            });
        }
        let status = cmd.status();

        // Always restore the terminal, even if the child failed to spawn.
        if spec.pause_after {
            // Stay on the main screen so the output can be read and
            // scrolled before returning to the TUI.
            let tail = match status.as_ref().ok().and_then(|s| s.code()) {
                Some(0) => "ok".to_string(),
                Some(code) => format!("exit {code}"),
                None => "signal".to_string(),
            };
            writeln!(
                std::io::stdout(),
                "\n-- devbox {} finished ({tail}) - press Enter to return --",
                spec.args.first().map(String::as_str).unwrap_or("?")
            )?;
            std::io::stdout().flush()?;
            let mut enter = String::new();
            let _ = std::io::stdin().read_line(&mut enter);
        }
        crossterm::terminal::enable_raw_mode()?;
        crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::EnterAlternateScreen
        )?;
        std::io::stdout().flush()?;
        #[cfg(unix)]
        unsafe {
            libc::signal(libc::SIGINT, saved_sigint);
        }

        // Reset ratatui's back buffer so the next draw repaints everything.
        terminal.clear()?;

        status?;
        self.refresh();
        Ok(())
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
        match self.mode {
            Mode::Dashboard => self.on_dashboard_key(code),
            Mode::Launcher => self.on_launcher_key(code, modifiers),
        }
    }

    fn on_dashboard_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.mode = Mode::Launcher,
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
            // Actions that hand the terminal to the bash CLI (up/shell/logs)
            // were queued by key handling; run them here, where the terminal
            // is available.
            if let Some(spec) = self.pending_exec.take() {
                self.suspend_exec(terminal, &spec)?;
            }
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
                // Idle tick (or status-expiry wake): keep the lists fresh.
                self.refresh();
            }
        }
    }
}