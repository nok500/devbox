#!/usr/bin/env bash
set -euo pipefail

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp/runtime-$(id -un)}"

echo "=== Rex Server Status ==="
if ! rex --autostart=false server status; then
    echo "Rex server is not running. Start it with: /usr/local/bin/boot-services.sh"
    exit 1
fi

if command -v jq >/dev/null 2>&1; then
    status_json="$(rex --autostart=false server status --json 2>/dev/null || true)"
    if [[ -n "$status_json" ]]; then
        ts_hostname="$(jq -r '.tailscale.hostname // empty' <<< "$status_json")"
        ts_dns="$(jq -r '(.tailscale.dns_name // empty) | rtrimstr(".")' <<< "$status_json")"
        ts_url="$(jq -r '.tailscale.url // empty' <<< "$status_json")"
        if [[ -n "$ts_hostname" || -n "$ts_dns" || -n "$ts_url" ]]; then
            echo ""
            echo "=== Tailscale Access ==="
            [[ -n "$ts_hostname" ]] && echo "Tailscale Name: ${ts_hostname}${ts_dns:+ (${ts_dns})}"
            [[ -z "$ts_hostname" && -n "$ts_dns" ]] && echo "Tailscale Name: ${ts_dns}"
            if [[ -n "$ts_url" ]]; then
                echo "Tailscale URL:  ${ts_url}"
            elif [[ -n "$ts_dns" ]]; then
                echo "Tailscale URL:  https://${ts_dns}"
            fi
        fi
    fi
fi

echo ""
echo "=== Recent Rex Server Logs ==="
rex --autostart=false server logs -n 20 || true
