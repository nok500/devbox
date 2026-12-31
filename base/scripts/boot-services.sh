#!/usr/bin/env bash
set -euo pipefail

# Idempotent container boot script invoked by devcontainer postStartCommand.
# Starts the Rex server with its embedded Tailscale (tsnet) node and,
# optionally, a rootless userspace tailscaled daemon.

log() {
    printf '[devbox-boot] %s\n' "$*"
}

warn() {
    printf '[devbox-boot] WARNING: %s\n' "$*" >&2
}

sanitize_hostname() {
    local raw="$1"
    local clean
    clean="$(printf '%s' "$raw" \
        | tr '[:upper:]' '[:lower:]' \
        | sed -E 's/[^a-z0-9-]+/-/g; s/^-+//; s/-+$//; s/-{2,}/-/g' \
        | cut -c1-63)"
    clean="${clean%-}"
    if [[ -z "$clean" ]]; then
        clean="devbox"
    fi
    printf '%s' "$clean"
}

# Capture sensitive auth keys into local variables and immediately unset them
# from the exported environment so neither Rex nor spawned agent shells inherit them.
REX_KEY="${REX_TS_AUTHKEY:-${TS_AUTHKEY:-}}"
TAILSCALED_KEY="${TAILSCALED_AUTHKEY:-}"
unset REX_TS_AUTHKEY TS_AUTHKEY TAILSCALED_AUTHKEY || true

# Ensure runtime, SSH, and state directories exist with strict permissions
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp/runtime-$(id -un)}"
mkdir -p \
    "$XDG_RUNTIME_DIR" \
    "$HOME/.ssh" \
    "$HOME/.local/state/rex" \
    "$HOME/.local/state/tailscale" \
    "$HOME/.local/state/devbox" \
    "$HOME/.pi/agent" \
    "$HOME/.config/opencode" \
    "$HOME/.local/share/opencode"
chmod 0700 \
    "$XDG_RUNTIME_DIR" \
    "$HOME/.ssh" \
    "$HOME/.local/state/rex" \
    "$HOME/.local/state/tailscale" \
    "$HOME/.local/state/devbox"

# Sync read-only host Pi & OpenCode configs into the container's local home
# so the agent inherits providers, logins, and MCPs without write access to host configs.
sync_agent_configs() {
    local stage_dir="/run/devbox-host-config"
    [[ -d "$stage_dir" ]] || return 0

    if [[ -d "${stage_dir}/pi" ]]; then
        log "Syncing Pi agent config from read-only host mount..."
        tar -C "${stage_dir}/pi" \
            --exclude='./sessions' \
            --exclude='./logs' \
            --exclude='./cache' \
            --exclude='*.log' \
            --exclude='*.jsonl' \
            -cf - . \
            | tar -C "$HOME/.pi/agent" --no-same-owner -xf -
        [[ -f "$HOME/.pi/agent/auth.json" ]] && chmod 0600 "$HOME/.pi/agent/auth.json"
    fi

    if [[ -d "${stage_dir}/opencode-config" ]]; then
        log "Syncing OpenCode config from read-only host mount..."
        tar -C "${stage_dir}/opencode-config" \
            --exclude='./.git' \
            --exclude='*.log' \
            -cf - . \
            | tar -C "$HOME/.config/opencode" --no-same-owner -xf -
    fi

    if [[ -d "${stage_dir}/opencode-data" ]]; then
        local synced_auth=false
        for auth_file in auth.json mcp-auth.json; do
            if [[ -f "${stage_dir}/opencode-data/${auth_file}" ]]; then
                install -m 0600 "${stage_dir}/opencode-data/${auth_file}" \
                    "$HOME/.local/share/opencode/${auth_file}"
                synced_auth=true
            fi
        done
        if [[ "$synced_auth" == "true" ]]; then
            log "Syncing OpenCode auth credentials from read-only host mount..."
        fi
    fi
}

# Persist explicitly whitelisted passthrough env vars (e.g. API keys / MCP tokens)
# into a 0600 file sourced by interactive shells, while never storing Tailscale keys.
persist_passthrough_env() {
    local names="${DEVBOX_PASSTHROUGH_ENV_NAMES:-}"
    local env_file="$HOME/.local/state/devbox/env.sh"
    [[ -n "$names" ]] || return 0

    (
        umask 077
        : > "$env_file"
        IFS=',' read -r -a var_list <<< "$names"
        for var in "${var_list[@]}"; do
            var="${var//[[:space:]]/}"
            [[ "$var" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || continue
            case "$var" in
                REX_TS_AUTHKEY|TS_AUTHKEY|TAILSCALED_AUTHKEY) continue ;;
            esac
            if [[ -n "${!var+x}" ]]; then
                printf 'export %s=%q\n' "$var" "${!var}" >> "$env_file"
            fi
        done
    )
}

# Run optional template boot hooks installed in /etc/devbox/boot.d/*.sh
run_boot_hooks() {
    local hooks_dir="/etc/devbox/boot.d"
    [[ -d "$hooks_dir" ]] || return 0
    local hook
    for hook in "$hooks_dir"/*.sh; do
        [[ -x "$hook" ]] || continue
        log "Running boot hook: $(basename "$hook")"
        "$hook" || warn "Boot hook '$(basename "$hook")' exited with status $?"
    done
}

sync_agent_configs
persist_passthrough_env
run_boot_hooks

# Record active workspace path (matches the project folder passed to `devbox up`)
# and cd into it before starting Rex so both Rex and interactive shells land there.
DEVBOX_WS=""
if [[ -n "${DEVBOX_WORKSPACE_FOLDER:-}" && -d "${DEVBOX_WORKSPACE_FOLDER}" ]]; then
    DEVBOX_WS="${DEVBOX_WORKSPACE_FOLDER}"
elif [[ -d "${PWD}" && "${PWD}" == /workspaces/* ]]; then
    DEVBOX_WS="${PWD}"
elif [[ -n "${DEVBOX_NAME:-}" && -d "/workspaces/${DEVBOX_NAME}" ]]; then
    DEVBOX_WS="/workspaces/${DEVBOX_NAME}"
fi

if [[ -n "${DEVBOX_WS}" ]]; then
    printf '%s\n' "${DEVBOX_WS}" > "$HOME/.local/state/devbox/workspace"
    ln -sfn "${DEVBOX_WS}" "$HOME/workspace"
    cd "${DEVBOX_WS}"
fi

# If host SSH agent was explicitly forwarded, export it before starting Rex
# so Rex terminal sessions inherit SSH_AUTH_SOCK automatically.
if [[ -S /tmp/ssh-agent.sock && -z "${SSH_AUTH_SOCK:-}" ]]; then
    export SSH_AUTH_SOCK=/tmp/ssh-agent.sock
fi

STATE_DIR="${REX_STATE_DIR:-$HOME/.local/state/rex}"

# Keep the node's HTTPS certificates in the volume `devbox up` mounts, so a
# recreated container reuses them instead of requesting new ones (Let's Encrypt
# issues only 5 per name per week). Rex's other state stays in the container.
link_cert_volume() {
    local volume="/var/lib/devbox/rex-certs"
    local certs="${STATE_DIR}/tsnet/node/certs"
    [[ -d "$volume" ]] || return 0
    if [[ -e "$certs" || -L "$certs" ]]; then
        return 0
    fi
    # Docker creates the volume's directory owned by root.
    if ! sudo -n chown -R "$(id -u):$(id -g)" "$volume" || ! chmod 0700 "$volume"; then
        warn "Cannot write to ${volume}; HTTPS certificates will not outlive this container."
        return 0
    fi
    (umask 077 && mkdir -p "${certs%/*}")
    ln -s "$volume" "$certs"
    log "Keeping HTTPS certificates in the devbox's certificate volume."
}
link_cert_volume

# Determine a readable Tailscale node hostname
if [[ -n "${REX_TAILSCALE_HOSTNAME:-}" ]]; then
    TS_HOSTNAME="$(sanitize_hostname "$REX_TAILSCALE_HOSTNAME")"
elif [[ -n "${DEVBOX_NAME:-}" ]]; then
    if [[ "${DEVBOX_NAME}" == devbox-* ]]; then
        TS_HOSTNAME="$(sanitize_hostname "$DEVBOX_NAME")"
    else
        TS_HOSTNAME="$(sanitize_hostname "devbox-${DEVBOX_NAME}")"
    fi
else
    TS_HOSTNAME="$(sanitize_hostname "devbox-$(hostname)")"
fi

# Start Rex server with embedded Tailscale (tsnet) if not already running.
# Note: --autostart=false prevents status check from spawning a non-Tailscale server.
if rex --autostart=false server status >/dev/null 2>&1; then
    log "Rex server is already running."
else
    rex_args=(
        server start
        --tailscale
        --tailscale-hostname "$TS_HOSTNAME"
        --state-dir "$STATE_DIR"
    )

    if [[ -n "${REX_TAILSCALE_CONTROL_URL:-}" ]]; then
        rex_args+=(--tailscale-control-url "$REX_TAILSCALE_CONTROL_URL")
    fi

    if [[ "${REX_TAILSCALE_ALLOW_TAILNET_MEMBERS:-false}" == "true" ]]; then
        rex_args+=(--tailscale-allow-tailnet-members)
    fi

    if [[ -n "${REX_TAILSCALE_TAGS:-}" ]]; then
        IFS=',' read -r -a raw_tags <<< "$REX_TAILSCALE_TAGS"
        for tag in "${raw_tags[@]}"; do
            tag="${tag//[[:space:]]/}"
            if [[ -n "$tag" ]]; then
                rex_args+=(--tailscale-advertise-tag "$tag")
            fi
        done
    fi

    tmp_key_file=""
    if [[ -n "${REX_TS_AUTHKEY_FILE:-}" && -r "${REX_TS_AUTHKEY_FILE}" ]]; then
        rex_args+=(--tailscale-auth-key-file "$REX_TS_AUTHKEY_FILE")
        log "Starting Rex server (hostname: ${TS_HOSTNAME}) using auth key file..."
    elif [[ -n "$REX_KEY" ]]; then
        tmp_key_file="$(umask 077 && mktemp "$XDG_RUNTIME_DIR/rex-ts-authkey.XXXXXX")"
        (umask 077 && printf '%s' "$REX_KEY" > "$tmp_key_file")
        rex_args+=(--tailscale-auth-key-file "$tmp_key_file")
        log "Starting Rex server (hostname: ${TS_HOSTNAME}) with automatic Tailscale enrollment..."
    else
        log "Starting Rex server (hostname: ${TS_HOSTNAME}) without auth key (interactive login required)..."
    fi

    # Scrub local copy of key once written to temp file
    REX_KEY=""

    if ! rex "${rex_args[@]}"; then
        if [[ -n "$tmp_key_file" && -f "$tmp_key_file" ]]; then
            : > "$tmp_key_file"
            rm -f "$tmp_key_file"
        fi
        warn "Failed to start Rex server."
        exit 1
    fi

    # Clean up temporary auth key file after Rex finishes reading / enrolling
    if [[ -n "$tmp_key_file" && -f "$tmp_key_file" ]]; then
        nohup bash -c '
            key_file="$1"
            jq_filter="$2"
            for _ in $(seq 1 45); do
                if rex --autostart=false server status --json 2>/dev/null \
                    | jq -e "$jq_filter" >/dev/null 2>&1; then
                    sleep 2
                    break
                fi
                sleep 1
            done
            if [ -f "$key_file" ]; then
                : > "$key_file"
                rm -f "$key_file"
            fi
        ' _ "$tmp_key_file" '.tailscale.state == "running" or ((.tailscale.dns_name // "") != "")' >/dev/null 2>&1 </dev/null &
    fi

    # Give tsnet a moment to initialize, then report status
    sleep 1
    if [[ -z "$tmp_key_file" && -z "${REX_TS_AUTHKEY_FILE:-}" ]]; then
        log "No Tailscale auth key was provided. Run 'rex-ts-status.sh' or 'rex server tailscale login' to authenticate."
    else
        log "Rex server started. Check 'rex-ts-status.sh' for the Tailscale address."
    fi
fi

# Optionally start userspace tailscaled for the standalone tailscale CLI
if [[ "${ENABLE_TAILSCALED:-false}" == "true" ]]; then
    if [[ -n "$TAILSCALED_KEY" ]]; then
        printf '%s' "$TAILSCALED_KEY" | /usr/local/bin/start-tailscaled.sh --authkey-stdin
    else
        /usr/local/bin/start-tailscaled.sh
    fi
fi
TAILSCALED_KEY=""
