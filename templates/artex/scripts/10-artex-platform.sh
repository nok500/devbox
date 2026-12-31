#!/usr/bin/env bash
set -euo pipefail

# Start the ARTEX platform (PostgreSQL + artex server) inside this devbox.
#
# When ARTEX_URL is forwarded from the host, the devbox is pointed at an
# external ARTEX instance and no local platform is started. Forward it via
# .env / .env.devbox:
#
#   DEVBOX_PASSTHROUGH_ENV="ARTEX_URL ARTEX_TOKEN"
#
# Otherwise `artex start` boots the local instance. It is idempotent: an
# already-healthy server is left alone, so recreating/restarting the devbox
# never disturbs a running platform. The server runs in ARTEX's documented
# development modes (ARTEX_SANDBOX=off, ARTEX_ALLOW_UNISOLATED=1) — see the
# artex control script for details.

log() { printf '[devbox-artex] %s\n' "$*"; }
warn() { printf '[devbox-artex] WARNING: %s\n' "$*" >&2; }

if [[ -n "${ARTEX_URL:-}" ]]; then
    log "ARTEX_URL=${ARTEX_URL} — using the external ARTEX instance; not starting a local platform."
    exit 0
fi

if ! command -v artex >/dev/null 2>&1; then
    warn "artex control script not found on PATH; skipping platform start."
    exit 0
fi

log "starting the local ARTEX platform..."
if ! artex start; then
    warn "artex start failed; inspect with: artex logs"
fi