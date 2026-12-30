//! Workspace list for the TUI's top pane.
//!
//! Merges three sources into one pickable list of workspaces:
//!
//! 1. the current working directory (pinned first - the implicit `up`
//!    target when `devbox` is run with no arguments),
//! 2. workspaces discovered from `devbox.workspace` docker labels on
//!    existing containers,
//! 3. the recents file written by the bash CLI (`cmd_up`):
//!    `${XDG_STATE_HOME:-~/.local/state}/devbox/recents`.
//!
//! Includes a small subsequence fuzzy filter (opened with `/`) modelled on
//! fzf's scoring: consecutive and word-boundary matches score higher.
//!
//! Starting a devbox from a workspace (the up-console flow) lives in
//! `app.rs`; this module is the list + filter only.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::docker::Container;

/// Where a workspace entry came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The directory the TUI was started from (pinned first).
    Cwd,
    /// Found via `devbox.workspace` docker labels on containers.
    Labels,
    /// Listed in the recents file written by the bash CLI.
    Recents,
}

/// One workspace row.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub path: String,
    pub source: Source,
    /// The devbox container for this workspace, when one exists.
    pub container: Option<Container>,
}

impl Workspace {
    pub fn state(&self) -> Option<&str> {
        self.container.as_ref().map(|c| c.state.as_str())
    }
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

/// Pure merge (unit-testable): cwd first, then label workspaces (container
/// order), then recents; deduplicated by path; containers attached by
/// workspace path.
pub fn merge(cwd: Option<&str>, containers: &[Container], recents: &[String]) -> Vec<Workspace> {
    let mut out: Vec<Workspace> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Current directory, pinned first as the implicit up target.
    if let Some(cwd) = cwd {
        if seen.insert(cwd.to_string()) {
            out.push(Workspace {
                path: cwd.to_string(),
                source: Source::Cwd,
                container: None,
            });
        }
    }

    // 2. Label workspaces from containers.
    for c in containers {
        if c.workspace.is_empty() {
            continue;
        }
        if seen.insert(c.workspace.clone()) {
            out.push(Workspace {
                path: c.workspace.clone(),
                source: Source::Labels,
                container: None,
            });
        }
    }

    // 3. Recents from the state file.
    for path in recents {
        if seen.insert(path.clone()) {
            out.push(Workspace {
                path: path.clone(),
                source: Source::Recents,
                container: None,
            });
        }
    }

    // Attach containers by workspace path.
    for ws in &mut out {
        ws.container = containers.iter().find(|c| c.workspace == ws.path).cloned();
    }
    out
}

/// The top pane's workspace list: merged items, fuzzy filter, cursor, scroll.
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
}

impl WorkspaceList {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            filtered: Vec::new(),
            filter: String::new(),
            cursor: 0,
            scroll: 0,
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

    pub fn move_down(&mut self) {
        let len = self.visible().len();
        if len == 0 {
            return;
        }
        self.cursor = if self.cursor + 1 < len { self.cursor + 1 } else { 0 };
    }

    pub fn move_up(&mut self) {
        let len = self.visible().len();
        if len == 0 {
            return;
        }
        self.cursor = if self.cursor > 0 { self.cursor - 1 } else { len - 1 };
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
        }
    }

    fn ws(path: &str, source: Source, container: Option<Container>) -> Workspace {
        Workspace {
            path: path.to_string(),
            source,
            container,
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
        assert_eq!(paths, vec!["/cwd", "/ws/b", "/ws/a", "/ws/c"]);
        assert_eq!(merged[0].source, Source::Cwd);
        assert_eq!(merged[1].source, Source::Labels);
        assert_eq!(merged[3].source, Source::Recents);
        // Containers attach by workspace path; cwd has none.
        assert!(merged[0].container.is_none());
        let a = merged.iter().find(|w| w.path == "/ws/a").unwrap();
        assert_eq!(a.container.as_ref().unwrap().name, "devbox-a");
        assert_eq!(a.state(), Some("running"));
    }

    #[test]
    fn merge_cwd_wins_over_label_and_recent() {
        let containers = vec![container("devbox-a", "running", "/ws/a")];
        let merged = merge(Some("/ws/a"), &containers, &["/ws/a".to_string()]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].source, Source::Cwd);
        // The container still attaches to the cwd entry.
        assert_eq!(merged[0].state(), Some("running"));
    }

    #[test]
    fn filter_keeps_focus_and_sorts_by_score() {
        let mut view = WorkspaceList::new();
        view.items = vec![
            ws("/home/user/projects/lang", Source::Recents, None),
            ws("/home/user/projects/laundry", Source::Labels, None),
            ws("/other/lang", Source::Recents, None),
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