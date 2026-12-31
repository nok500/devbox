#!/usr/bin/env bash
set -euo pipefail

# Auto-apply the LLM configuration as ARTEX profiles.
#
# Runs between the platform boot (10-artex-platform.sh — local instance
# healthy, operator token on file) and the MCP registration
# (20-artex-mcp.sh). Two flows, both saved through the API so the console
# shows them:
#
#   - ARTEX_LLM_* env vars (.env / .env.devbox / global config [env],
#     forwarded through remoteEnv / DEVBOX_PASSTHROUGH_ENV): saved as the
#     "default" profile, because the server env bootstrap cannot express
#     ARTEX_LLM_CONTEXT_WINDOW_K (see docs/local-models.md in the ARTEX
#     repo). Auto mode skips when that profile already exists, so console
#     edits are never clobbered by a reboot. Re-apply deliberately with:
#     artex llm apply --force
#   - ARTEX_LLM_PROFILES_JSON (the [[llm]] entries from the global devbox
#     config ~/.config/devbox/config.toml): every entry is reconciled by
#     name — the config is a declaration, so console edits to declared
#     profiles are overwritten on the next boot. The entry flagged
#     default = true is activated.
#
# Bare ANTHROPIC_API_KEY/OPENAI_API_KEY do not trigger this hook: the server
# env bootstrap already picks those up at start.
#
# Works against external instances too (ARTEX_URL + ARTEX_TOKEN passthrough).
# Never fatal: a failed apply only warns.

log() { printf '[devbox-artex] %s\n' "$*"; }
warn() { printf '[devbox-artex] WARNING: %s\n' "$*" >&2; }

# Trigger: at least one explicit ARTEX_LLM_* var (same list as the artex
# control script's llm_configured) or named profiles from the global config.
var=""
configured="false"
for var in ARTEX_LLM_PROVIDER ARTEX_LLM_MODEL ARTEX_LLM_BASE_URL ARTEX_LLM_PROXY \
           ARTEX_LLM_API_KEY ARTEX_LLM_CUSTOM_HEADERS ARTEX_LLM_STREAM \
           ARTEX_LLM_CONTEXT_WINDOW_K ARTEX_LLM_PROFILES_JSON; do
    if [[ -n "${!var:-}" ]]; then configured="true"; break; fi
done
[[ "$configured" == "true" ]] || exit 0

if ! command -v artex >/dev/null 2>&1; then
    warn "artex not on PATH; skipping LLM profile apply."
    exit 0
fi

artex llm apply || warn "LLM profile apply failed; check with: artex llm status"
