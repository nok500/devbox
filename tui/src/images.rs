//! The devbox images usable with `up`, shown in the middle pane and offered
//! by the top pane's image picker.
//!
//! Sources, mirroring the bash CLI's `discover_registry_images` /
//! `prompt_select_image`:
//!
//! 1. the default template image (`devbox-base:latest`), always listed first
//!    and marked as the default;
//! 2. local repo templates (`templates/<name>/Dockerfile` ->
//!    `devbox-<name>:latest`);
//! 3. any other `devbox-*` image present locally (registry-prefixed refs are
//!    normalised to their shorthand form).
//!
//! Shorthand refs (`devbox-rea:latest`) are what `devbox up --image=...`
//! takes: the CLI resolves them against `DEVBOX_REGISTRY` (pull, tag, or
//! local-build fallback), so the TUI needs no registry credentials or
//! network access of its own.

use std::path::{Path, PathBuf};

use crate::docker;

/// One image devbox can use with `up`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevboxImage {
    /// Reference passed to `devbox up --image=<reference>` (shorthand form).
    pub reference: String,
    /// The default template image (always first in the list).
    pub is_default: bool,
    /// Present locally, as the shorthand ref or its registry-prefixed form.
    pub local: bool,
    /// 12-char image ID when local.
    pub id: String,
    /// Image size when local, e.g. "1.2GB".
    pub size: String,
}

/// Repo root inferred from the CLI path (`<repo>/bin/devbox` -> `<repo>`),
/// when that directory actually holds a `templates/` folder.
pub fn repo_root_from_cli(cli_path: &str) -> Option<PathBuf> {
    let path = Path::new(cli_path);
    let root = path.parent().and_then(|p| p.parent())?;
    root.join("templates").is_dir().then(|| root.to_path_buf())
}

/// Registry prefix for display (`DEVBOX_REGISTRY`, default ghcr.io/nok500).
pub fn registry() -> String {
    std::env::var("DEVBOX_REGISTRY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| "ghcr.io/nok500".to_string())
}

/// Template names with a Dockerfile under `<repo_root>/templates` (sorted).
pub fn template_names(repo_root: Option<&Path>) -> Vec<String> {
    let Some(root) = repo_root else {
        return Vec::new();
    };
    let dir = root.join("templates");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("Dockerfile").is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    names
}

/// Shorthand form of a local image ref: `ghcr.io/nok500/devbox-rea:latest`
/// -> `devbox-rea:latest`; refs that are not `devbox-*` -> `None`.
fn shorthand(ref_: &str) -> Option<String> {
    let (repo, tag) = match ref_.rsplit_once(':') {
        Some((repo, tag)) => (repo, tag),
        None => (ref_, "latest"),
    };
    let tag = if tag.is_empty() { "latest" } else { tag };
    let name = repo.rsplit('/').next()?;
    if name.is_empty() || !name.starts_with("devbox-") || name == "devbox-" {
        return None;
    }
    Some(format!("{name}:{tag}"))
}

/// Merge local images + repo templates into the display list (pure; tested).
///
/// Order: default image first, then templates (sorted), then any remaining
/// local devbox images (sorted). Deduplicated by shorthand reference; an
/// image counts as local when the shorthand ref or its registry-prefixed
/// form is present.
pub fn build(
    local: &[(String, String, String)], // (repo:tag, id, size) from docker images
    templates: &[String],
    registry: &str,
) -> Vec<DevboxImage> {
    let default_ref = "devbox-base:latest";
    let registry = registry.trim_end_matches('/');
    let mut out: Vec<DevboxImage> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    // Local presence for a shorthand ref: exact match preferred, then the
    // registry-prefixed form.
    let find_local = |want: &str| -> Option<(String, String)> {
        let prefixed = format!("{registry}/{want}");
        for (repo_tag, id, size) in local {
            if repo_tag == want {
                return Some((id.clone(), size.clone()));
            }
        }
        for (repo_tag, id, size) in local {
            if *repo_tag == prefixed {
                return Some((id.clone(), size.clone()));
            }
        }
        None
    };

    let mut push = |reference: String, is_default: bool| {
        if seen.contains(&reference) {
            return;
        }
        seen.push(reference.clone());
        let (local, id, size) = match find_local(&reference) {
            Some((id, size)) => (true, id, size),
            None => (false, String::new(), String::new()),
        };
        out.push(DevboxImage {
            reference,
            is_default,
            local,
            id,
            size,
        });
    };

    push(default_ref.to_string(), true);
    for name in templates {
        push(format!("devbox-{name}:latest"), false);
    }
    let mut extras: Vec<String> = local
        .iter()
        .filter_map(|(repo_tag, _, _)| shorthand(repo_tag))
        .collect();
    extras.sort();
    extras.dedup();
    for reference in extras {
        push(reference, false);
    }
    out
}

/// The full image list for the middle pane + the up image picker.
pub fn available(cli_path: &str) -> Result<Vec<DevboxImage>, String> {
    let local = docker::list_images()?;
    let templates = template_names(repo_root_from_cli(cli_path).as_deref());
    Ok(build(&local, &templates, &registry()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(repo_tag: &str, id: &str, size: &str) -> (String, String, String) {
        (repo_tag.to_string(), id.to_string(), size.to_string())
    }

    #[test]
    fn default_and_templates_come_first() {
        let local = vec![img("devbox-rea:latest", "aaa111", "1.0GB")];
        let out = build(&local, &["rea".to_string()], "ghcr.io/nok500");
        let refs: Vec<&str> = out.iter().map(|i| i.reference.as_str()).collect();
        assert_eq!(refs, vec!["devbox-base:latest", "devbox-rea:latest"]);
        assert!(out[0].is_default);
        assert!(!out[0].local);
        assert!(out[1].local);
        assert_eq!(out[1].id, "aaa111");
    }

    #[test]
    fn registry_prefixed_local_images_are_normalised_and_deduped() {
        let local = vec![
            img("ghcr.io/nok500/devbox-base:latest", "bbb222", "900MB"),
            img("devbox-base:latest", "bbb222", "900MB"),
        ];
        let out = build(&local, &[], "ghcr.io/nok500");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].reference, "devbox-base:latest");
        assert!(out[0].local);
        // The exact shorthand match wins over the prefixed form.
        assert_eq!(out[0].id, "bbb222");
    }

    #[test]
    fn extra_local_devbox_images_are_listed_sorted() {
        let local = vec![
            img("devbox-zed:latest", "z", "1GB"),
            img("vsc-something:latest", "v", "2GB"), // not a devbox image
            img("devbox-alpha:nightly", "a", "1GB"),
        ];
        let out = build(&local, &["rea".to_string()], "ghcr.io/nok500");
        let refs: Vec<&str> = out.iter().map(|i| i.reference.as_str()).collect();
        assert_eq!(
            refs,
            vec![
                "devbox-base:latest",
                "devbox-rea:latest",
                "devbox-alpha:nightly",
                "devbox-zed:latest"
            ]
        );
        // vsc-* build images are never offered.
        assert!(!refs.contains(&"vsc-something:latest"));
    }

    #[test]
    fn shorthand_handles_missing_and_odd_tags() {
        assert_eq!(shorthand("devbox-rea:latest").as_deref(), Some("devbox-rea:latest"));
        assert_eq!(shorthand("ghcr.io/nok500/devbox-rea:latest").as_deref(), Some("devbox-rea:latest"));
        assert_eq!(shorthand("devbox-x:").as_deref(), Some("devbox-x:latest"));
        assert_eq!(shorthand("devbox-x"), Some("devbox-x:latest".to_string()));
        assert_eq!(shorthand("<none>:"), None);
        assert_eq!(shorthand("alpine:latest"), None);
    }
}