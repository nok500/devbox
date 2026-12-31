#!/usr/bin/env bash
set -euo pipefail

# Register the ARTEX MCP bridge (artex-mcp-server) into OpenCode & Pi after
# host agent configs have been synced into the container.
#
# The bridge talks to a running ARTEX instance over its authenticated HTTP
# API. The instance URL is resolved in this order:
#
#   1. ARTEX_URL from the environment — forwarded from the host via .env /
#      .env.devbox with DEVBOX_PASSTHROUGH_ENV="ARTEX_URL ARTEX_TOKEN"
#      (points at an external instance, or overrides the local one)
#   2. ~/.local/state/artex/url — written by the local platform on start
#      (boot hook 10-artex-platform.sh runs before this one)
#   3. http://127.0.0.1:8787 — the local platform's default bind address
#
# Registration always happens: the bridge answers the MCP initialize
# handshake without connecting, and its tools report a connection error
# until the instance is reachable.
#
# The operator Bearer token is resolved the same way:
#
#   1. ARTEX_TOKEN from the environment (host passthrough)
#   2. ~/.local/state/artex/operator-token — written by the local platform
#      (auto-setup claims /setup on first start and refreshes the 7-day JWT
#      on every artex start; the hooks keep this registration in sync)
#   3. no token — unauthenticated tools only (e.g. artex_health)

log() { printf '[devbox-artex] %s\n' "$*"; }
warn() { printf '[devbox-artex] WARNING: %s\n' "$*" >&2; }

BIN="artex-mcp-server"
if ! command -v "${BIN}" >/dev/null 2>&1; then
    warn "${BIN} not found on PATH; skipping ARTEX MCP registration."
    exit 0
fi

url="${ARTEX_URL:-}"
if [[ -z "${url}" ]]; then
    state_url="${HOME}/.local/state/artex/url"
    if [[ -s "${state_url}" ]]; then
        url="$(head -n1 "${state_url}")"
    fi
fi
url="${url:-http://127.0.0.1:8787}"

token="${ARTEX_TOKEN:-}"
if [[ -z "${token}" ]]; then
    operator_token_file="${HOME}/.local/state/artex/operator-token"
    if [[ -s "${operator_token_file}" ]]; then
        token="$(head -n1 "${operator_token_file}")"
    fi
fi

# Environment handed to the MCP server at launch (token is optional).
env_json="$(jq -cn \
    --arg url "${url}" \
    --arg token "${token}" \
    '({ARTEX_URL: $url} + (if $token == "" then {} else {ARTEX_TOKEN: $token} end))')"

# Seed a config file when missing or empty; report unparseable content
# (e.g. JSONC comments) instead of clobbering a synced host config.
seed_or_check() {
    local file="$1" seed="$2"
    if [[ ! -s "${file}" ]]; then
        mkdir -p "$(dirname "${file}")"
        printf '%s\n' "${seed}" > "${file}"
        return 0
    fi
    jq empty "${file}" >/dev/null 2>&1
}

# --- OpenCode: ~/.config/opencode/opencode.json ---
# OpenCode deep-merges config.json, opencode.json and opencode.jsonc in that
# order, so writing opencode.json registers the server even when the synced
# host config uses opencode.jsonc instead.
oc_file="${HOME}/.config/opencode/opencode.json"
if seed_or_check "${oc_file}" '{}'; then
    if jq --arg bin "${BIN}" --argjson env "${env_json}" \
        '.mcp = (.mcp // {}) | .mcp.artex = {type: "local", command: [$bin], enabled: true, environment: $env}' \
        "${oc_file}" > "${oc_file}.tmp"; then
        mv "${oc_file}.tmp" "${oc_file}"
        log "Registered ARTEX MCP server in ${oc_file}"
    else
        rm -f "${oc_file}.tmp"
        warn "Could not update ${oc_file}; left untouched."
    fi
else
    warn "${oc_file} is not valid JSON (comments?); skipped OpenCode registration."
fi

# --- Pi: ~/.pi/agent/mcp.json ---
pi_file="${HOME}/.pi/agent/mcp.json"
if seed_or_check "${pi_file}" '{"mcpServers": {}}'; then
    if jq --arg bin "${BIN}" --argjson env "${env_json}" \
        '.mcpServers = (.mcpServers // {}) | .mcpServers.artex = {type: "stdio", command: $bin, args: [], env: $env}' \
        "${pi_file}" > "${pi_file}.tmp"; then
        mv "${pi_file}.tmp" "${pi_file}"
        log "Registered ARTEX MCP server in ${pi_file}"
    else
        rm -f "${pi_file}.tmp"
        warn "Could not update ${pi_file}; left untouched."
    fi
else
    warn "${pi_file} is not valid JSON; skipped Pi registration."
fi