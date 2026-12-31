use std::process::Command;

/// A devbox-managed container as shown in the devboxes pane.
#[derive(Debug, Clone)]
pub struct Container {
    pub id: String,
    pub name: String,
    /// Docker state: "running", "exited", "created", ...
    pub state: String,
    /// Human-readable docker status, e.g. "Up 5 minutes" or "Exited (0) ...".
    pub status: String,
    /// Value of the devbox.workspace label ("" when absent).
    pub workspace: String,
    /// Value of the devbox.hostname label ("" when absent): the container's
    /// Tailscale hostname. Remote-devbox discovery skips tailnet peers
    /// matching a local name or hostname (see `remote::discover`).
    pub hostname: String,
}

const PS_FORMAT: &str = "{{.ID}}\t{{.Names}}\t{{.State}}\t{{.Status}}\t{{.Label \"devbox.workspace\"}}\t{{.Label \"devbox.hostname\"}}";

/// Run `docker <args>` and return stdout, or the trimmed stderr on failure.
fn docker_run(args: &[&str]) -> Result<String, String> {
    let out = Command::new("docker")
        .args(args)
        .output()
        .map_err(|err| format!("failed to run docker: {err}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Normalise a docker image ID to its short 12-char hex form (the
/// `sha256:` prefix may or may not be present depending on the command).
fn image_id12(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("sha256:")
        .unwrap_or(trimmed)
        .chars()
        .take(12)
        .collect()
}

/// List all devbox-managed containers (any state), sorted by name.
///
/// Uses the same data source and label scheme as the bash CLI:
/// `docker ps -a --filter label=devbox.managed=true`. The {{.Label}} template
/// function extracts individual labels safely (values may contain commas,
/// which the JSON output's joined Labels string would mangle).
///
/// Containers created before the `devbox.hostname` label existed report an
/// empty hostname; remote discovery also dedups by container name, which
/// equals the Tailscale hostname under the default naming.
pub fn list() -> Result<Vec<Container>, String> {
    let out = Command::new("docker")
        .args(["ps", "-a", "--filter", "label=devbox.managed=true", "--format", PS_FORMAT])
        .output()
        .map_err(|err| format!("failed to run docker: {err}"))?;
    if !out.status.success() {
        return Err(format!(
            "docker ps failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let mut containers = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 6 {
            continue;
        }
        containers.push(Container {
            id: fields[0].to_string(),
            name: fields[1].to_string(),
            state: fields[2].to_string(),
            status: fields[3].to_string(),
            workspace: fields[4].to_string(),
            hostname: fields[5].to_string(),
        });
    }
    containers.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(containers)
}

/// Run `docker <verb> <id>` and map it to a human-readable outcome message.
pub fn run_action(verb: &str, id: &str, name: &str) -> Result<String, String> {
    let out = Command::new("docker")
        .arg(verb)
        .arg(id)
        .output()
        .map_err(|err| format!("failed to run docker {verb}: {err}"))?;
    if out.status.success() {
        let past = match verb {
            "start" => "Started",
            "stop" => "Stopped",
            other => other,
        };
        Ok(format!("{past} {name}"))
    } else {
        Err(format!(
            "docker {verb} {name} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

// --- prune data layer ------------------------------------------------------

/// IDs of every container on the host (`docker ps -a --format '{{.ID}}'`).
pub fn all_container_ids() -> Result<Vec<String>, String> {
    let stdout = docker_run(&["ps", "-a", "--format", "{{.ID}}"])?;
    Ok(nonempty_lines(&stdout))
}

/// Short image IDs of the given containers, in one batched `docker inspect`.
///
/// Falls back to per-container inspection (skipping failures, like the bash
/// `|| continue`) if the batch call fails, e.g. because a container was
/// removed between listing and inspecting.
pub fn inspect_image_ids(cids: &[String]) -> Result<Vec<String>, String> {
    if cids.is_empty() {
        return Ok(Vec::new());
    }
    let mut args: Vec<String> = vec!["inspect".into(), "--format".into(), "{{.Image}}".into()];
    args.extend(cids.iter().cloned());
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    match docker_run(&refs) {
        Ok(stdout) => Ok(nonempty_lines(&stdout).into_iter().map(|l| image_id12(&l)).collect()),
        Err(_) => {
            let mut ids = Vec::new();
            for cid in cids {
                if let Ok(stdout) = docker_run(&["inspect", "--format", "{{.Image}}", cid]) {
                    let id = image_id12(&stdout);
                    if !id.is_empty() {
                        ids.push(id);
                    }
                }
            }
            Ok(ids)
        }
    }
}

/// Image short ID + named-volume mounts of one container, via a single
/// `docker inspect`. Bind mounts are excluded (user data, never pruned).
pub fn inspect_container(cid: &str) -> Result<(String, Vec<String>), String> {
    const TEMPLATE: &str =
        "{{.Image}}\t{{range .Mounts}}{{if eq .Type \"volume\"}}{{.Name}} {{end}}{{end}}";
    let stdout = docker_run(&["inspect", "--format", TEMPLATE, cid])?;
    let line = stdout.lines().next().unwrap_or("");
    let mut fields = line.split('\t');
    let image = fields.next().unwrap_or("");
    let mounts = fields
        .next()
        .unwrap_or("")
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();
    Ok((image_id12(image), mounts))
}

/// All images as (repo:tag, short ID, size), from `docker images`.
pub fn list_images() -> Result<Vec<(String, String, String)>, String> {
    let stdout = docker_run(&[
        "images",
        "--format",
        "{{.Repository}}:{{.Tag}}\t{{.ID}}\t{{.Size}}",
    ])?;
    let mut out = Vec::new();
    for line in stdout.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 3 {
            continue;
        }
        out.push((
            fields[0].to_string(),
            image_id12(fields[1]),
            fields[2].to_string(),
        ));
    }
    Ok(out)
}

/// IDs of every container referencing the given volume
/// (`docker ps -a --filter volume=<name>`).
pub fn volume_referrers(name: &str) -> Result<Vec<String>, String> {
    let filter = format!("volume={name}");
    let stdout = docker_run(&["ps", "-a", "--filter", &filter, "--format", "{{.ID}}"])?;
    Ok(nonempty_lines(&stdout))
}

/// `docker rm <id>`; message mirrors the bash prune plan executor.
pub fn remove_container(id: &str, name: &str) -> Result<String, String> {
    match docker_run(&["rm", id]) {
        Ok(_) => Ok(format!("Removed container {name} ({id})")),
        Err(err) => Err(format!("Failed to remove container {name} ({id}): {err}")),
    }
}

/// `docker volume rm <name>`.
pub fn remove_volume(name: &str) -> Result<String, String> {
    match docker_run(&["volume", "rm", name]) {
        Ok(_) => Ok(format!("Removed volume {name}")),
        Err(err) => Err(format!("Failed to remove volume {name}: {err}")),
    }
}

/// `docker rmi <repo:tag>`. Docker prints "Deleted:" only when the image
/// layers were actually removed; a plain "Untagged:" means the image data is
/// still referenced by another tag or container (bash parses the same marker).
pub fn remove_image(repo_tag: &str, id: &str, size: &str) -> Result<String, String> {
    let out = Command::new("docker")
        .args(["rmi", repo_tag])
        .output()
        .map_err(|err| format!("failed to run docker rmi: {err}"))?;
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        if combined.contains("Deleted:") {
            Ok(format!("Removed image {repo_tag} ({id}, {size})"))
        } else {
            Ok(format!(
                "Untagged image {repo_tag} (image data kept: still referenced by another tag or container)"
            ))
        }
    } else {
        let joined = combined.lines().collect::<Vec<_>>().join(" | ");
        Err(format!("Failed to remove image {repo_tag}: {joined}"))
    }
}

fn nonempty_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}