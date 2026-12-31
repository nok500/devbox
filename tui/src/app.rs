use std::io::{BufRead, Write};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

use crossterm::event::{
    self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

use crate::browser::DirBrowser;
use crate::docker::{self, Container};
use crate::images::{self, DevboxImage};
use crate::prune::{self, Phase, PruneView};
use crate::ui;

/// Outcome of a background task, reported to the UI.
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
    /// One line of `devbox up` output, streamed into the up-console.
    UpLine(String),
    /// `devbox up` finished; the exit code (None when signalled).
    UpDone(Option<i32>),
}

/// Which pane the cursor is in (tab / shift-tab cycles).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    /// Top pane, line 1: implicit CWD target.
    Workspaces,
    /// Top pane, line 2+: always-loaded ranger Miller-column browser.
    Browse,
    /// Middle pane: available devbox images (informational).
    Images,
    /// Bottom pane: all devbox containers (like `devbox ls`).
    Devboxes,
}

/// Actions in the devboxes pane's container menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Start,
    Shell,
    Logs,
    LogsFollow,
    Status,
    Stop,
    Rm,
}

impl Action {
    pub const ALL: [Action; 7] = [
        Action::Start,
        Action::Shell,
        Action::Logs,
        Action::LogsFollow,
        Action::Status,
        Action::Stop,
        Action::Rm,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Action::Start => "start",
            Action::Shell => "shell",
            Action::Logs => "logs",
            Action::LogsFollow => "logs -f",
            Action::Status => "status",
            Action::Stop => "stop",
            Action::Rm => "rm",
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Action::Start => "start the existing container",
            Action::Shell => "interactive bash in the container",
            Action::Logs => "last 100 lines of rex server logs",
            Action::LogsFollow => "follow rex server logs",
            Action::Status => "rex & tailscale status",
            Action::Stop => "gracefully stop rex + container",
            Action::Rm => "stop and remove the container",
        }
    }

    /// Whether the action makes sense for a container in `state`.
    pub fn available(&self, state: &str) -> bool {
        match self {
            Action::Start => state != "running",
            // shell auto-starts a stopped container, so it works in any state.
            Action::Shell => true,
            // logs/status/stop need rex to be alive.
            Action::Logs | Action::LogsFollow | Action::Status | Action::Stop => {
                state == "running"
            }
            Action::Rm => true,
        }
    }

    pub fn available_for(state: &str) -> Vec<Action> {
        Action::ALL
            .into_iter()
            .filter(|a| a.available(state))
            .collect()
    }
}

/// Captured output of a bash CLI invocation (stop/rm/status).
#[derive(Clone)]
pub struct OutputMsg {
    pub title: String,
    pub lines: Vec<String>,
    pub ok: bool,
}

/// States of the top pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopPhase {
    /// Default view: line 1 (CWD) + always-loaded ranger browser below it.
    Normal,
    /// Typing a fuzzy filter inside the ranger directory browser (`/`).
    DirFilter,
    /// Image picker popup for starting `up`.
    ImagePick,
    /// The up-console: captured `devbox up` output.
    Console,
}

/// Phases of the bottom (devboxes) pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomPhase {
    Browse,
    Menu,
    ConfirmRm,
    Output,
}

/// The up-console: `devbox up` output captured and streamed into the top
/// pane (instead of handing the terminal to the CLI).
pub struct UpConsole {
    pub workspace: String,
    pub image: String,
    pub lines: Vec<String>,
    pub running: bool,
    pub exit_code: Option<i32>,
    /// Highlighted lines extracted from a finished run (the Tailscale info
    /// block the bash CLI prints).
    pub summary: Vec<String>,
}

impl UpConsole {
    fn new(workspace: String, image: String) -> Self {
        Self {
            workspace,
            image,
            lines: Vec::new(),
            running: true,
            exit_code: None,
            summary: Vec::new(),
        }
    }

    fn push_line(&mut self, line: String) {
        // Cap the buffer so a chatty build log cannot grow without bound.
        const MAX_LINES: usize = 4000;
        if self.lines.len() >= MAX_LINES {
            let drop = self.lines.len() + 1 - MAX_LINES;
            self.lines.drain(..drop);
        }
        self.lines.push(line);
    }
}

/// Highlighted lines from a finished `up`: the Tailscale info block the bash
/// CLI prints (`Tailscale Name`/`URL`, `Connect`, `Login URL`).
fn extract_summary(lines: &[String]) -> Vec<String> {
    const MARKERS: [&str; 4] = [
        "Tailscale Name:",
        "Tailscale URL:",
        "Connect:",
        "Login URL:",
    ];
    lines
        .iter()
        .filter(|l| MARKERS.iter().any(|m| l.contains(m)))
        .filter(|l| !l.trim().is_empty())
        .cloned()
        .collect()
}

/// The bottom pane's popup/menu state.
pub struct BottomView {
    pub phase: BottomPhase,
    /// Actions + cursor for the container menu popup.
    pub menu: Vec<Action>,
    pub menu_cursor: usize,
    /// Captured CLI output shown in the Output phase.
    pub output: Option<OutputMsg>,
    /// First visible row (scroll window), adjusted while rendering.
    pub scroll: usize,
    /// Workspace path (or container name) waiting for `docker start` to
    /// finish, after which `shell` is exec'd automatically.
    pub start_then_shell: Option<String>,
}

impl BottomView {
    fn new() -> Self {
        Self {
            phase: BottomPhase::Browse,
            menu: Vec::new(),
            menu_cursor: 0,
            output: None,
            scroll: 0,
            start_then_shell: None,
        }
    }
}

/// The image picker popup offered when starting `up`.
pub struct ImagePickView {
    /// Workspace path the `up` will target (highlighted row, or an fzf pick).
    pub path: String,
    pub images: Vec<DevboxImage>,
    pub cursor: usize,
}

/// A bash CLI invocation to run with the terminal suspended (stdio
/// inherited), e.g. `devbox shell <path>` or `devbox logs <path> -f`.
pub struct ExecSpec {
    pub args: Vec<String>,
    /// Stay on the main screen after the child exits and wait for Enter, so
    /// long output (logs) can be read and scrolled before returning.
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

/// What to hand to `devbox <verb>` for a container: its workspace path when
/// the label is present, else the container name (both resolve in the CLI).
fn shell_target(c: &Container) -> String {
    if c.workspace.is_empty() {
        c.name.clone()
    } else {
        c.workspace.clone()
    }
}

pub struct App {
    pub focus: Pane,
    /// Current working directory (implicit `up` target on line 1).
    pub cwd: String,
    pub top_phase: TopPhase,
    /// Ranger-style Miller-column directory browser (always loaded in the top pane).
    pub browser: DirBrowser,
    /// Some while an `up` is streaming (or its console is open).
    pub console: Option<UpConsole>,
    /// Process group id of the running `up` (setsid'd), for kill-on-quit.
    pub up_pid: Option<u32>,
    pub image_pick: Option<ImagePickView>,
    /// Middle pane: available devbox images.
    pub images: Vec<DevboxImage>,
    pub image_cursor: usize,
    pub image_scroll: usize,
    /// Bounding rects of the clickable panes:
    /// `[Workspaces, Browse, Images, Devboxes]`, updated on every draw.
    pub pane_rects: [Rect; 4],
    /// Bottom pane: all devbox containers.
    pub containers: Vec<Container>,
    pub selected: Option<usize>,
    pub bottom: BottomView,
    /// Transient success message shown in the footer.
    pub status: Option<String>,
    /// When `status` was set; dropped from the footer after `STATUS_TTL`.
    status_set_at: Option<Instant>,
    /// Set while a background action is running.
    pub pending: Option<String>,
    /// Error message (docker failure or action failure) shown in the footer.
    pub error: Option<String>,
    error_kind: ErrorKind,
    pub should_quit: bool,
    /// Some while the prune view is open.
    pub prune: Option<PruneView>,
    /// devbox bash CLI path used for actions; exported as `DEVBOX_CLI` by
    /// the CLI when it launches the TUI.
    cli_path: String,
    /// Set by key handling, consumed by the event loop where the terminal
    /// is available for suspending it around the child process.
    pending_exec: Option<ExecSpec>,
    /// Set by the first `g` of a ranger-style prefix (`gg`, `gh`, `gr`, `gc`);
    /// the next key completes or cancels it.
    pending_g: bool,
    /// Set by the first `z` of a ranger-style toggle (`zh` for hidden files).
    pending_z: bool,
    /// Ranger-style numeric prefix (`10j`, `2J`, `30%`, `5gg`): digits
    /// accumulate here and the next key consumes it.
    pub quant: String,
    tx: mpsc::Sender<Outcome>,
    rx: mpsc::Receiver<Outcome>,
}

impl App {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let cli_path =
            std::env::var("DEVBOX_CLI").unwrap_or_else(|_| "devbox".to_string());
        let start_dir =
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let cwd = start_dir.to_string_lossy().into_owned();
        Self {
            focus: Pane::Workspaces,
            cwd,
            top_phase: TopPhase::Normal,
            browser: DirBrowser::open(start_dir),
            console: None,
            up_pid: None,
            image_pick: None,
            images: Vec::new(),
            image_cursor: 0,
            image_scroll: 0,
            pane_rects: [Rect::default(); 4],
            containers: Vec::new(),
            selected: None,
            bottom: BottomView::new(),
            status: None,
            status_set_at: None,
            pending: None,
            error: None,
            error_kind: ErrorKind::List,
            should_quit: false,
            prune: None,
            cli_path,
            pending_exec: None,
            pending_g: false,
            pending_z: false,
            quant: String::new(),
            tx,
            rx,
        }
    }

    /// Re-read the devbox container list and image list, keeping selections
    /// valid when the lists change underneath us, and rebuild the top pane's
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
        // Middle pane: best effort; a stale list beats an empty one when
        // docker hiccups (the container-list error above already surfaces).
        if let Ok(images) = images::available(&self.cli_path) {
            self.images = images;
            let len = self.images.len();
            if len == 0 {
                self.image_cursor = 0;
            } else {
                self.image_cursor = self.image_cursor.min(len - 1);
            }
        }
    }

    fn drain_outcomes(&mut self) {
        while let Ok(outcome) = self.rx.try_recv() {
            match outcome {
                Outcome::Ok(msg) => {
                    self.pending = None;
                    self.status = Some(msg);
                    self.status_set_at = Some(Instant::now());
                    self.error = None;
                    // A stopped container was just started from the devboxes
                    // menu: continue with the shell that was waiting on it.
                    if let Some(target) = self.bottom.start_then_shell.take() {
                        self.pending_exec = Some(ExecSpec {
                            args: vec!["shell".to_string(), target],
                            pause_after: false,
                        });
                    }
                }
                Outcome::Err(msg) => {
                    self.pending = None;
                    self.status = None;
                    self.status_set_at = None;
                    self.error = Some(msg);
                    self.error_kind = ErrorKind::Action;
                }
                Outcome::PruneItems(Ok(items)) => {
                    self.pending = None;
                    if let Some(pv) = &mut self.prune {
                        pv.items = items;
                        pv.cursor = 0;
                        pv.scroll = 0;
                        pv.phase = Phase::Selecting;
                        self.error = None;
                    }
                }
                Outcome::PruneItems(Err(err)) => {
                    self.pending = None;
                    if let Some(pv) = &mut self.prune {
                        pv.phase = Phase::Selecting;
                    }
                    self.error = Some(err);
                    self.error_kind = ErrorKind::Action;
                }
                Outcome::PruneDone(results) => {
                    self.pending = None;
                    if let Some(pv) = &mut self.prune {
                        pv.results = results;
                        pv.phase = Phase::Done;
                    }
                }
                Outcome::CmdOutput { title, output, ok } => {
                    self.pending = None;
                    self.bottom.output = Some(OutputMsg {
                        title,
                        lines: output.lines().map(str::to_string).collect(),
                        ok,
                    });
                    self.bottom.phase = BottomPhase::Output;
                }
                Outcome::UpLine(line) => {
                    if let Some(console) = &mut self.console {
                        if console.running {
                            console.push_line(line);
                        }
                    }
                }
                Outcome::UpDone(code) => {
                    if let Some(console) = &mut self.console {
                        console.running = false;
                        console.exit_code = code;
                        console.summary = extract_summary(&console.lines);
                    }
                    self.up_pid = None;
                    self.refresh();
                }
            }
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

    /// Run `devbox <verb> <target>` in the background with captured output
    /// (stop/rm/status). These need no terminal interaction, and going
    /// through the bash CLI keeps its exact semantics (e.g. the graceful
    /// rex stop before docker stop/rm).
    fn spawn_cli_capture(&mut self, verb: &str, target: &str) {
        let cli = self.cli_path.clone();
        let verb = verb.to_string();
        let target = target.to_string();
        let tx = self.tx.clone();
        self.error = None;
        self.pending = Some(format!("{verb} {target}..."));
        std::thread::spawn(move || {
            let outcome = match std::process::Command::new(&cli)
                .arg(&verb)
                .arg(&target)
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

    // --- top pane (workspaces + up-console) ---------------------------------

    fn cycle_focus(&mut self, dir: i32) {
        let panes = [Pane::Workspaces, Pane::Browse, Pane::Images, Pane::Devboxes];
        let idx = panes
            .iter()
            .position(|p| *p == self.focus)
            .unwrap_or(0);
        let next = (idx as i32 + dir).rem_euclid(panes.len() as i32) as usize;
        self.focus = panes[next];
    }

    /// Open the image picker for the implicit CWD target (line 1).
    fn begin_up_cwd(&mut self) {
        let path = self.cwd.clone();
        self.open_image_pick(path);
    }

    /// Open the image picker for `path` (shared by the highlighted row and
    /// the fzf path pick); confirms into `start_up(path, image)`.
    fn open_image_pick(&mut self, path: String) {
        match images::available(&self.cli_path) {
            Ok(imgs) => {
                self.image_pick = Some(ImagePickView {
                    path,
                    images: imgs,
                    cursor: 0,
                });
                self.top_phase = TopPhase::ImagePick;
            }
            Err(err) => {
                self.status = None;
                self.status_set_at = None;
                self.error = Some(err);
                self.error_kind = ErrorKind::Action;
            }
        }
    }

    fn on_image_pick_key(&mut self, code: KeyCode) {
        let len = self
            .image_pick
            .as_ref()
            .map(|p| p.images.len())
            .unwrap_or(0);
        match code {
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(pick) = &mut self.image_pick {
                    if len > 0 {
                        pick.cursor = if pick.cursor + 1 < len {
                            pick.cursor + 1
                        } else {
                            0
                        };
                    }
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(pick) = &mut self.image_pick {
                    if len > 0 {
                        pick.cursor = if pick.cursor > 0 {
                            pick.cursor - 1
                        } else {
                            len - 1
                        };
                    }
                }
            }
            KeyCode::Enter => self.confirm_image_pick(),
            KeyCode::Esc | KeyCode::Char('q') => {
                self.image_pick = None;
                self.top_phase = TopPhase::Normal;
            }
            _ => {}
        }
    }

    fn confirm_image_pick(&mut self) {
        let Some(pick) = &self.image_pick else {
            return;
        };
        let Some(img) = pick.images.get(pick.cursor) else {
            return;
        };
        let path = pick.path.clone();
        let reference = img.reference.clone();
        self.image_pick = None;
        self.start_up(path, reference);
    }

    /// Capture `devbox up <workspace> --image=<ref>` and stream it into the
    /// up-console. The child gets its own process group (setsid) so quitting
    /// can terminate the whole tree; its output is piped, never the terminal.
    fn start_up(&mut self, workspace: String, image: String) {
        let mut cmd = std::process::Command::new(&self.cli_path);
        cmd.args(["up", &workspace, "--image", &image]);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        // SAFETY: the closure only calls setsid(), which is
        // async-signal-safe, as required after fork() in a multi-threaded
        // process.
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                self.error = Some(format!("failed to start devbox up: {err}"));
                self.error_kind = ErrorKind::Action;
                self.top_phase = TopPhase::Normal;
                return;
            }
        };
        self.up_pid = Some(child.id());

        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        // One reader thread per pipe; the wait thread joins both before
        // reporting UpDone, so no line arrives after the console closes.
        let h_out = {
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed =
                                line.trim_end_matches(['\n', '\r']).to_string();
                            if tx.send(Outcome::UpLine(trimmed)).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
        };
        let h_err = {
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stderr);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed =
                                line.trim_end_matches(['\n', '\r']).to_string();
                            if tx.send(Outcome::UpLine(trimmed)).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
        };

        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            let _ = h_out.join();
            let _ = h_err.join();
            let code = status.ok().and_then(|s| s.code());
            let _ = tx.send(Outcome::UpDone(code));
        });

        self.console = Some(UpConsole::new(workspace, image));
        self.top_phase = TopPhase::Console;
        self.error = None;
    }

    /// Terminate a still-running `up` (its process group) so quitting does
    /// not orphan the devcontainer CLI.
    fn terminate_up_child(&mut self) {
        let Some(pid) = self.up_pid.take() else {
            return;
        };
        let running = self
            .console
            .as_ref()
            .is_some_and(|c| c.running);
        if !running {
            return;
        }
        #[cfg(unix)]
        unsafe {
            // The child was started with setsid(), so its pid is its own
            // process-group id.
            libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
        }
    }

    fn on_console_key(&mut self, code: KeyCode) {
        let Some(console) = &self.console else {
            return;
        };
        if console.running {
            // Output is streaming; only ctrl-c (quit) is honoured.
            return;
        }
        match code {
            // Attach: hand the terminal to `devbox shell <workspace>`.
            KeyCode::Char('a') => {
                let target = console.workspace.clone();
                self.pending_exec = Some(ExecSpec {
                    args: vec!["shell".to_string(), target],
                    pause_after: false,
                });
            }
            KeyCode::Enter | KeyCode::Char('q') | KeyCode::Esc => {
                self.console = None;
                self.top_phase = TopPhase::Normal;
                self.refresh();
            }
            _ => {}
        }
    }

    fn on_workspaces_key(&mut self, code: KeyCode) {
        match code {
            // Start `up` for the implicit CWD target (line 1).
            KeyCode::Enter | KeyCode::Char('u') | KeyCode::Char('l') | KeyCode::Right => {
                self.begin_up_cwd();
            }
            // Move down into the always-loaded ranger browser below line 1.
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Char('o') => {
                self.focus = Pane::Browse;
            }
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            _ => {}
        }
    }

    fn on_dir_browse_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        if let KeyCode::Char(c) = code {
            if c.is_ascii_digit() && !ctrl {
                if self.quant.len() < 5 {
                    self.quant.push(c);
                }
                return;
            }
        }
        if self.pending_z {
            self.pending_z = false;
            self.quant.clear();
            if code == KeyCode::Char('h') {
                self.browser.toggle_hidden();
            }
            return;
        }
        if self.pending_g {
            self.pending_g = false;
            let n = self.quant.parse::<usize>().unwrap_or(1).max(1);
            self.quant.clear();
            match code {
                KeyCode::Char('g') => self.browser.move_to_index(n - 1),
                KeyCode::Char('h') => {
                    if let Ok(home) = std::env::var("HOME") {
                        self.browser.jump_to(std::path::PathBuf::from(home));
                    }
                }
                KeyCode::Char('r') => self.browser.jump_to(std::path::PathBuf::from("/")),
                KeyCode::Char('c') => {
                    let initial = self.browser.initial_cwd.clone();
                    self.browser.jump_to(initial);
                }
                _ => {}
            }
            return;
        }

        let quant_n = self.quant.parse::<usize>().ok();
        let n = quant_n.unwrap_or(1).max(1);
        let mut keep_quant = false;
        let mut pick_path: Option<String> = None;

        match code {
            // Vertical motion (ranger-style, clamped).
            KeyCode::Char('j') | KeyCode::Down => self.browser.move_by(n as isize),
            KeyCode::Char('k') | KeyCode::Up => self.browser.move_by(-(n as isize)),
            KeyCode::Char('g') => {
                self.pending_g = true;
                keep_quant = true;
            }
            KeyCode::Char('z') => {
                self.pending_z = true;
            }
            KeyCode::Char('G') | KeyCode::End => self.browser.move_to_bottom(),
            KeyCode::Home => self.browser.move_to_top(),
            KeyCode::PageDown => self.browser.move_pages(n as isize),
            KeyCode::PageUp => self.browser.move_pages(-(n as isize)),
            KeyCode::Char('J') => self.browser.move_half_pages(n as isize),
            KeyCode::Char('d') if ctrl => self.browser.move_half_pages(n as isize),
            KeyCode::Char('K') => self.browser.move_half_pages(-(n as isize)),
            KeyCode::Char('u') if ctrl => self.browser.move_half_pages(-(n as isize)),
            KeyCode::Char('%') => self.browser.move_to_percent(quant_n.unwrap_or(50)),

            // Miller-column traversal: h/Left ascends, l/Right descends.
            KeyCode::Char('h') | KeyCode::Left => self.browser.go_parent(),
            KeyCode::Char('l') | KeyCode::Right => self.browser.enter_selected(),
            KeyCode::Char('H') => self.browser.history_back(),
            KeyCode::Char('L') => self.browser.history_forward(),

            // Hidden toggle & filter.
            KeyCode::Char('.') => self.browser.toggle_hidden(),
            KeyCode::Char('/') => {
                self.browser.enter_filter();
                self.top_phase = TopPhase::DirFilter;
            }

            // Enter selects the highlighted directory for `devbox up`.
            KeyCode::Enter => {
                if let Some(target) = self.browser.enter_target() {
                    pick_path = Some(target.to_string_lossy().into_owned());
                }
            }
            // Space / u selects the currently open directory (middle column).
            KeyCode::Char(' ') | KeyCode::Char('u') => {
                pick_path = Some(
                    self.browser
                        .current_dir_target()
                        .to_string_lossy()
                        .into_owned(),
                );
            }

            KeyCode::Esc => {
                if !self.browser.filter.is_empty() {
                    self.browser.clear_filter();
                } else {
                    self.focus = Pane::Workspaces;
                }
            }
            KeyCode::Char('q') => self.should_quit = true,
            _ => {}
        }

        if !keep_quant {
            self.quant.clear();
        }
        if let Some(path) = pick_path {
            self.open_image_pick(path);
        }
    }

    fn on_dir_filter_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let mut pick_path: Option<String> = None;
        match code {
            KeyCode::Char(_) if modifiers.contains(KeyModifiers::CONTROL) => {}
            KeyCode::Char(c) => self.browser.push_filter_char(c),
            KeyCode::Backspace => self.browser.pop_filter_char(),
            KeyCode::Esc => {
                self.browser.clear_filter();
                self.top_phase = TopPhase::Normal;
            }
            KeyCode::Down => self.browser.move_down(),
            KeyCode::Up => self.browser.move_up(),
            KeyCode::Right => {
                self.browser.enter_selected();
                self.top_phase = TopPhase::Normal;
            }
            KeyCode::Left => {
                self.browser.go_parent();
                self.top_phase = TopPhase::Normal;
            }
            KeyCode::Enter => {
                if let Some(target) = self.browser.enter_target() {
                    pick_path = Some(target.to_string_lossy().into_owned());
                }
            }
            _ => {}
        }
        if let Some(path) = pick_path {
            self.open_image_pick(path);
        }
    }

    // --- middle pane (images, informational) --------------------------------

    fn on_images_key(&mut self, code: KeyCode) {
        if self.images.is_empty() {
            if matches!(code, KeyCode::Char('q') | KeyCode::Esc) {
                self.should_quit = true;
            }
            return;
        }
        match code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.image_cursor = (self.image_cursor + 1) % self.images.len();
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.image_cursor = if self.image_cursor == 0 {
                    self.images.len() - 1
                } else {
                    self.image_cursor - 1
                };
            }
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            _ => {}
        }
    }

    // --- bottom pane (devboxes) ----------------------------------------------

    fn open_container_menu(&mut self) {
        let Some(idx) = self.selected else {
            return;
        };
        let Some(container) = self.containers.get(idx) else {
            return;
        };
        self.bottom.menu = Action::available_for(&container.state);
        self.bottom.menu_cursor = 0;
        self.bottom.phase = BottomPhase::Menu;
    }

    fn run_menu_action(&mut self) {
        let Some(action) = self.bottom.menu.get(self.bottom.menu_cursor).copied()
        else {
            return;
        };
        let Some(idx) = self.selected else {
            return;
        };
        let Some(container) = self.containers.get(idx).cloned() else {
            return;
        };
        self.bottom.phase = BottomPhase::Browse;
        let target = shell_target(&container);
        match action {
            Action::Start => {
                self.spawn_docker_action("start", &container.id, &container.name);
            }
            Action::Stop => {
                self.spawn_cli_capture("stop", &target);
            }
            Action::Shell => {
                if container.state == "running" {
                    self.pending_exec = Some(ExecSpec {
                        args: vec!["shell".to_string(), target],
                        pause_after: false,
                    });
                } else {
                    // Stopped container: start it in the background; the
                    // outcome handler picks up the pending shell exec.
                    self.bottom.start_then_shell = Some(target);
                    self.spawn_docker_action("start", &container.id, &container.name);
                }
            }
            Action::Logs => {
                self.pending_exec = Some(ExecSpec {
                    args: vec!["logs".to_string(), target],
                    pause_after: true,
                });
            }
            Action::LogsFollow => {
                self.pending_exec = Some(ExecSpec {
                    args: vec!["logs".to_string(), target, "-f".to_string()],
                    pause_after: true,
                });
            }
            Action::Status => {
                self.spawn_cli_capture("status", &target);
            }
            Action::Rm => {
                self.bottom.phase = BottomPhase::ConfirmRm;
            }
        }
    }

    fn on_bottom_menu_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('j') | KeyCode::Down => {
                let len = self.bottom.menu.len();
                if len > 0 {
                    self.bottom.menu_cursor = if self.bottom.menu_cursor + 1 < len {
                        self.bottom.menu_cursor + 1
                    } else {
                        0
                    };
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let len = self.bottom.menu.len();
                if len > 0 {
                    self.bottom.menu_cursor = if self.bottom.menu_cursor > 0 {
                        self.bottom.menu_cursor - 1
                    } else {
                        len - 1
                    };
                }
            }
            KeyCode::Enter => self.run_menu_action(),
            KeyCode::Char('q') | KeyCode::Esc => self.bottom.phase = BottomPhase::Browse,
            _ => {}
        }
    }

    fn on_bottom_confirm_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                self.bottom.phase = BottomPhase::Browse;
                if let Some(idx) = self.selected {
                    if let Some(container) = self.containers.get(idx).cloned() {
                        self.spawn_cli_capture("rm", &shell_target(&container));
                    }
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Char('q') => {
                self.bottom.phase = BottomPhase::Browse;
            }
            _ => {}
        }
    }

    fn on_bottom_output_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') => {
                self.bottom.output = None;
                self.bottom.phase = BottomPhase::Browse;
            }
            _ => {}
        }
    }

    fn on_devboxes_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('j') | KeyCode::Down => self.move_down(),
            KeyCode::Char('k') | KeyCode::Up => self.move_up(),
            KeyCode::Enter => self.open_container_menu(),
            KeyCode::Char('p') => self.open_prune(),
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            _ => {}
        }
    }

    /// Focus whichever section contains `(col, row)`, and select the clicked
    /// row when clicking inside a list pane.
    pub fn on_mouse_click(&mut self, col: u16, row: u16) {
        // Ignore clicks behind modal popups or the full-body prune view.
        if self.prune.is_some()
            || self.image_pick.is_some()
            || self.bottom.phase != BottomPhase::Browse
        {
            return;
        }
        let pos = Position::new(col, row);
        // Check Browse (index 1) before Workspaces (index 0) because the browse
        // sub-box is nested inside the workspaces outer rect.
        let order = [
            (1, Pane::Browse),
            (0, Pane::Workspaces),
            (2, Pane::Images),
            (3, Pane::Devboxes),
        ];
        let Some((idx, target)) = order
            .into_iter()
            .find(|(i, _)| self.pane_rects[*i].contains(pos))
        else {
            return;
        };
        if self.focus != target {
            self.focus = target;
            self.pending_g = false;
            self.pending_z = false;
            self.quant.clear();
            if target != Pane::Browse && self.top_phase == TopPhase::DirFilter {
                self.top_phase = TopPhase::Normal;
            }
        }
        let rect = self.pane_rects[idx];
        // Inner row offset (1-cell top border).
        if row <= rect.y || row >= rect.y + rect.height.saturating_sub(1) {
            return;
        }
        let inner_row = (row - rect.y - 1) as usize;
        match target {
            Pane::Workspaces | Pane::Browse => {}
            Pane::Images => {
                let target_idx = self.image_scroll + inner_row;
                if target_idx < self.images.len() {
                    self.image_cursor = target_idx;
                }
            }
            Pane::Devboxes => {
                // Row 0 of devboxes is the column header.
                let abs_row = self.bottom.scroll + inner_row;
                if abs_row >= 1 {
                    let target_idx = abs_row - 1;
                    if target_idx < self.containers.len() {
                        self.selected = Some(target_idx);
                    }
                }
            }
        }
    }

    pub fn on_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        if code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL) {
            self.should_quit = true;
            return;
        }
        // Pending ranger prefixes (`g`, `z`, numeric quantifier) only survive
        // when this key is routed to the ranger browser.
        let routes_to_motion = self.prune.is_none()
            && self.image_pick.is_none()
            && self.bottom.phase == BottomPhase::Browse
            && self.focus == Pane::Browse
            && self.top_phase == TopPhase::Normal
            && !matches!(code, KeyCode::Tab | KeyCode::BackTab);
        if !routes_to_motion {
            self.pending_g = false;
            self.pending_z = false;
            self.quant.clear();
        }
        if self.prune.is_some() {
            self.on_prune_key(code);
            return;
        }
        // Modal popups capture keys before pane navigation.
        if self.image_pick.is_some() {
            self.on_image_pick_key(code);
            return;
        }
        match self.bottom.phase {
            BottomPhase::Menu => {
                self.on_bottom_menu_key(code);
                return;
            }
            BottomPhase::ConfirmRm => {
                self.on_bottom_confirm_key(code);
                return;
            }
            BottomPhase::Output => {
                self.on_bottom_output_key(code);
                return;
            }
            BottomPhase::Browse => {}
        }
        // Pane switching (not while typing a filter).
        if self.top_phase != TopPhase::DirFilter {
            match code {
                KeyCode::Tab => {
                    self.cycle_focus(1);
                    return;
                }
                KeyCode::BackTab => {
                    self.cycle_focus(-1);
                    return;
                }
                _ => {}
            }
        }
        // Top-pane states take precedence while focused in the top pane.
        if matches!(self.focus, Pane::Workspaces | Pane::Browse) {
            match self.top_phase {
                TopPhase::DirFilter => {
                    self.on_dir_filter_key(code, modifiers);
                    return;
                }
                TopPhase::Console => {
                    self.on_console_key(code);
                    return;
                }
                TopPhase::Normal | TopPhase::ImagePick => {}
            }
        }
        match self.focus {
            Pane::Workspaces => self.on_workspaces_key(code),
            Pane::Browse => self.on_dir_browse_key(code, modifiers),
            Pane::Images => self.on_images_key(code),
            Pane::Devboxes => self.on_devboxes_key(code),
        }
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
            crossterm::event::DisableMouseCapture,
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
            crossterm::terminal::EnterAlternateScreen,
            crossterm::event::EnableMouseCapture,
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

    pub fn run(&mut self, terminal: &mut ratatui::DefaultTerminal) -> std::io::Result<()> {
        crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture)?;
        let res = self.run_loop(terminal);
        let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture);
        res
    }

    fn run_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> std::io::Result<()> {
        loop {
            self.expire_status();
            terminal.draw(|frame| ui::render(frame, self))?;
            if self.should_quit {
                self.terminate_up_child();
                return Ok(());
            }
            self.drain_outcomes();
            // Actions that hand the terminal to a child process (shell/logs)
            // were queued by key handling; run them here, where the terminal
            // is available for suspending.
            if let Some(spec) = self.pending_exec.take() {
                self.suspend_exec(terminal, &spec)?;
            }
            // Poll for keys/mouse, but wake early once a status message is
            // about to expire so the footer reverts to the hint on time.
            let timeout = match self.status_set_at {
                Some(at) => STATUS_TTL
                    .saturating_sub(at.elapsed())
                    .min(Duration::from_secs(2)),
                None => Duration::from_secs(2),
            };
            if event::poll(timeout)? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        self.on_key(key.code, key.modifiers);
                    }
                    Event::Mouse(mouse)
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left) =>
                    {
                        self.on_mouse_click(mouse.column, mouse.row);
                    }
                    _ => {}
                }
            } else {
                // Idle tick (or status-expiry wake): keep the lists fresh.
                self.refresh();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_menu_actions_by_state() {
        assert_eq!(
            Action::available_for("running"),
            vec![
                Action::Shell,
                Action::Logs,
                Action::LogsFollow,
                Action::Status,
                Action::Stop,
                Action::Rm
            ]
        );
        assert_eq!(
            Action::available_for("exited"),
            vec![Action::Start, Action::Shell, Action::Rm]
        );
        assert_eq!(
            Action::available_for("created"),
            vec![Action::Start, Action::Shell, Action::Rm]
        );
    }

    #[test]
    fn summary_extracts_tailscale_block() {
        let lines: Vec<String> = vec![
            "[devbox] Starting dev container 'devbox-x'...".to_string(),
            "  Container:      devbox-x".to_string(),
            "  Tailscale Name: devbox-x".to_string(),
            "  Tailscale URL:  https://devbox-x.tailnet.ts.net".to_string(),
            "  Connect:        rex -S https://devbox-x.tailnet.ts.net".to_string(),
        ];
        let summary = extract_summary(&lines);
        assert_eq!(summary.len(), 3);
        assert!(summary[0].contains("Tailscale Name:"));
        assert!(summary[1].contains("Tailscale URL:"));
        assert!(summary[2].contains("Connect:"));
        // No Tailscale info -> empty summary (not an error).
        assert!(extract_summary(&["[devbox] hi".to_string()]).is_empty());
    }

    #[test]
    fn console_line_buffer_is_capped() {
        let mut console = UpConsole::new("/ws".to_string(), "img".to_string());
        for i in 0..5000 {
            console.push_line(format!("line {i}"));
        }
        assert_eq!(console.lines.len(), 4000);
        // The newest lines survive the cap.
        assert_eq!(console.lines.last().unwrap(), "line 4999");
    }

    #[test]
    fn mouse_click_focuses_clicked_pane_and_selects_row() {
        let mut app = App::new();
        app.pane_rects = [
            Rect::new(0, 0, 80, 10),
            Rect::new(1, 2, 78, 7),
            Rect::new(0, 10, 80, 5),
            Rect::new(0, 15, 80, 5),
        ];
        app.images = vec![
            DevboxImage {
                reference: "devbox-base:latest".into(),
                is_default: true,
                local: true,
                id: "aaa".into(),
                size: "1GB".into(),
            },
            DevboxImage {
                reference: "devbox-rea:latest".into(),
                is_default: false,
                local: false,
                id: String::new(),
                size: String::new(),
            },
        ];
        app.containers = vec![Container {
            id: "123".into(),
            name: "devbox-demo".into(),
            state: "running".into(),
            status: "Up 1m".into(),
            workspace: "/ws".into(),
        }];

        // Click second image row (y = 10 border + 1 + 1 = 12).
        app.on_mouse_click(5, 12);
        assert_eq!(app.focus, Pane::Images);
        assert_eq!(app.image_cursor, 1);

        // Click first container row (y = 15 border + 1 header + 1 = 17).
        app.on_mouse_click(5, 17);
        assert_eq!(app.focus, Pane::Devboxes);
        assert_eq!(app.selected, Some(0));

        // Click back in workspaces line 1, then into browse sub-box.
        app.on_mouse_click(5, 1);
        assert_eq!(app.focus, Pane::Workspaces);
        app.on_mouse_click(5, 4);
        assert_eq!(app.focus, Pane::Browse);
    }
}