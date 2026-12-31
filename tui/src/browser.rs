//! Ranger-style Miller-column directory browser for the TUI's top pane.
//!
//! Lets the user navigate the host filesystem with Vim/ranger motion
//! (`h`/`j`/`k`/`l`, `gg`/`G`, `J`/`K`, `Ctrl-D`/`Ctrl-U`, `PageUp`/`PageDown`,
//! `%`, numeric prefixes, `H`/`L` history, `gh`/`gr`/`gc` jumps, `zh`/`.`
//! hidden toggle, `/` live filter) and pick any directory as the target for
//! `devbox up`.
//!
//! - Left column (parent): directories in `cwd.parent()`, with `cwd` marked.
//! - Middle column (current): directories in `cwd` (directories only).
//! - Right column (preview): subdirectories + files inside the highlighted
//!   directory, so project contents (`Cargo.toml`, `.devcontainer/`, etc.) are
//!   immediately visible before descending or selecting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::workspace::fuzzy_score;

/// Maximum number of entries read for the right-hand preview column so huge
/// directories (e.g. `/usr/bin`) stay instantaneous.
const PREVIEW_LIMIT: usize = 200;

/// One directory entry shown in the parent or current column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_symlink: bool,
}

/// One entry shown in the right-hand preview column (dirs and files).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
}

/// State of the right-hand preview column for the currently highlighted dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    /// No directory is highlighted in the middle column.
    None,
    /// The highlighted directory is empty (or has only hidden items).
    Empty,
    /// Directory contents (directories first, then files), possibly truncated.
    Entries {
        items: Vec<PreviewEntry>,
        truncated: bool,
    },
    /// Directory could not be read (e.g. permission denied).
    Error(String),
}

/// State of the in-TUI ranger directory browser.
pub struct DirBrowser {
    /// Directory the browser started in (target for `gc`).
    pub initial_cwd: PathBuf,
    /// Currently open directory (displayed in the middle column).
    pub cwd: PathBuf,
    /// Directories in `cwd.parent()` (left column).
    pub parent_entries: Vec<DirEntry>,
    /// Index of `cwd` inside `parent_entries` (for highlighting & scrolling).
    pub parent_selected: Option<usize>,
    /// Directories in `cwd` (middle column, unfiltered).
    pub entries: Vec<DirEntry>,
    /// Filtered + score-sorted view of `entries` when `filter` is non-empty.
    filtered: Vec<DirEntry>,
    /// Live filter text for the current directory (`/`).
    pub filter: String,
    /// Cursor index within `visible()`.
    pub cursor: usize,
    /// Scroll offset for the middle column, adjusted while rendering.
    pub scroll: usize,
    /// Visible rows in the middle column, set while rendering.
    pub page: usize,
    /// Right-hand preview of the currently highlighted directory.
    pub preview: Preview,
    /// True when the currently highlighted directory contains a `.devcontainer`.
    pub preview_has_devcontainer: bool,
    /// Error reading `cwd` itself, if any.
    pub read_error: Option<String>,
    /// Whether hidden entries (leading `.`) are shown (`zh` / `.`).
    pub show_hidden: bool,
    /// Last highlighted directory name per visited directory (ranger memory).
    cursor_memory: HashMap<PathBuf, String>,
    /// Visited directory history (`H` / `L`).
    history: Vec<PathBuf>,
    history_idx: usize,
}

impl DirBrowser {
    /// Open a new directory browser rooted at `start_dir`.
    pub fn open(start_dir: PathBuf) -> Self {
        let cwd = std::fs::canonicalize(&start_dir).unwrap_or(start_dir);
        let mut browser = Self {
            initial_cwd: cwd.clone(),
            cwd: cwd.clone(),
            parent_entries: Vec::new(),
            parent_selected: None,
            entries: Vec::new(),
            filtered: Vec::new(),
            filter: String::new(),
            cursor: 0,
            scroll: 0,
            page: 0,
            preview: Preview::None,
            preview_has_devcontainer: false,
            read_error: None,
            show_hidden: false,
            cursor_memory: HashMap::new(),
            history: vec![cwd],
            history_idx: 0,
        };
        browser.reload(None);
        browser
    }

    /// Entries currently displayed in the middle column.
    pub fn visible(&self) -> &[DirEntry] {
        if self.filter.is_empty() {
            &self.entries
        } else {
            &self.filtered
        }
    }

    /// Currently highlighted directory in the middle column, if any.
    pub fn current(&self) -> Option<&DirEntry> {
        self.visible().get(self.cursor)
    }

    /// Target path when pressing `Enter`: the highlighted subdirectory, or
    /// `cwd` itself when the current directory has no visible subdirectories
    /// (and no active empty filter).
    pub fn enter_target(&self) -> Option<PathBuf> {
        if let Some(entry) = self.current() {
            Some(entry.path.clone())
        } else if self.filter.is_empty() {
            Some(self.cwd.clone())
        } else {
            None
        }
    }

    /// Target path when explicitly selecting the open directory (`Space`/`u`).
    pub fn current_dir_target(&self) -> PathBuf {
        self.cwd.clone()
    }

    // --- motion (ranger-style, clamped, no wrap) -----------------------------

    pub fn move_by(&mut self, delta: isize) {
        let len = self.visible().len();
        if len == 0 {
            return;
        }
        let last = len as isize - 1;
        let next = (self.cursor as isize + delta).clamp(0, last) as usize;
        if next != self.cursor {
            self.cursor = next;
            self.refresh_preview();
        }
    }

    pub fn move_down(&mut self) {
        self.move_by(1);
    }

    pub fn move_up(&mut self) {
        self.move_by(-1);
    }

    pub fn move_to_top(&mut self) {
        self.move_to_index(0);
    }

    pub fn move_to_bottom(&mut self) {
        let len = self.visible().len();
        if len > 0 {
            self.move_to_index(len - 1);
        }
    }

    pub fn move_to_index(&mut self, index: usize) {
        let len = self.visible().len();
        if len == 0 {
            return;
        }
        let next = index.min(len - 1);
        if next != self.cursor {
            self.cursor = next;
            self.refresh_preview();
        }
    }

    pub fn page_step(&self) -> usize {
        if self.page == 0 {
            self.visible().len().max(1)
        } else {
            self.page
        }
    }

    pub fn half_page_step(&self) -> usize {
        (self.page_step() / 2).max(1)
    }

    pub fn move_pages(&mut self, count: isize) {
        self.move_by(count.saturating_mul(self.page_step() as isize));
    }

    pub fn move_half_pages(&mut self, count: isize) {
        self.move_by(count.saturating_mul(self.half_page_step() as isize));
    }

    pub fn move_to_percent(&mut self, percent: usize) {
        let len = self.visible().len();
        if len == 0 {
            return;
        }
        let idx = ((len * percent.min(100)) / 100).min(len - 1);
        self.move_to_index(idx);
    }

    // --- traversal -----------------------------------------------------------

    /// Descend into the highlighted directory (`l` / Right).
    pub fn enter_selected(&mut self) {
        let Some(target) = self.current().map(|e| e.path.clone()) else {
            return;
        };
        self.remember_cursor();
        self.navigate_to(target, None, true);
    }

    /// Ascend to the parent directory (`h` / Left), highlighting the directory
    /// we just came from.
    pub fn go_parent(&mut self) {
        let Some(parent) = self.cwd.parent().map(Path::to_path_buf) else {
            return;
        };
        if parent == self.cwd {
            return;
        }
        self.remember_cursor();
        let child_name = self
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        self.navigate_to(parent, child_name.as_deref(), true);
    }

    /// Jump to an arbitrary directory (`gh` = `$HOME`, `gr` = `/`, `gc` = initial CWD).
    pub fn jump_to(&mut self, target: PathBuf) {
        if target == self.cwd || !target.is_dir() {
            return;
        }
        self.remember_cursor();
        self.navigate_to(target, None, true);
    }

    /// Step backward in visited directory history (`H`).
    pub fn history_back(&mut self) {
        if self.history_idx == 0 {
            return;
        }
        self.remember_cursor();
        self.history_idx -= 1;
        let target = self.history[self.history_idx].clone();
        self.navigate_to(target, None, false);
    }

    /// Step forward in visited directory history (`L`).
    pub fn history_forward(&mut self) {
        if self.history_idx + 1 >= self.history.len() {
            return;
        }
        self.remember_cursor();
        self.history_idx += 1;
        let target = self.history[self.history_idx].clone();
        self.navigate_to(target, None, false);
    }

    /// Toggle visibility of hidden dotfiles/dotdirs (`zh` / `.`).
    pub fn toggle_hidden(&mut self) {
        let focus_name = self.current().map(|e| e.name.clone());
        self.show_hidden = !self.show_hidden;
        self.reload(focus_name.as_deref());
    }

    // --- filtering (`/`) -----------------------------------------------------

    pub fn enter_filter(&mut self) {
        self.filter.clear();
        self.filtered.clear();
    }

    pub fn push_filter_char(&mut self, c: char) {
        let focus = self.current().map(|e| e.name.clone());
        self.filter.push(c);
        self.recompute_filtered();
        self.focus_name(focus.as_deref());
        self.refresh_preview();
    }

    pub fn pop_filter_char(&mut self) {
        let focus = self.current().map(|e| e.name.clone());
        self.filter.pop();
        self.recompute_filtered();
        self.focus_name(focus.as_deref());
        self.refresh_preview();
    }

    pub fn clear_filter(&mut self) {
        let focus = self.current().map(|e| e.name.clone());
        self.filter.clear();
        self.filtered.clear();
        self.focus_name(focus.as_deref());
        self.refresh_preview();
    }

    // --- internals -----------------------------------------------------------

    fn remember_cursor(&mut self) {
        if let Some(entry) = self.current() {
            self.cursor_memory
                .insert(self.cwd.clone(), entry.name.clone());
        }
    }

    fn navigate_to(&mut self, target: PathBuf, focus_name: Option<&str>, record_history: bool) {
        self.cwd = target.clone();
        self.filter.clear();
        self.filtered.clear();
        self.scroll = 0;
        if record_history {
            if self.history_idx + 1 < self.history.len() {
                self.history.truncate(self.history_idx + 1);
            }
            if self.history.last() != Some(&target) {
                self.history.push(target);
                self.history_idx = self.history.len() - 1;
            }
        }
        let remembered = focus_name
            .map(str::to_string)
            .or_else(|| self.cursor_memory.get(&self.cwd).cloned());
        self.reload(remembered.as_deref());
    }

    fn reload(&mut self, focus_name: Option<&str>) {
        // Parent column (directories only).
        if let Some(parent) = self.cwd.parent() {
            if parent != self.cwd {
                self.parent_entries = read_dirs(parent, self.show_hidden).unwrap_or_default();
                let current_name = self
                    .cwd
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned());
                self.parent_selected = current_name.as_deref().and_then(|name| {
                    self.parent_entries.iter().position(|e| e.name == name)
                });
            } else {
                self.parent_entries.clear();
                self.parent_selected = None;
            }
        } else {
            self.parent_entries.clear();
            self.parent_selected = None;
        }

        // Current column (directories only).
        match read_dirs(&self.cwd, self.show_hidden) {
            Ok(dirs) => {
                self.entries = dirs;
                self.read_error = None;
            }
            Err(err) => {
                self.entries.clear();
                self.read_error = Some(err);
            }
        }
        if !self.filter.is_empty() {
            self.recompute_filtered();
        }
        self.focus_name(focus_name);
        self.refresh_preview();
    }

    fn recompute_filtered(&mut self) {
        if self.filter.is_empty() {
            self.filtered.clear();
            return;
        }
        let mut scored: Vec<(i32, usize, DirEntry)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                fuzzy_score(&self.filter, &e.name).map(|s| (s, i, e.clone()))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        self.filtered = scored.into_iter().map(|(_, _, e)| e).collect();
    }

    fn focus_name(&mut self, name: Option<&str>) {
        let vis = self.visible();
        if vis.is_empty() {
            self.cursor = 0;
            return;
        }
        self.cursor = name
            .and_then(|n| vis.iter().position(|e| e.name == n))
            .unwrap_or(0)
            .min(vis.len() - 1);
    }

    fn refresh_preview(&mut self) {
        let Some(entry) = self.current() else {
            self.preview = Preview::None;
            self.preview_has_devcontainer = false;
            return;
        };
        let path = entry.path.clone();
        self.preview_has_devcontainer =
            path.join(".devcontainer").is_dir() || path.join(".devcontainer.json").is_file();
        self.preview = read_preview(&path, self.show_hidden);
    }
}

/// Read immediate subdirectories of `dir`, sorted case-insensitively by name.
fn read_dirs(dir: &Path, show_hidden: bool) -> Result<Vec<DirEntry>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut dirs = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let is_symlink = entry
            .file_type()
            .map(|t| t.is_symlink())
            .unwrap_or(false);
        // Follow symlinks so symlinked project folders are navigable.
        let is_dir = if is_symlink {
            path.is_dir()
        } else {
            entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
        };
        if is_dir {
            dirs.push(DirEntry {
                name,
                path,
                is_symlink,
            });
        }
    }
    dirs.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(dirs)
}

/// Read subdirectories + files of `dir` for the right-hand preview column.
/// Directories are listed first, then files; capped at `PREVIEW_LIMIT`.
fn read_preview(dir: &Path, show_hidden: bool) -> Preview {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => return Preview::Error(err.to_string()),
    };
    let mut items = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let ft = entry.file_type().ok();
        let is_symlink = ft.as_ref().is_some_and(|t| t.is_symlink());
        let is_dir = if is_symlink {
            path.is_dir()
        } else {
            ft.as_ref().is_some_and(|t| t.is_dir())
        };
        items.push(PreviewEntry {
            name,
            is_dir,
            is_symlink,
        });
    }
    if items.is_empty() {
        return Preview::Empty;
    }
    // Directories first, then files; case-insensitive alphabetical within each.
    items.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    let truncated = items.len() > PREVIEW_LIMIT;
    if truncated {
        items.truncate(PREVIEW_LIMIT);
    }
    Preview::Entries { items, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_tree(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "devbox-browser-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(root.join("alpha/sub1")).unwrap();
        fs::create_dir_all(root.join("alpha/sub2")).unwrap();
        fs::create_dir_all(root.join("beta")).unwrap();
        fs::create_dir_all(root.join(".hidden_dir")).unwrap();
        fs::write(root.join("README.md"), "hi").unwrap();
        fs::write(root.join("alpha/Cargo.toml"), "[package]").unwrap();
        fs::create_dir_all(root.join("alpha/.devcontainer")).unwrap();
        root
    }

    #[test]
    fn lists_only_directories_in_middle_and_files_in_preview() {
        let root = make_temp_tree("dirs-only");
        let b = DirBrowser::open(root.clone());

        // Middle column has only non-hidden directories (README.md excluded).
        let names: Vec<&str> = b.visible().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta"]);

        // Highlighted dir is `alpha`; preview shows subdirs first, then Cargo.toml.
        assert!(b.preview_has_devcontainer);
        match &b.preview {
            Preview::Entries { items, truncated } => {
                assert!(!truncated);
                let pnames: Vec<(&str, bool)> =
                    items.iter().map(|e| (e.name.as_str(), e.is_dir)).collect();
                assert_eq!(
                    pnames,
                    vec![("sub1", true), ("sub2", true), ("Cargo.toml", false)]
                );
            }
            other => panic!("expected Preview::Entries, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn descend_ascend_remembers_cursor_and_history() {
        let root = make_temp_tree("traverse");
        let mut b = DirBrowser::open(root.clone());

        // Descend into `alpha`, move to `sub2`.
        b.enter_selected();
        assert_eq!(b.cwd, fs::canonicalize(root.join("alpha")).unwrap());
        assert_eq!(b.parent_selected, Some(0)); // `alpha` in parent column
        b.move_down();
        assert_eq!(b.current().unwrap().name, "sub2");

        // Go back up to root: `alpha` is highlighted.
        b.go_parent();
        assert_eq!(b.cwd, fs::canonicalize(&root).unwrap());
        assert_eq!(b.current().unwrap().name, "alpha");

        // Re-enter `alpha`: remembers `sub2`!
        b.enter_selected();
        assert_eq!(b.current().unwrap().name, "sub2");

        // History back/forward (`H`/`L`).
        b.history_back();
        assert_eq!(b.cwd, fs::canonicalize(&root).unwrap());
        b.history_forward();
        assert_eq!(b.cwd, fs::canonicalize(root.join("alpha")).unwrap());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hidden_toggle_and_filter_work() {
        let root = make_temp_tree("hidden-filter");
        let mut b = DirBrowser::open(root.clone());
        assert_eq!(b.visible().len(), 2);

        b.toggle_hidden();
        let names: Vec<&str> = b.visible().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec![".hidden_dir", "alpha", "beta"]);

        b.enter_filter();
        b.push_filter_char('b');
        b.push_filter_char('t');
        assert_eq!(b.visible().len(), 1);
        assert_eq!(b.current().unwrap().name, "beta");

        b.clear_filter();
        assert_eq!(b.visible().len(), 3);
        assert_eq!(b.current().unwrap().name, "beta");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn enter_target_falls_back_to_cwd_when_leaf_dir() {
        let root = make_temp_tree("leaf");
        let b = DirBrowser::open(root.join("beta"));
        assert!(b.visible().is_empty());
        assert_eq!(b.enter_target(), Some(fs::canonicalize(root.join("beta")).unwrap()));
        let _ = fs::remove_dir_all(&root);
    }
}
