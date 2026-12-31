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
test -x /etc/devbox/boot.d/15-artex-llm.sh || fail "LLM boot hook missing"
test -x /etc/devbox/boot.d/20-artex-mcp.sh || fail "MCP boot hook missing"

# --- LLM env config (stands in for a local model endpoint) --------------------
# The Docker bridge gateway acts as the model endpoint host: nothing is ever
# dialed by the assertions below (saving a profile only needs the private-endpoint
# guard to accept the route), and host.docker.internal does not resolve under a
# bare `docker run` like CI uses — the default-route gateway IP does.
GW_IP="$(ip route | awk '/default/ {print $3; exit}')"
[[ -n "$GW_IP" ]] || fail "could not determine the default-route gateway IP"
export ARTEX_LLM_PROVIDER=ollama
export ARTEX_LLM_MODEL=llama3.2
export ARTEX_LLM_BASE_URL="http://${GW_IP}:11434/v1"
export ARTEX_LLM_CONTEXT_WINDOW_K=8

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

# --- LLM env bootstrap + profile auto-apply ------------------------------------
# The server reads ARTEX_LLM_* at startup (agent.FromEnv); the boot hook then
# saves the same config as the "default" profile (needed for context_window_k,
# which the env bootstrap cannot express).
llm_env_log=""
for _ in $(seq 1 20); do
    llm_env_log="$(grep -F '[engine] LLM configured from env' "${HOME}/.local/state/artex/artex.log" 2>/dev/null | tail -n1 || true)"
    [[ -n "${llm_env_log}" ]] && break
    sleep 0.5
done
grep -q "ollama / llama3.2" <<<"${llm_env_log}" || fail "env LLM bootstrap not logged (got: ${llm_env_log:-<nothing>})"

# cmd_start must derive the private-endpoint allowlist from ARTEX_LLM_BASE_URL
# into the server process env — the profile save below only succeeds with it.
srv_pid="$(cat "${HOME}/.local/state/artex/artex.pid")"
srv_environ="$(tr '\0' '\n' < "/proc/${srv_pid}/environ" 2>/dev/null || true)"
grep -q "ARTEX_LLM_PRIVATE_ENDPOINTS=${GW_IP}:11434" <<<"${srv_environ}" \
    || fail "private-endpoint allowlist not derived into the server env"

hook_out="$(/etc/devbox/boot.d/15-artex-llm.sh)"
grep -q "LLM profile applied" <<<"${hook_out}" || fail "LLM hook did not apply the env config (got: ${hook_out})"

profiles_json="$(curl -sf -H "Authorization: Bearer ${op_jwt}" http://127.0.0.1:8787/api/llm/profiles)"
jq -e --arg base "${ARTEX_LLM_BASE_URL}" '
    (.profiles | length) == 1
    and .profiles[0].name == "default"
    and .profiles[0].format == "ollama"
    and .profiles[0].model == "llama3.2"
    and .profiles[0].base_url == $base
    and .profiles[0].context_window_k == 8
' <<<"${profiles_json}" >/dev/null || fail "saved LLM profile wrong: ${profiles_json}"

# auto mode never clobbers: a second run skips and keeps exactly one profile
hook_out2="$(/etc/devbox/boot.d/15-artex-llm.sh)"
grep -q "already saved" <<<"${hook_out2}" || fail "LLM hook re-run did not skip (got: ${hook_out2})"
curl -sf -H "Authorization: Bearer ${op_jwt}" http://127.0.0.1:8787/api/llm/profiles \
    | jq -e '(.profiles | length) == 1' >/dev/null || fail "LLM hook re-run duplicated the profile"

# --force re-applies over the existing profile (still one, same settings)
artex llm apply --force >/dev/null
curl -sf -H "Authorization: Bearer ${op_jwt}" http://127.0.0.1:8787/api/llm/profiles \
    | jq -e '(.profiles | length) == 1 and .profiles[0].context_window_k == 8' >/dev/null \
    || fail "llm apply --force did not re-apply cleanly"

llm_status="$(artex llm status)"
grep -q "ollama / llama3.2" <<<"${llm_status}" || fail "llm status missing the engine line"
grep -q "llama3.2" <<<"${llm_status}" || fail "llm status missing the saved profile"

# the hook stays silent without explicit ARTEX_LLM_* config — bare cloud keys
# are handled by the server env bootstrap alone
hook_silent="$(env -u ARTEX_LLM_PROVIDER -u ARTEX_LLM_MODEL -u ARTEX_LLM_BASE_URL \
    -u ARTEX_LLM_PROXY -u ARTEX_LLM_API_KEY -u ARTEX_LLM_CUSTOM_HEADERS \
    -u ARTEX_LLM_STREAM -u ARTEX_LLM_CONTEXT_WINDOW_K -u ARTEX_LLM_PROFILES_JSON \
    /etc/devbox/boot.d/15-artex-llm.sh)"
[[ -z "${hook_silent}" ]] || fail "LLM hook was not silent without config (got: ${hook_silent})"
hook_keys="$(env -u ARTEX_LLM_PROVIDER -u ARTEX_LLM_MODEL -u ARTEX_LLM_BASE_URL \
    -u ARTEX_LLM_PROXY -u ARTEX_LLM_API_KEY -u ARTEX_LLM_CUSTOM_HEADERS \
    -u ARTEX_LLM_STREAM -u ARTEX_LLM_CONTEXT_WINDOW_K -u ARTEX_LLM_PROFILES_JSON \
    OPENAI_API_KEY=sk-smoke /etc/devbox/boot.d/15-artex-llm.sh)"
[[ -z "${hook_keys}" ]] || fail "LLM hook triggered on a bare API key (got: ${hook_keys})"

# llm test dials the endpoint for real; the fake gateway has no model server,
# so it must fail cleanly instead of passing or crashing the script
if artex llm test >/dev/null 2>&1; then
    fail "llm test unexpectedly passed against a dead endpoint"
fi

# --- named LLM profiles (ARTEX_LLM_PROFILES_JSON) ------------------------------
# bin/devbox serializes the [[llm]] entries of the global config
# (~/.config/devbox/config.toml) into this var; the template's remoteEnv
# forwards it into the devbox. Two stand-in LAN model servers on the gateway
# IP (nothing is dialed — saving a profile only needs the private-endpoint
# guard to accept the route).
export ARTEX_LLM_PROFILES_JSON="$(jq -cn \
    --arg a "http://${GW_IP}:11434/v1" --arg b "http://${GW_IP}:11435/v1" \
    '[{name: "basalt-a", provider: "openai", model: "basalt-8b", base_url: $a, context_window_k: 8},
      {name: "basalt-b", provider: "ollama", model: "basalt-70b", base_url: $b, context_window_k: 16, default: true, streaming: false}]')"

# cmd_start derives the allowlist from the flat base_url AND every profile
# base_url — restart so the server env picks up both endpoints.
artex stop >/dev/null
artex start >/dev/null
curl -sf http://127.0.0.1:8787/api/health >/dev/null || fail "health not ok after the profiles restart"
srv_pid="$(cat "${HOME}/.local/state/artex/artex.pid")"
srv_environ="$(tr '\0' '\n' < "/proc/${srv_pid}/environ" 2>/dev/null || true)"
grep -q "ARTEX_LLM_PRIVATE_ENDPOINTS=.*${GW_IP}:11434" <<<"${srv_environ}" \
    || fail "allowlist missing the flat endpoint after restart"
grep -q "ARTEX_LLM_PRIVATE_ENDPOINTS=.*${GW_IP}:11435" <<<"${srv_environ}" \
    || fail "allowlist missing the profile endpoint after restart"
# the operator JWT rotates on every start — re-read it before any API call
op_jwt="$(cat "${HOME}/.local/state/artex/operator-token")"

hook_out="$(/etc/devbox/boot.d/15-artex-llm.sh)"
grep -q 'profile "default" already saved' <<<"${hook_out}" \
    || fail "flat flow did not skip alongside named profiles (got: ${hook_out})"
grep -q 'LLM profile "basalt-a" created' <<<"${hook_out}" || fail "basalt-a not created (got: ${hook_out})"
grep -q 'LLM profile "basalt-b" created' <<<"${hook_out}" || fail "basalt-b not created (got: ${hook_out})"
grep -q 'activated profile id' <<<"${hook_out}" || fail "default-flagged profile not activated (got: ${hook_out})"

profiles_json="$(curl -sf -H "Authorization: Bearer ${op_jwt}" http://127.0.0.1:8787/api/llm/profiles)"
jq -e '
    (.profiles | length) == 3
    and ((.profiles | map(.name) | sort) == ["basalt-a", "basalt-b", "default"])
    and ([.profiles[] | select(.name == "basalt-a")]
         | length == 1 and .[0].format == "openai" and .[0].model == "basalt-8b"
         and .[0].context_window_k == 8 and .[0].streaming == true and .[0].is_default == false)
    and ([.profiles[] | select(.name == "basalt-b")]
         | length == 1 and .[0].format == "ollama" and .[0].model == "basalt-70b"
         and .[0].context_window_k == 16 and .[0].streaming == false and .[0].is_default == true)
' <<<"${profiles_json}" >/dev/null || fail "named profiles wrong: ${profiles_json}"

# config-as-declaration: a second run updates in place — no duplicates
hook_out2="$(/etc/devbox/boot.d/15-artex-llm.sh)"
grep -q 'LLM profile "basalt-a" updated' <<<"${hook_out2}" || fail "basalt-a re-run did not update (got: ${hook_out2})"
grep -q 'LLM profile "basalt-b" updated' <<<"${hook_out2}" || fail "basalt-b re-run did not update (got: ${hook_out2})"
curl -sf -H "Authorization: Bearer ${op_jwt}" http://127.0.0.1:8787/api/llm/profiles \
    | jq -e '(.profiles | length) == 3' >/dev/null || fail "hook re-run duplicated the named profiles"

# config edits propagate on the next apply
ARTEX_LLM_PROFILES_JSON="$(jq -c 'map(if .name == "basalt-a" then .model = "basalt-8b-edited" else . end)' <<<"${ARTEX_LLM_PROFILES_JSON}")"
artex llm apply >/dev/null
profiles_json="$(curl -sf -H "Authorization: Bearer ${op_jwt}" http://127.0.0.1:8787/api/llm/profiles)"
jq -e '([.profiles[] | select(.name == "basalt-a")][0].model) == "basalt-8b-edited"' <<<"${profiles_json}" >/dev/null \
    || fail "config edit did not propagate: ${profiles_json}"
ARTEX_LLM_PROFILES_JSON="$(jq -c 'map(if .name == "basalt-a" then .model = "basalt-8b" else . end)' <<<"${ARTEX_LLM_PROFILES_JSON}")"

# malformed entries are skipped with a warning; the rest still reconcile
ARTEX_LLM_PROFILES_JSON="$(jq -c '. + [{name: "bogus", provider: "gpt4-turbo", model: "m"}]' <<<"${ARTEX_LLM_PROFILES_JSON}")"
hook_warn="$(/etc/devbox/boot.d/15-artex-llm.sh 2>&1 >/dev/null)"
grep -q "unknown provider 'gpt4-turbo'" <<<"${hook_warn}" \
    || fail "unknown provider entry did not warn (got: ${hook_warn})"
curl -sf -H "Authorization: Bearer ${op_jwt}" http://127.0.0.1:8787/api/llm/profiles \
    | jq -e '(.profiles | length) == 3 and ([.profiles[].name] | index("bogus") == null)' >/dev/null \
    || fail "unknown-provider entry was saved anyway"
ARTEX_LLM_PROFILES_JSON="$(jq -c 'map(select(.name != "bogus"))' <<<"${ARTEX_LLM_PROFILES_JSON}")"

llm_status="$(artex llm status)"
grep -q "declared profiles" <<<"${llm_status}" || fail "llm status missing the declared-profiles section"
grep -q "basalt-b" <<<"${llm_status}" || fail "llm status missing basalt-b"
grep -q "(default)" <<<"${llm_status}" || fail "llm status missing the default flag"

# llm test with a name argument: resolves the named profile, then dials the
# dead endpoint — must fail cleanly (not pass, not crash the script)
if artex llm test basalt-a >/dev/null 2>&1; then
    fail "llm test basalt-a unexpectedly passed against a dead endpoint"
fi
# unknown name: clean error without dialing anything
test_err="$(artex llm test no-such-profile 2>&1 >/dev/null)" || true
grep -q 'no saved LLM profile named "no-such-profile"' <<<"${test_err}" \
    || fail "llm test with an unknown name did not report cleanly (got: ${test_err})"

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