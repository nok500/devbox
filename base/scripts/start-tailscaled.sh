#!/usr/bin/env bash
set -euo pipefail

export PATH="${PATH}:/usr/sbin:/sbin"

# Starts a rootless, userspace-networking tailscaled daemon inside the container.
# No --privileged, CAP_NET_ADMIN, or /dev/net/tun device is required.
# Outbound tailnet connections from tools that support proxies can use:
#   ALL_PROXY=socks5://127.0.0.1:1055  or  HTTP_PROXY=http://127.0.0.1:1055

log() {
    printf '[tailscaled] %s\n' "$*"
}

AUTHKEY=""
if [[ "${1:-}" == "--authkey-stdin" ]]; then
    IFS= read -r AUTHKEY || true
elif [[ -n "${TAILSCALED_AUTHKEY:-}" ]]; then
    AUTHKEY="${TAILSCALED_AUTHKEY}"
fi
unset TAILSCALED_AUTHKEY || true

STATE_DIR="${TAILSCALED_STATE_DIR:-$HOME/.local/state/tailscale}"
SOCKET_PATH="/var/run/tailscale/tailscaled.sock"
LOG_FILE="${STATE_DIR}/tailscaled.log"
PROXY_ADDR="${TAILSCALED_PROXY_ADDR:-127.0.0.1:1055}"

mkdir -p "$STATE_DIR"
chmod 0700 "$STATE_DIR"

# Make /var/run/tailscale writable by the current user so plain `tailscale` CLI
# works without passing --socket every time.
if [[ ! -d /var/run/tailscale || ! -w /var/run/tailscale ]]; then
    sudo install -d -m 0755 -o "$(id -un)" -g "$(id -gn)" /var/run/tailscale
fi

if tailscale status >/dev/null 2>&1; then
    log "tailscaled is already running."
else
    if ! pgrep -u "$(id -u)" -x tailscaled >/dev/null 2>&1; then
        log "Starting userspace tailscaled (SOCKS5/HTTP proxy on ${PROXY_ADDR})..."
        nohup tailscaled \
            --tun=userspace-networking \
            --socket="$SOCKET_PATH" \
            --statedir="$STATE_DIR" \
            --socks5-server="$PROXY_ADDR" \
            --outbound-http-proxy-listen="$PROXY_ADDR" \
            >>"$LOG_FILE" 2>&1 </dev/null &

        for _ in $(seq 1 30); do
            [[ -S "$SOCKET_PATH" ]] && break
            sleep 0.2
        done
    fi

    if [[ -n "$AUTHKEY" ]]; then
        ts_hostname="${TAILSCALED_HOSTNAME:-${REX_TAILSCALE_HOSTNAME:-devbox-$(hostname)}-cli}"
        ts_hostname="$(printf '%s' "$ts_hostname" | tr '[:upper:]' '[:lower:]' | sed -E 's/[^a-z0-9-]+/-/g; s/^-+//; s/-+$//' | cut -c1-63)"
        up_args=(--hostname="$ts_hostname")
        if [[ -n "${REX_TAILSCALE_CONTROL_URL:-}" ]]; then
            up_args+=(--login-server="$REX_TAILSCALE_CONTROL_URL")
        fi
        if [[ -n "${REX_TAILSCALE_TAGS:-}" ]]; then
            up_args+=(--advertise-tags="$REX_TAILSCALE_TAGS")
        fi
        log "Enrolling tailscaled as ${ts_hostname}..."
        tmp_ts_key="$(umask 077 && mktemp "${STATE_DIR}/ts-authkey.XXXXXX")"
        (umask 077 && printf '%s' "$AUTHKEY" > "$tmp_ts_key")
        AUTHKEY=""
        tailscale up "${up_args[@]}" --auth-key="file:${tmp_ts_key}" || true
        : > "$tmp_ts_key"
        rm -f "$tmp_ts_key"
    else
        log "tailscaled started. Run 'tailscale up' to authenticate the CLI daemon."
    fi
fi

AUTHKEY=""
