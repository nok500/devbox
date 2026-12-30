use std::process::Command;

/// A devbox-managed container as shown in the dashboard.
#[derive(Debug, Clone)]
pub struct Container {
    pub id: String,
    pub name: String,
    /// Docker state: "running", "exited", "created", ...
    pub state: String,
    /// Human-readable docker status, e.g. "Up 5 minutes" or "Exited (0) ...".
    pub status: String,
    pub image: String,
    /// Value of the devbox.workspace label ("" when absent).
    pub workspace: String,
}

const PS_FORMAT: &str =
    "{{.ID}}\t{{.Names}}\t{{.State}}\t{{.Status}}\t{{.Image}}\t{{.Label \"devbox.workspace\"}}";

/// List all devbox-managed containers (any state), sorted by name.
///
/// Uses the same data source and label scheme as the bash CLI:
/// `docker ps -a --filter label=devbox.managed=true`. The {{.Label}} template
/// function extracts individual labels safely (values may contain commas,
/// which the JSON output's joined Labels string would mangle).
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
            image: fields[4].to_string(),
            workspace: fields[5].to_string(),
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