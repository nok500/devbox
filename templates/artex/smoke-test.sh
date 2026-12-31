#!/usr/bin/env bash
set -euo pipefail

fail() { echo "SMOKE FAIL: $*" >&2; exit 1; }

# --- required binaries and install layout -----------------------------------
for bin in artex artex-mcp-server artex-android-surface adb psql pg_ctlcluster \
           gdb objdump readelf strings file strace patchelf xxd; do
    command -v "$bin" >/dev/null || fail "missing binary: $bin"
done

test -x "${HOME}/.local/share/artex/artex" || fail "artex server binary missing from ~/.local/share/artex"
test -d "${HOME}/.local/share/artex/skills" || fail "artex skills missing from ~/.local/share/artex"
test -x /etc/devbox/boot.d/10-artex-platform.sh || fail "platform boot hook missing"
test -x /etc/devbox/boot.d/20-artex-mcp.sh || fail "MCP boot hook missing"

# --- full platform boot through the control script --------------------------
# (capture command output before grep: `grep -q` exits early and pipefail
#  would turn the writer's SIGPIPE into a failure)
artex start
health_json="$(curl -sf http://127.0.0.1:8787/api/health)"
grep -q '"ok":true' <<<"${health_json}" || fail "health endpoint not ok"
curl -sf -o /dev/null http://127.0.0.1:8787/ || fail "web console not served (embedui build?)"
token_out="$(artex token)"
grep -Eq '^[0-9a-f]{32}$' <<<"${token_out}" || fail "setup token not recorded"
status_out="$(artex status)"
grep -q "healthy" <<<"${status_out}" || fail "artex status does not report healthy"
url_out="$(artex url)"
grep -q "http://127.0.0.1:8787" <<<"${url_out}" || fail "artex url output wrong"

# --- auto-setup: admin account + operator JWT ---------------------------------
auth_status="$(curl -sf http://127.0.0.1:8787/api/auth/status)"
grep -q '"initialized":true' <<<"${auth_status}" || fail "instance was not auto-initialized"
test -s "${HOME}/.local/state/artex/admin-password" || fail "admin password not recorded"
op_jwt="$(cat "${HOME}/.local/state/artex/operator-token" 2>/dev/null || true)"
grep -Eq '^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$' <<<"${op_jwt}" || fail "operator token missing or not a JWT"
creds_out="$(artex credentials)"
grep -q "ARTEX" <<<"${creds_out}" || fail "credentials output missing the admin username"

# --- live MCP bridge against the running platform ---------------------------
mcp_out="$(printf '%s\n%s\n' \
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"devbox-smoke","version":"0"}}}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"artex_health","arguments":{}}}' \
    | ARTEX_URL=http://127.0.0.1:8787 artex-mcp-server)"
grep -q '"serverInfo"' <<<"${mcp_out}" || fail "MCP initialize handshake failed"
# the tool result is JSON-escaped inside content[0].text; unescape before matching
tool_text="$(jq -r 'select(.id == 2) | .result.content[0].text' <<<"${mcp_out}")"
grep -q '"ok":true' <<<"${tool_text}" || fail "MCP artex_health tool call failed (got: ${tool_text})"

# --- authenticated MCP call with the recorded operator JWT --------------------
mcp_auth_out="$(printf '%s\n%s\n' \
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"devbox-smoke","version":"0"}}}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"artex_list_companies","arguments":{}}}' \
    | ARTEX_URL=http://127.0.0.1:8787 ARTEX_TOKEN="${op_jwt}" artex-mcp-server)"
jq -e 'select(.id == 2) | .result' <<<"${mcp_auth_out}" >/dev/null \
    || fail "authenticated MCP call failed (401?): ${mcp_auth_out}"

# --- platform hook skips for an external instance ---------------------------
ext_out="$(ARTEX_URL=http://external.test:8787 /etc/devbox/boot.d/10-artex-platform.sh)"
grep -q "external ARTEX instance" <<<"${ext_out}" || fail "platform hook did not skip for ARTEX_URL"

# --- MCP hook registration (explicit URL + token) ---------------------------
ARTEX_URL=http://artex.test:8787 ARTEX_TOKEN=smoke-token /etc/devbox/boot.d/20-artex-mcp.sh >/dev/null
jq -e '.mcp.artex == {type: "local", command: ["artex-mcp-server"], enabled: true, environment: {ARTEX_URL: "http://artex.test:8787", ARTEX_TOKEN: "smoke-token"}}' \
    "${HOME}/.config/opencode/opencode.json" >/dev/null || fail "OpenCode registration missing or wrong"
jq -e '.mcpServers.artex == {type: "stdio", command: "artex-mcp-server", args: [], env: {ARTEX_URL: "http://artex.test:8787", ARTEX_TOKEN: "smoke-token"}}' \
    "${HOME}/.pi/agent/mcp.json" >/dev/null || fail "Pi registration missing or wrong"

# --- MCP hook falls back to the local platform's URL + operator token ---------
env -u ARTEX_URL -u ARTEX_TOKEN /etc/devbox/boot.d/20-artex-mcp.sh >/dev/null
jq -e '.mcp.artex.environment.ARTEX_URL == "http://127.0.0.1:8787"' \
    "${HOME}/.config/opencode/opencode.json" >/dev/null || fail "MCP hook did not use the local platform URL"
jq -e --arg tok "${op_jwt}" '.mcp.artex.environment.ARTEX_TOKEN == $tok' \
    "${HOME}/.config/opencode/opencode.json" >/dev/null || fail "MCP hook did not use the operator token file"

# --- MCP hook is idempotent --------------------------------------------------
ARTEX_URL=http://artex.test:8787 /etc/devbox/boot.d/20-artex-mcp.sh >/dev/null
jq -e '.mcp.artex.command == ["artex-mcp-server"]' "${HOME}/.config/opencode/opencode.json" >/dev/null \
    || fail "re-registration corrupted the OpenCode config"
jq -e '.mcpServers.artex.command == "artex-mcp-server"' "${HOME}/.pi/agent/mcp.json" >/dev/null \
    || fail "re-registration corrupted the Pi config"

# --- stop, stale pid handling, clean restart --------------------------------
artex stop
! curl -sf -m 2 http://127.0.0.1:8787/api/health >/dev/null || fail "health still up after stop"
echo 999999 > "${HOME}/.local/state/artex/artex.pid"
stale_status="$(artex status)"
grep -q "stopped" <<<"${stale_status}" || fail "status with a stale pid did not report stopped"
artex start >/dev/null
restart_health="$(curl -sf http://127.0.0.1:8787/api/health)"
grep -q '"ok":true' <<<"${restart_health}" || fail "start after a stale pid failed"
artex stop

echo "ARTEX template smoke test passed."