//! Remote devbox discovery and probing over the tailnet.
//!
//! Every devbox runs a rex server whose embedded tsnet node joins the host's
//! tailnet under a `devbox-...` hostname, so devboxes started on *other*
//! machines show up as ordinary `tailscale status` peers. This module:
//!
//! - discovers candidate peers ([`discover`]), filtered by the `devbox-`
//!   hostname prefix and deduplicated against local container names and their
//!   `devbox.hostname` labels (a devbox on this machine is already in the
//!   local list);
//! - probes each online candidate's rex server ([`probe`]) for its HTTPS URL,
//!   session count and start time, so the pane can tell a real devbox apart
//!   from any other tailnet device with a similar name.
//!
//! Discovery is a cheap local IPC call and runs synchronously with the pane
//! refresh; probes go over HTTPS and run on background threads (the app
//! reports each outcome through its `Outcome` channel).

use std::collections::HashSet;
use std::process::Command;

/// Hostname prefix identifying a devbox tsnet node (container names and Tailscale
/// hostnames both start with it by default; see `format_devbox_name` in the CLI).
const DEVBOX_PREFIX: &str = "devbox-";

/// Per-attempt limit for a rex probe / status call.
const PROBE_TIMEOUT: &str = "4s";

/// A devbox running on another tailnet machine.
#[derive(Debug, Clone)]
pub struct RemoteDevbox {
    /// Tailnet hostname (e.g. `devbox-my-project`).
    pub hostname: String,
    /// Full DNS name without the trailing dot.
    pub dns_name: String,
    /// First IPv4 Tailscale address ("" when unknown).
    pub tailscale_ip: String,
    /// Peer online state from `tailscale status`.
    pub online: bool,
    /// Last rex probe outcome.
    pub probe: ProbeState,
}

/// Outcome of probing one peer's rex server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeState {
    /// Not probed yet (or a probe is in flight).
    Unprobed,
    /// rex answered `server.status`.
    Ok {
        /// HTTPS URL of the rex server.
        url: String,
        /// Live rex sessions.
        sessions: usize,
        /// RFC 3339 server start time ("" when absent).
        started_at: String,
    },
    /// Peer is online but rex did not answer (short reason for display).
    Unreachable(String),
}

/// Discover remote devboxes via `tailscale status --json`.
///
/// `local_names` holds every local container name plus its `devbox.hostname`
/// label; peers matching those run on *this* machine and are skipped.
pub fn discover(local_names: &HashSet<String>) -> Result<Vec<RemoteDevbox>, String> {
    let out = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .map_err(|err| format!("failed to run tailscale: {err}"))?;
    if !out.status.success() {
        return Err(format!(
            "tailscale status failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let status: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|err| format!("tailscale status: bad JSON: {err}"))?;
    Ok(parse_peers(&status, local_names))
}

/// Pure parsing half of [`discover`] (testable without a tailnet).
pub fn parse_peers(
    status: &serde_json::Value,
    local_names: &HashSet<String>,
) -> Vec<RemoteDevbox> {
    let mut out = Vec::new();
    let Some(peers) = status.get("Peer").and_then(|p| p.as_object()) else {
        return out;
    };
    for peer in peers.values() {
        let dns_name = peer
            .get("DNSName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim_end_matches('.')
            .to_string();
        let hostname = peer
            .get("HostName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        // The node identifies itself by hostname; fall back to the DNS first
        // label when HostName is missing.
        let hostname = if hostname.is_empty() {
            dns_name
                .split('.')
                .next()
                .unwrap_or("")
                .to_string()
        } else {
            hostname
        };
        if !hostname.starts_with(DEVBOX_PREFIX) || local_names.contains(&hostname) {
            continue;
        }
        let online = peer
            .get("Online")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // Prefer an IPv4 address for display; fall back to whatever is there.
        let tailscale_ip = peer
            .get("TailscaleIPs")
            .and_then(|v| v.as_array())
            .and_then(|ips| {
                ips.iter()
                    .filter_map(|ip| ip.as_str())
                    .find(|ip| !ip.contains(':'))
                    .or_else(|| ips.iter().filter_map(|ip| ip.as_str()).next())
            })
            .unwrap_or("");
        out.push(RemoteDevbox {
            hostname,
            dns_name,
            tailscale_ip: tailscale_ip.to_string(),
            online,
            probe: ProbeState::Unprobed,
        });
    }
    out.sort_by(|a, b| a.hostname.cmp(&b.hostname));
    out
}

/// Probe one peer's rex server: `rex -S <url> api call server.status`.
///
/// Any failure (rex missing, timeout, auth, non-JSON) becomes
/// [`ProbeState::Unreachable`] — the peer stays listed, dimmed.
pub fn probe(r: &RemoteDevbox) -> ProbeState {
    let url = format!("https://{}", r.dns_name);
    let out = Command::new("rex")
        .args([
            "-S",
            &url,
            "--timeout",
            PROBE_TIMEOUT,
            "api",
            "call",
            "server.status",
        ])
        .output();
    match out {
        Err(err) => ProbeState::Unreachable(format!("rex: {err}")),
        Ok(out) if out.status.success() => {
            let raw = String::from_utf8_lossy(&out.stdout);
            match parse_server_status(&raw, &r.dns_name) {
                Some(probe) => probe,
                None => ProbeState::Unreachable("rex: unparseable server.status".into()),
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let reason = stderr
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("rex probe failed")
                .trim();
            ProbeState::Unreachable(truncate(reason, 60))
        }
    }
}

/// Parse a `rex api call server.status` JSON payload into a probe outcome.
///
/// `dns_name` is the fallback for the HTTPS URL when the payload omits it.
pub fn parse_server_status(json: &str, dns_name: &str) -> Option<ProbeState> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let url = v
        .pointer("/tailscale/https/url")
        .and_then(|u| u.as_str())
        .filter(|u| !u.is_empty())
        .unwrap_or(&format!("https://{dns_name}"))
        .to_string();
    let sessions = v
        .get("session_count")
        .and_then(|s| s.as_u64())
        .unwrap_or(0) as usize;
    let started_at = v
        .get("started_at")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    Some(ProbeState::Ok {
        url,
        sessions,
        started_at,
    })
}

/// Pretty-print a JSON payload for the output popup (raw on parse failure).
pub fn pretty_json(raw: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| raw.to_string()),
        Err(_) => raw.to_string(),
    }
}

/// Seconds since the Unix epoch from a rex `started_at` RFC 3339 timestamp
/// (e.g. `2026-12-31T18:05:53.164448516Z`). Fractional seconds are dropped;
/// a non-UTC offset is treated as UTC (rex reports `Z` for its own nodes).
pub fn started_unix(ts: &str) -> Option<i64> {
    let (date, time) = ts.split_once('T')?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Time up to the first '.', '+' or 'Z'.
    let time = time
        .split(['.', '+', 'Z', 'z'])
        .next()
        .unwrap_or(time);
    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let min: i64 = time_parts.next()?.parse().ok()?;
    let sec: i64 = time_parts.next()?.parse().ok()?;
    if !(0..24).contains(&hour) || !(0..60).contains(&min) || !(0..60).contains(&sec) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

/// Days since the Unix epoch for a proleptic Gregorian date
/// (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (m as i64 + 9) % 12; // March-based month, [0, 11]
    let doy = (153 * mp + 2) / 5 + d as i64 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Truncate to `width` characters, marking the cut with an ellipsis.
fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_peers_filters_dedups_and_sorts() {
        let status = serde_json::json!({
            "Self": {"Online": true},
            "Peer": {
                "p1": {
                    "HostName": "devbox-other-project",
                    "DNSName": "devbox-other-project.tailnet.ts.net.",
                    "Online": true,
                    "TailscaleIPs": ["fd7a:115c:a1e0::1", "100.64.0.2"],
                },
                "p2": {
                    "HostName": "devbox-local-one",
                    "DNSName": "devbox-local-one.tailnet.ts.net.",
                    "Online": true,
                    "TailscaleIPs": ["100.64.0.3"],
                },
                "p3": {
                    "HostName": "some-laptop",
                    "DNSName": "some-laptop.tailnet.ts.net.",
                    "Online": false,
                    "TailscaleIPs": ["100.64.0.4"],
                },
                "p4": {
                    "HostName": "",
                    "DNSName": "devbox-offline.tailnet.ts.net.",
                    "Online": false,
                    "TailscaleIPs": null,
                },
                "p5": {
                    "HostName": "devbox-alpha",
                    "DNSName": "devbox-alpha.tailnet.ts.net.",
                    "Online": true,
                    "TailscaleIPs": ["100.64.0.5"],
                },
            }
        });
        // "devbox-local-one" runs on this machine (container name label).
        let local: HashSet<String> = ["devbox-local-one".to_string()].into_iter().collect();
        let found = parse_peers(&status, &local);
        let names: Vec<&str> = found.iter().map(|r| r.hostname.as_str()).collect();
        // Sorted, local peer deduped, non-devbox peer filtered; the DNS-label
        // fallback keeps the empty-HostName peer.
        assert_eq!(names, vec!["devbox-alpha", "devbox-offline", "devbox-other-project"]);
        assert!(found[0].online);
        assert!(!found[1].online);
        assert_eq!(found[1].probe, ProbeState::Unprobed);
        // IPv4 preferred over the IPv6 entry.
        assert_eq!(found[2].tailscale_ip, "100.64.0.2");
        assert_eq!(found[2].dns_name, "devbox-other-project.tailnet.ts.net");
    }

    #[test]
    fn parse_peers_without_peer_map_is_empty() {
        let local: HashSet<String> = HashSet::new();
        assert!(parse_peers(&serde_json::json!({}), &local).is_empty());
    }

    #[test]
    fn parse_server_status_extracts_url_sessions_uptime() {
        let json = r#"{"pid":423,"session_count":2,
            "started_at":"2026-12-31T18:05:53.164448516Z",
            "tailscale":{"state":"running",
                "https":{"state":"available","url":"https://devbox-x.tailnet.ts.net"}}}"#;
        match parse_server_status(json, "fallback.tailnet.ts.net").unwrap() {
            ProbeState::Ok { url, sessions, started_at } => {
                assert_eq!(url, "https://devbox-x.tailnet.ts.net");
                assert_eq!(sessions, 2);
                assert_eq!(started_at, "2026-12-31T18:05:53.164448516Z");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        // Missing https block: fall back to the DNS name.
        let json = r#"{"session_count":0,"started_at":""}"#;
        match parse_server_status(json, "devbox-x.tailnet.ts.net").unwrap() {
            ProbeState::Ok { url, sessions, started_at } => {
                assert_eq!(url, "https://devbox-x.tailnet.ts.net");
                assert_eq!(sessions, 0);
                assert_eq!(started_at, "");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        // Garbage is not a server status.
        assert!(parse_server_status("not json", "x").is_none());
    }

    #[test]
    fn started_unix_matches_gnu_date() {
        // Vectors computed with `date -u -d ... +%s`.
        assert_eq!(started_unix("2026-12-31T18:05:53.164448516Z"), Some(1_798_740_353));
        assert_eq!(started_unix("2024-02-29T12:00:00Z"), Some(1_709_208_000)); // leap day
        assert_eq!(started_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(started_unix("2026-12-31T18:05:53"), Some(1_798_740_353)); // no Z
        assert_eq!(started_unix("garbage"), None);
        assert_eq!(started_unix("2026-13-01T00:00:00Z"), None); // month out of range
    }

    #[test]
    fn pretty_json_passes_through_garbage() {
        assert_eq!(pretty_json("not json"), "not json");
        assert!(pretty_json(r#"{"a":1}"#).contains("\n"));
    }
}