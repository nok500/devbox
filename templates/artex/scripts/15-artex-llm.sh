#!/usr/bin/env bash
set -euo pipefail

# Auto-apply the LLM env config as ARTEX's default profile.
#
# Runs between the platform boot (10-artex-platform.sh — local instance
# healthy, operator token on file) and the MCP registration
# (20-artex-mcp.sh). When an LLM was configured via ARTEX_LLM_* env vars
# (.env / .env.devbox, forwarded through remoteEnv / DEVBOX_PASSTHROUGH_ENV),
# this saves it as the "default" profile through the API so the console shows
# it and ARTEX_LLM_CONTEXT_WINDOW_K takes effect — the server env bootstrap
# cannot express that one (see docs/local-models.md in the ARTEX repo).
#
# Auto mode only applies when no profiles exist yet, so console edits are
# never clobbered by a reboot. Re-apply deliberately with:
#   artex llm apply --force
# Bare ANTHROPIC_API_KEY/OPENAI_API_KEY do not trigger this hook: the server
# env bootstrap already picks those up at start.
#
# Works against external instances too (ARTEX_URL + ARTEX_TOKEN passthrough).
# Never fatal: a failed apply only warns.

log() { printf '[devbox-artex] %s\n' "$*"; }
warn() { printf '[devbox-artex] WARNING: %s\n' "$*" >&2; }

# Trigger: at least one explicit ARTEX_LLM_* var (same list as the artex
# control script's llm_configured).
var=""
configured="false"
for var in ARTEX_LLM_PROVIDER ARTEX_LLM_MODEL ARTEX_LLM_BASE_URL ARTEX_LLM_PROXY \
           ARTEX_LLM_API_KEY ARTEX_LLM_CUSTOM_HEADERS ARTEX_LLM_STREAM \
           ARTEX_LLM_CONTEXT_WINDOW_K; do
    if [[ -n "${!var:-}" ]]; then configured="true"; break; fi
done
[[ "$configured" == "true" ]] || exit 0

if ! command -v artex >/dev/null 2>&1; then
    warn "artex not on PATH; skipping LLM profile apply."
    exit 0
fi

artex llm apply || warn "LLM profile apply failed; check with: artex llm status"
