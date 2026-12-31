//! Workspace list helpers & fuzzy scorer.
#![allow(dead_code)]
//!
//! Merges three sources into one pickable list of workspace paths:
//!
//! 1. the current working directory (pinned first - the implicit `up`
//!    target when `devbox` is run with no arguments),
//! 2. workspaces discovered from `devbox.workspace` docker labels on
//!    existing containers,
//! 3. the recents file written by the bash CLI (`cmd_up`):
//!    `${XDG_STATE_HOME:-~/.local/state}/devbox/recents`.
//!
//! Rows are paths only: container state lives in the bottom (devboxes)
//! pane, and starting a devbox from a path the list does not know about
//! goes through the fzf path picker (also in `app.rs`).
//!
//! Includes a small subsequence fuzzy filter (opened with `/`) modelled on
//! fzf's scoring: consecutive and word-boundary matches score higher.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::docker::Container;

/// Where a workspace entry came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The directory the TUI was started from (pinned first).
    Cwd,
    /// Action row (pinned second) that opens the ranger-style directory browser.
    Browse,
    /// Found via `devbox.workspace` docker labels on containers.
    Labels,
    /// Listed in the recents file written by the bash CLI.
    Recents,
}

/// One workspace row: a path and where it came from.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub path: String,
    pub source: Source,
}

/// Subsequence fuzzy match with scoring, case-insensitive.
///
/// Returns `None` when `query`'s characters do not all appear in order in
/// `candidate`. Otherwise returns a score where higher is better: matches on
/// consecutive characters and at word boundaries (start, `/`, `-`, `_`, `.`,
/// space) score more. This mirrors the parts of fzf's scoring that matter
/// for short path lists.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let q: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let c: Vec<char> = candidate.chars().flat_map(char::to_lowercase).collect();
    let mut qi = 0usize;
    let mut score = 0i32;
    let mut consecutive = false;
    for (ci, &ch) in c.iter().enumerate() {
        if qi >= q.len() {
            break;
        }
        if ch == q[qi] {
            let boundary = ci == 0 || matches!(c[ci - 1], '/' | '-' | '_' | '.' | ' ');
            if consecutive || boundary {
                score += 3;
            } else {
                score += 1;
            }
            consecutive = true;
            qi += 1;
        } else {
            consecutive = false;
        }
    }
    if qi == q.len() {
        Some(score)
    } else {
        None
    }
}

/// Path of the recents file (mirrors the bash CLI's writer).
pub fn recents_file() -> Option<PathBuf> {
    let state_home = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state")
        });
    Some(state_home.join("devbox").join("recents"))
}

/// Read the recents file (most recent first). Missing/empty file -> empty.
pub fn read_recents() -> Vec<String> {
    let Some(file) = recents_file() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Build the workspace list from live docker state.
pub fn build(containers: &[Container]) -> Vec<Workspace> {
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    merge(cwd.as_deref(), containers, &read_recents())
}

/// Pure merge (unit-testable): cwd first, then the browse-directory row,
/// then label workspaces (container order), then recents; deduplicated by
/// path. Containers only contribute their workspace paths - state is shown
/// in the devboxes pane.
pub fn merge(cwd: Option<&str>, containers: &[Container], recents: &[String]) -> Vec<Workspace> {
    let mut out: Vec<Workspace> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Current directory, pinned first as the implicit up target.
    if let Some(cwd) = cwd {
        if seen.insert(cwd.to_string()) {
            out.push(Workspace {
                path: cwd.to_string(),
                source: Source::Cwd,
            });
        }
    }

    // 2. Action row (second line) to open the ranger-style directory browser.
    out.push(Workspace {
        path: String::new(),
        source: Source::Browse,
    });

    // 3. Label workspaces from containers.
    for c in containers {
        if c.workspace.is_empty() {
            continue;
        }
        if seen.insert(c.workspace.clone()) {
            out.push(Workspace {
                path: c.workspace.clone(),
                source: Source::Labels,
            });
        }
    }

    // 3. Recents from the state file.
    for path in recents {
        if seen.insert(path.clone()) {
            out.push(Workspace {
                path: path.clone(),
                source: Source::Recents,
            });
        }
    }

    out
}

/// The top pane's workspace list: merged items, fuzzy filter, cursor, scroll.
///
/// Cursor movement is ranger-style: `j`/`k` step one row and clamp at the
/// ends (no wrap-around), `gg`/`G` jump to the top/bottom, and
/// PageUp/PageDown move a full page (see `page`). The rendered list scrolls
/// to keep the cursor row visible.
pub struct WorkspaceList {
    /// Merged workspace list (browse order).
    pub items: Vec<Workspace>,
    /// Filtered + score-sorted view of `items` (recomputed on filter change).
    filtered: Vec<Workspace>,
    /// Current filter text (empty = no filter).
    pub filter: String,
    /// Cursor position within the *visible* list (items or filtered).
    pub cursor: usize,
    /// First visible row of the list (scroll window), adjusted while rendering.
    pub scroll: usize,
    /// Rows per page (the visible height), set while rendering; drives
    /// PageUp/PageDown. `0` until the first draw.
    pub page: usize,
}

impl WorkspaceList {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            filtered: Vec::new(),
            filter: String::new(),
            cursor: 0,
            scroll: 0,
            page: 0,
        }
    }

    /// The list the cursor moves within: filtered when a filter is active,
    /// the merged list otherwise.
    pub fn visible(&self) -> &[Workspace] {
        if self.filter.is_empty() {
            &self.items
        } else {
            &self.filtered
        }
    }

    pub fn current(&self) -> Option<&Workspace> {
        self.visible().get(self.cursor)
    }

    /// Move the cursor by `delta` rows, clamping at the ends (ranger-style:
    /// no wrap-around). Negative `delta` moves up.
    pub fn move_by(&mut self, delta: isize) {
        let len = self.visible().len();
        if len == 0 {
            return;
        }
        let last = len as isize - 1;
        self.cursor = (self.cursor as isize + delta).clamp(0, last) as usize;
    }

    /// Rows visible per page (the rendered height). Before the first draw the
    /// page height is unknown, so a "page" is the whole list.
    pub fn page_step(&self) -> usize {
        if self.page == 0 {
            self.visible().len()
        } else {
            self.page
        }
    }

    /// Half a page (at least one row) — ranger's `J`/`K` and `^D`/`^U`.
    pub fn half_page_step(&self) -> usize {
        (self.page_step() / 2).max(1)
    }

    /// Step one row down (`j` / Down).
    pub fn move_down(&mut self) {
        self.move_by(1);
    }

    /// Step one row up (`k` / Up).
    pub fn move_up(&mut self) {
        self.move_by(-1);
    }

    /// Jump to the first row (`gg` / Home).
    pub fn move_to_top(&mut self) {
        self.move_to_index(0);
    }

    /// Jump to the last row (`G` / End).
    pub fn move_to_bottom(&mut self) {
        let len = self.visible().len();
        if len > 0 {
            self.move_to_index(len - 1);
        }
    }

    /// Jump to absolute row `index`, clamped (`Ngg` line jump).
    pub fn move_to_index(&mut self, index: usize) {
        let len = self.visible().len();
        if len > 0 {
            self.cursor = index.min(len - 1);
        }
    }

    /// Move `count` pages (`PageDown`/`PageUp`, scaled by a ranger-style
    /// numeric prefix: `2PageDown` moves two pages).
    pub fn move_pages(&mut self, count: isize) {
        self.move_by(count.saturating_mul(self.page_step() as isize));
    }

    /// Move `count` half pages (`J`/`K` and Ctrl-D/Ctrl-U, scaled by the
    /// numeric prefix: `2J` moves two half pages).
    pub fn move_half_pages(&mut self, count: isize) {
        self.move_by(count.saturating_mul(self.half_page_step() as isize));
    }

    /// Move to the row at `percent`% of the list (`%` = 50, `N%` = N).
    pub fn move_to_percent(&mut self, percent: usize) {
        let len = self.visible().len();
        if len == 0 {
            return;
        }
        self.cursor = ((len * percent.min(100)) / 100).min(len - 1);
    }

    /// Re-resolve the cursor onto the workspace at `path` in the visible list.
    pub fn focus_path(&mut self, path: &str) {
        self.cursor = self
            .visible()
            .iter()
            .position(|w| w.path == path)
            .unwrap_or(0);
    }

    /// Recompute `filtered` from `items` + `filter`, score-sorted (ties keep
    /// the merged-list order).
    pub fn recompute_filtered(&mut self) {
        if self.filter.is_empty() {
            self.filtered.clear();
            return;
        }
        let mut scored: Vec<(i32, usize, Workspace)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, ws)| {
                fuzzy_score(&self.filter, &ws.path).map(|s| (s, i, ws.clone()))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        self.filtered = scored.into_iter().map(|(_, _, ws)| ws).collect();
    }

    /// Start editing a filter (clears any previous one).
    pub fn enter_filter(&mut self) {
        self.filter.clear();
        self.filtered.clear();
    }

    /// Keep the focused workspace focused while the list reshapes.
    fn refilter_keeping_focus(&mut self, reshape: impl FnOnce(&mut Self)) {
        let focus = self.current().map(|w| w.path.clone());
        reshape(self);
        match focus {
            Some(path) => self.focus_path(&path),
            None => self.cursor = 0,
        }
    }

    pub fn push_filter_char(&mut self, c: char) {
        self.refilter_keeping_focus(|v| {
            v.filter.push(c);
            v.recompute_filtered();
        });
    }

    pub fn pop_filter_char(&mut self) {
        self.refilter_keeping_focus(|v| {
            v.filter.pop();
            v.recompute_filtered();
        });
    }

    pub fn clear_filter(&mut self) {
        self.refilter_keeping_focus(|v| {
            v.filter.clear();
            v.filtered.clear();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(name: &str, state: &str, workspace: &str) -> Container {
        Container {
            id: format!("id-{name}"),
            name: name.to_string(),
            state: state.to_string(),
            status: state.to_string(),
            workspace: workspace.to_string(),
            hostname: String::new(),
        }
    }

    fn ws(path: &str, source: Source) -> Workspace {
        Workspace {
            path: path.to_string(),
            source,
        }
    }

    #[test]
    fn fuzzy_subsequence_and_no_match() {
        assert!(fuzzy_score("fln", "/home/foo/lang").is_some());
        assert!(fuzzy_score("LANG", "/home/x/lang").is_some());
        assert_eq!(fuzzy_score("xyz", "/home/foo/lang"), None);
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        assert_eq!(fuzzy_score("toolong", "short"), None);
    }

    #[test]
    fn fuzzy_ranks_boundary_and_consecutive_higher() {
        // "la" at a word boundary + consecutive beats scattered matches.
        let boundary = fuzzy_score("la", "/la").unwrap();
        let scattered = fuzzy_score("la", "xlxa").unwrap();
        assert!(boundary > scattered);
        // A fully consecutive match beats a scattered one.
        let consec = fuzzy_score("lang", "/home/x/lang").unwrap();
        let scat = fuzzy_score("lang", "lxaxnxgx").unwrap();
        assert!(consec > scat);
    }

    #[test]
    fn merge_order_sources_and_dedup() {
        let containers = vec![
            container("devbox-b", "exited", "/ws/b"),
            container("devbox-a", "running", "/ws/a"),
        ];
        let recents = vec!["/ws/a".to_string(), "/ws/c".to_string()];
        let merged = merge(Some("/cwd"), &containers, &recents);
        let paths: Vec<&str> = merged.iter().map(|w| w.path.as_str()).collect();
        assert_eq!(paths, vec!["/cwd", "", "/ws/b", "/ws/a", "/ws/c"]);
        assert_eq!(merged[0].source, Source::Cwd);
        assert_eq!(merged[1].source, Source::Browse);
        assert_eq!(merged[2].source, Source::Labels);
        assert_eq!(merged[4].source, Source::Recents);
    }

    #[test]
    fn merge_cwd_wins_over_label_and_recent() {
        let containers = vec![container("devbox-a", "running", "/ws/a")];
        let merged = merge(Some("/ws/a"), &containers, &["/ws/a".to_string()]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].source, Source::Cwd);
        assert_eq!(merged[1].source, Source::Browse);
    }

    #[test]
    fn move_clamps_at_ends_without_wrapping() {
        let mut view = WorkspaceList::new();
        view.items = vec![
            ws("/a", Source::Cwd),
            ws("/b", Source::Labels),
            ws("/c", Source::Recents),
        ];
        // At the top: up stays put (ranger-style, no wrap to the end).
        view.move_up();
        assert_eq!(view.cursor, 0);
        view.move_down();
        view.move_down();
        assert_eq!(view.cursor, 2);
        // At the bottom: down stays put (no wrap to the top).
        view.move_down();
        assert_eq!(view.cursor, 2);
        view.move_up();
        view.move_up();
        view.move_up();
        assert_eq!(view.cursor, 0);
        // Empty list: nothing moves, no panic.
        let mut empty = WorkspaceList::new();
        empty.move_down();
        empty.move_up();
        empty.move_to_bottom();
        assert_eq!(empty.cursor, 0);
    }

    #[test]
    fn move_to_top_and_bottom_jumps() {
        let mut view = WorkspaceList::new();
        view.items = vec![
            ws("/a", Source::Cwd),
            ws("/b", Source::Labels),
            ws("/c", Source::Recents),
        ];
        view.move_to_bottom();
        assert_eq!(view.cursor, 2);
        view.move_to_top();
        assert_eq!(view.cursor, 0);
    }

    #[test]
    fn page_moves_use_rendered_height() {
        let mut view = WorkspaceList::new();
        view.items = (0..10)
            .map(|i| ws(&format!("/w{i}"), Source::Recents))
            .collect();
        view.page = 3;
        view.move_pages(1);
        assert_eq!(view.cursor, 3);
        view.move_pages(1);
        assert_eq!(view.cursor, 6);
        // Clamps at the last row.
        view.move_pages(1);
        assert_eq!(view.cursor, 9);
        view.move_pages(-1);
        assert_eq!(view.cursor, 6);
        view.move_pages(-1);
        assert_eq!(view.cursor, 3);
        // A quantifier scales the move: two pages up (clamps at the top).
        view.move_pages(-2);
        assert_eq!(view.cursor, 0);
        view.move_pages(-1);
        assert_eq!(view.cursor, 0);
    }

    #[test]
    fn half_page_moves_split_the_rendered_height() {
        let mut view = WorkspaceList::new();
        view.items = (0..10)
            .map(|i| ws(&format!("/w{i}"), Source::Recents))
            .collect();
        view.page = 4;
        assert_eq!(view.half_page_step(), 2);
        view.move_half_pages(1);
        assert_eq!(view.cursor, 2);
        // A quantifier scales it: two half pages.
        view.move_half_pages(2);
        assert_eq!(view.cursor, 6);
        view.move_half_pages(-1);
        assert_eq!(view.cursor, 4);
        // Clamps at both ends.
        view.move_half_pages(-10);
        assert_eq!(view.cursor, 0);
        view.move_half_pages(10);
        assert_eq!(view.cursor, 9);
        // An odd page height still halves to at least one row.
        view.page = 1;
        assert_eq!(view.half_page_step(), 1);
    }

    #[test]
    fn move_by_steps_and_clamps() {
        let mut view = WorkspaceList::new();
        view.items = (0..10)
            .map(|i| ws(&format!("/w{i}"), Source::Recents))
            .collect();
        // `3j` / `k`: a numeric prefix scales the single-row step.
        view.move_by(3);
        assert_eq!(view.cursor, 3);
        view.move_by(-1);
        assert_eq!(view.cursor, 2);
        // Overshooting either end clamps instead of wrapping.
        view.move_by(100);
        assert_eq!(view.cursor, 9);
        view.move_by(-100);
        assert_eq!(view.cursor, 0);
    }

    #[test]
    fn move_to_index_and_percent() {
        let mut view = WorkspaceList::new();
        view.items = (0..10)
            .map(|i| ws(&format!("/w{i}"), Source::Recents))
            .collect();
        // `5gg`: the fifth line is index 4.
        view.move_to_index(4);
        assert_eq!(view.cursor, 4);
        // An out-of-range line clamps to the last row.
        view.move_to_index(99);
        assert_eq!(view.cursor, 9);
        // `%` is the middle, `N%` is N percent in.
        view.move_to_percent(50);
        assert_eq!(view.cursor, 5);
        view.move_to_percent(30);
        assert_eq!(view.cursor, 3);
        view.move_to_percent(0);
        assert_eq!(view.cursor, 0);
        view.move_to_percent(100);
        assert_eq!(view.cursor, 9);
        view.move_to_percent(150); // over 100 clamps
        assert_eq!(view.cursor, 9);
        // Empty list: nothing moves, no panic.
        let mut empty = WorkspaceList::new();
        empty.move_to_index(3);
        empty.move_to_percent(50);
        empty.move_pages(1);
        empty.move_half_pages(1);
        assert_eq!(empty.cursor, 0);
    }

    #[test]
    fn filter_keeps_focus_and_sorts_by_score() {
        let mut view = WorkspaceList::new();
        view.items = vec![
            ws("/home/user/projects/lang", Source::Recents),
            ws("/home/user/projects/laundry", Source::Labels),
            ws("/other/lang", Source::Recents),
        ];
        view.cursor = 1; // laundry
        view.enter_filter();
        view.push_filter_char('l');
        // Both "lang" entries and "laundry" match "l"; the focused entry
        // stays focused even though the list reshaped.
        assert_eq!(view.current().unwrap().path, "/home/user/projects/laundry");
        view.push_filter_char('a');
        assert_eq!(view.current().unwrap().path, "/home/user/projects/laundry");
        // "ng" ranks the boundary-consecutive "/home/user/projects/lang"
        // above the others; finish with "lang".
        for c in "ng".chars() {
            view.push_filter_char(c);
        }
        assert_eq!(view.filtered.len(), 2);
        assert_eq!(view.filtered[0].path, "/home/user/projects/lang");
        // Clearing the filter returns to browse order with focus preserved.
        view.clear_filter();
        assert_eq!(view.items.len(), 3);
        assert_eq!(view.current().unwrap().path, "/home/user/projects/lang");
    }
}