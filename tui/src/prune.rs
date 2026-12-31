//! Prune flow: collect devbox leftovers (stopped containers, orphaned
//! volumes, stale `vsc-*` build images), let the user multi-select them,
//! preview the removal plan, and execute it.
//!
//! Semantics are a faithful port of the bash `devbox prune` menu
//! (`prune_collect_*` / `prune_build_plan` / `prune_execute_plan` in
//! `bin/devbox`):
//! - only stopped devbox-managed containers are offered;
//! - volumes are offered only when no container outside the stopped set
//!   references them (bind mounts are user data and never offered);
//! - certificate volumes (`devbox-certs-*`) are never offered or swept: they
//!   outlive their containers on purpose;
//! - images are only `vsc-*` devcontainer build tags; an image whose ID is
//!   still referenced by a kept container is offered as untag-only, and an
//!   in-use ID with fewer than two tags is not offered at all;
//! - selection pulls containers in automatically: volumes drag in their
//!   stopped owner containers, full image removals drag in their stopped
//!   owner containers, and an orphan sweep removes the volumes of removed
//!   containers when nothing kept references them;
//! - removal order is containers -> volumes -> images, because
//!   `docker volume rm` fails while a container still attaches the volume.

use std::collections::{HashMap, HashSet};

use crate::docker::{self, Container};

/// Volumes holding one Tailscale name's HTTPS certificates, kept across
/// container removal (`CERT_VOLUME_PREFIX` in `bin/devbox`).
const CERT_VOLUME_PREFIX: &str = "devbox-certs-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Container,
    Volume,
    Image,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::Container => "Containers",
            Category::Volume => "Volumes",
            Category::Image => "Images",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Category::Container => "stopped devbox containers",
            Category::Volume => "volumes attached only to stopped devbox containers",
            Category::Image => "devbox build images (vsc-*) unused or stale",
        }
    }
}

/// One selectable leftover in the prune view.
#[derive(Debug, Clone)]
pub struct Item {
    /// Removal target: container ID, volume name, or image repo:tag.
    pub id: String,
    /// Display name: container name, volume name, or image repo:tag.
    pub name: String,
    pub category: Category,
    /// Extra context column: container status, referrer count, image size.
    pub detail: String,
    pub selected: bool,
    /// Containers: 12-char image ID (owner matching on image removal).
    /// Images: the 12-char image ID itself. Empty elsewhere.
    pub image_id: String,
    /// Containers only: named-volume mounts, for the orphan sweep.
    pub mounts: Vec<String>,
    /// Volumes only: IDs of every container referencing the volume.
    pub refs: Vec<String>,
    /// Images only: tag-only removal (image data still referenced by a kept
    /// container); the removal target stays the repo:tag either way.
    pub untag_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Collecting candidates from docker (background thread).
    Loading,
    /// Multi-select list.
    Selecting,
    /// Plan preview popup.
    Confirming,
    /// Executing the plan (background thread).
    Executing,
    /// Results popup after execution.
    Done,
}

pub struct PruneView {
    pub items: Vec<Item>,
    pub cursor: usize,
    /// First visible item row (the list scrolls manually to keep the cursor
    /// on screen).
    pub scroll: usize,
    pub phase: Phase,
    pub plan: Option<Plan>,
    pub results: Vec<PruneResult>,
}

impl PruneView {
    pub fn loading() -> Self {
        Self {
            items: Vec::new(),
            cursor: 0,
            scroll: 0,
            phase: Phase::Loading,
            plan: None,
            results: Vec::new(),
        }
    }

    pub fn reset_for_scan(&mut self) {
        self.items = Vec::new();
        self.cursor = 0;
        self.scroll = 0;
        self.plan = None;
        self.results = Vec::new();
        self.phase = Phase::Loading;
    }

    pub fn move_down(&mut self) {
        if !self.items.is_empty() {
            self.cursor = (self.cursor + 1).min(self.items.len() - 1);
        }
    }

    pub fn move_up(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    pub fn toggle_cursor(&mut self) {
        if let Some(item) = self.items.get_mut(self.cursor) {
            item.selected = !item.selected;
        }
    }

    pub fn toggle_all(&mut self) {
        let all_selected = !self.items.is_empty() && self.items.iter().all(|i| i.selected);
        for item in &mut self.items {
            item.selected = !all_selected;
        }
    }

    pub fn selected_count(&self) -> usize {
        self.items.iter().filter(|i| i.selected).count()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub containers: Vec<PlanContainer>,
    pub volumes: Vec<String>,
    pub images: Vec<PlanImage>,
    /// Selected volumes that turned out unsafe and are skipped with a warning.
    pub skipped_volumes: Vec<String>,
    /// Volumes kept because a container that stays still references them.
    pub kept_volumes: Vec<String>,
    /// True when containers were added automatically (volume/image ownership).
    pub note_auto_containers: bool,
}

#[derive(Debug, Clone)]
pub struct PlanContainer {
    pub name: String,
    pub id: String,
    pub status: String,
    /// Added automatically because a selected volume/image references it.
    pub auto: bool,
}

#[derive(Debug, Clone)]
pub struct PlanImage {
    pub repo_tag: String,
    pub id: String,
    pub size: String,
    pub untag: bool,
}

/// Per-item outcome of plan execution.
#[derive(Debug, Clone)]
pub struct PruneResult {
    pub ok: bool,
    pub message: String,
}

/// Collect prune candidates, mirroring the bash `prune_collect_*` functions.
pub fn collect() -> Result<Vec<Item>, String> {
    // Stopped devbox-managed containers (bash skips statuses starting "Up ").
    let stopped: Vec<Container> = docker::list()?
        .into_iter()
        .filter(|c| !c.status.starts_with("Up "))
        .collect();
    let stopped_ids: HashSet<String> = stopped.iter().map(|c| c.id.clone()).collect();

    // Image ID + named-volume mounts per stopped container (one inspect each,
    // like bash; a container that cannot be inspected still appears, without
    // mounts or image ID).
    let mut items: Vec<Item> = Vec::new();
    let mut volume_mounts: Vec<(String, Vec<String>)> = Vec::new();
    for c in &stopped {
        let (image_id, mut mounts) = docker::inspect_container(&c.id).unwrap_or_default();
        mounts.retain(|v| !v.starts_with(CERT_VOLUME_PREFIX));
        items.push(Item {
            id: c.id.clone(),
            name: c.name.clone(),
            category: Category::Container,
            detail: c.status.clone(),
            selected: false,
            image_id,
            mounts: mounts.clone(),
            refs: Vec::new(),
            untag_only: false,
        });
        volume_mounts.push((c.id.clone(), mounts));
    }

    // Volume candidates: deduplicated mounts of stopped containers. Only
    // offer volumes that no container outside the stopped set references;
    // bind mounts are user data and never appear here.
    let mut seen = HashSet::new();
    let mut volume_items: Vec<Item> = Vec::new();
    for (_, mounts) in &volume_mounts {
        for vname in mounts {
            if !seen.insert(vname.clone()) {
                continue;
            }
            // A referrer lookup failure yields no refs; bash behaves the same
            // (empty loop -> volume still offered), and execution surfaces a
            // real problem if the volume turns out to be attached.
            let refs = docker::volume_referrers(vname).unwrap_or_default();
            if refs.iter().all(|r| stopped_ids.contains(r)) {
                volume_items.push(Item {
                    id: vname.clone(),
                    name: vname.clone(),
                    category: Category::Volume,
                    detail: format!("{} container(s)", refs.len()),
                    selected: false,
                    image_id: String::new(),
                    mounts: Vec::new(),
                    refs,
                    untag_only: false,
                });
            }
        }
    }
    volume_items.sort_by(|a, b| a.name.cmp(&b.name));

    // Image candidates: vsc-* tags. An ID still referenced by a container
    // outside the stopped set is in use; in-use IDs need at least two tags
    // to be offered (otherwise removal is impossible without -f), and are
    // then tag-only.
    let all_ids = docker::all_container_ids()?;
    let others: Vec<String> = all_ids
        .into_iter()
        .filter(|id| !stopped_ids.contains(id))
        .collect();
    let in_use: HashSet<String> = docker::inspect_image_ids(&others)?.into_iter().collect();
    let images = docker::list_images()?;
    let mut tag_count: HashMap<String, usize> = HashMap::new();
    for (_, id, _) in &images {
        *tag_count.entry(id.clone()).or_default() += 1;
    }
    let mut image_items: Vec<Item> = Vec::new();
    for (repo_tag, id, size) in images {
        if !repo_tag.starts_with("vsc-") {
            continue;
        }
        let untag_only = if in_use.contains(&id) {
            if tag_count.get(&id).copied().unwrap_or(0) < 2 {
                continue; // in use with a single tag: not removable at all
            }
            true
        } else {
            false
        };
        image_items.push(Item {
            id: repo_tag.clone(),
            name: repo_tag,
            category: Category::Image,
            detail: size,
            selected: false,
            image_id: id,
            mounts: Vec::new(),
            refs: Vec::new(),
            untag_only,
        });
    }
    image_items.sort_by(|a, b| a.name.cmp(&b.name));

    items.extend(volume_items);
    items.extend(image_items);
    Ok(items)
}

/// Build the removal plan from the selected items, mirroring bash
/// `prune_build_plan`. Pure (no docker calls): container mounts, image IDs,
/// and volume referrers were captured during `collect`.
pub fn build_plan(items: &[Item]) -> Plan {
    let mut plan = Plan::default();
    let mut rm_container_ids: Vec<String> = Vec::new();

    let stopped_ids: HashSet<String> = items
        .iter()
        .filter(|i| i.category == Category::Container)
        .map(|i| i.id.clone())
        .collect();

    fn add_container(plan: &mut Plan, rm_ids: &mut Vec<String>, item: &Item, auto: bool) {
        if rm_ids.contains(&item.id) {
            return;
        }
        rm_ids.push(item.id.clone());
        plan.containers.push(PlanContainer {
            name: item.name.clone(),
            id: item.id.clone(),
            status: item.detail.clone(),
            auto,
        });
    }

    // 1. Explicitly selected containers.
    for item in items
        .iter()
        .filter(|i| i.selected && i.category == Category::Container)
    {
        add_container(&mut plan, &mut rm_container_ids, item, false);
    }

    // 2. Selected volumes drag in their stopped owner containers (docker
    //    volume rm fails while any container attaches the volume).
    for item in items
        .iter()
        .filter(|i| i.selected && i.category == Category::Volume)
    {
        let mut safe = true;
        for r in &item.refs {
            if stopped_ids.contains(r) {
                match items
                    .iter()
                    .find(|i| i.category == Category::Container && i.id == *r)
                {
                    Some(owner) => add_container(&mut plan, &mut rm_container_ids, owner, true),
                    // Owner vanished from the snapshot: treat as unsafe.
                    None => safe = false,
                }
            }
            // A referrer outside the stopped set cannot reference an offered
            // volume (collection filtered those out), so it never reaches here.
        }
        if safe {
            plan.volumes.push(item.name.clone());
        } else {
            plan.skipped_volumes.push(item.name.clone());
        }
    }

    // 3. Orphan sweep: volumes of removed containers become unattributable
    //    orphans, so queue them too unless a kept container references them.
    //    An offered volume's refs are known from collection; a mount that was
    //    not offered is attached to a container outside the stopped set (hence
    //    outside any removal plan), so it is always kept.
    let mut kept_seen = HashSet::new();
    for container in items
        .iter()
        .filter(|i| i.category == Category::Container && rm_container_ids.contains(&i.id))
    {
        for vname in &container.mounts {
            if plan.volumes.contains(vname) {
                continue;
            }
            let safe = match items
                .iter()
                .find(|i| i.category == Category::Volume && i.name == *vname)
            {
                Some(v) => v.refs.iter().all(|r| rm_container_ids.contains(r)),
                None => false,
            };
            if safe {
                plan.volumes.push(vname.clone());
            } else if kept_seen.insert(vname.clone()) {
                plan.kept_volumes.push(vname.clone());
            }
        }
    }

    // 4. Selected images: full removals drag in the stopped devbox containers
    //    that own the image (so docker rmi can actually remove the layers).
    //    Untag-only images stay referenced by a kept container, so no
    //    container is pulled in for them.
    for item in items
        .iter()
        .filter(|i| i.selected && i.category == Category::Image)
    {
        if !item.untag_only {
            for owner in items.iter().filter(|i| {
                i.category == Category::Container
                    && !i.image_id.is_empty()
                    && i.image_id == item.image_id
            }) {
                add_container(&mut plan, &mut rm_container_ids, owner, true);
            }
        }
        plan.images.push(PlanImage {
            repo_tag: item.name.clone(),
            id: item.image_id.clone(),
            size: item.detail.clone(),
            untag: item.untag_only,
        });
    }

    plan.note_auto_containers = plan.containers.iter().any(|c| c.auto);
    plan
}

/// Execute the plan in removal order (containers -> volumes -> images),
/// returning one result per item. Mirrors bash `prune_execute_plan`.
pub fn execute(plan: &Plan) -> Vec<PruneResult> {
    let mut results: Vec<PruneResult> = Vec::new();
    for c in &plan.containers {
        let (ok, message) = match docker::remove_container(&c.id, &c.name) {
            Ok(msg) => (true, msg),
            Err(err) => (false, err),
        };
        results.push(PruneResult { ok, message });
    }
    for v in &plan.volumes {
        let (ok, message) = match docker::remove_volume(v) {
            Ok(msg) => (true, msg),
            Err(err) => (false, err),
        };
        results.push(PruneResult { ok, message });
    }
    for i in &plan.images {
        let (ok, message) = match docker::remove_image(&i.repo_tag, &i.id, &i.size) {
            Ok(msg) => (true, msg),
            Err(err) => (false, err),
        };
        results.push(PruneResult { ok, message });
    }
    results
}