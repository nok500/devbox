# devbox: isolated agent containers > tailscale > rex-server clients

A reusable [Development Containers (`containers.dev`)](https://containers.dev/) setup for running local coding agent sessions safely isolated from your host OS.

Every container boots with:

- **OpenSSH client** (`ssh`, optional opt-in host `ssh-agent` forwarding)
- **`curl`**, `git`, `ripgrep`, `fd`, `jq`, and standard build essentials
- **Rex server auto-started on boot over Tailscale** via Rex's embedded `tsnet` node (zero root privileges, no `/dev/net/tun`, no `CAP_NET_ADMIN`)
- **Tailscale CLI + `tailscaled`** installed and runnable in rootless userspace-networking mode
- **`mise`** polyglot toolchain manager preloaded with Node.js (LTS) and Python 3.12 (install Go, Rust, or any other runtime on demand via `mise use`)
- **Coding agents pre-installed**: **`pi`** (`pi.dev`) and **`opencode`** (`opencode.ai`) ready out of the box, automatically inheriting your host's providers, OAuth logins, and MCP servers via read-only config sync on boot

---

## Repository Layout

```text
.
├── .env.example                                   # Tailscale & image configuration template
├── .github/
│   └── workflows/
│       └── build-images.yml                       # CI workflow building & publishing base + all templates
├── LICENSE                                        # MIT License
├── base/
│   ├── Dockerfile                                 # Reusable Debian Bookworm base image (devbox-base)
│   └── scripts/
│       ├── boot-services.sh                       # postStartCommand: syncs configs, runs boot.d hooks, starts Rex
│       ├── start-tailscaled.sh                    # Optional rootless userspace tailscaled helper
│       └── rex-ts-status.sh                       # Inspect Rex + Tailscale URL/login status
├── templates/
│   ├── artex/
│   │   ├── Dockerfile                             # Base + ARTEX pentest platform (server, MCP bridge, PostgreSQL) & Linux RE tools (devbox-artex)
│   │   ├── scripts/
│   │   │   ├── 10-artex-platform.sh               # Boot hook: start the local ARTEX platform (skipped when ARTEX_URL is set)
│   │   │   ├── 15-artex-llm.sh                    # Boot hook: auto-apply ARTEX_LLM_* env config as the default profile
│   │   │   ├── 20-artex-mcp.sh                    # Boot hook registering artex-mcp-server into OpenCode & Pi
│   │   │   └── artex                              # artex control script (start/stop/status/logs/token/url/llm)
│   │   ├── smoke-test.sh                          # CI verification test for devbox-artex
│   │   └── .devcontainer/
│   │       └── devcontainer.json                  # Standard containers.dev config (devbox-artex)
│   ├── default/
│   │   └── .devcontainer/
│   │       └── devcontainer.json                  # Standard containers.dev config (devbox-base)
│   └── rea/
│       ├── Dockerfile                             # Base + REA (morluto/rea) & Linux RE tools (devbox-rea)
│       ├── scripts/
│       │   └── 10-rea-setup.sh                    # Boot hook registering REA into OpenCode & Pi
│       ├── smoke-test.sh                          # CI verification test for devbox-rea
│       └── .devcontainer/
│           └── devcontainer.json                  # Standard containers.dev config (devbox-rea)
├── tui/
│   ├── Cargo.toml                                 # devbox-tui crate (ratatui three-pane workspace TUI)
│   └── src/
│       ├── main.rs                                # Entry point: panic-safe terminal setup
│       ├── app.rs                                 # App state, pane model, keybindings, up streaming, suspend-exec, background tasks
│       ├── browser.rs                             # Ranger-style Miller-column directory browser for selecting a workspace path
│       ├── docker.rs                              # docker CLI data layer (labels, ps, images, start/stop, prune)
│       ├── images.rs                              # Image list for the images pane + up picker (default, templates, local)
│       ├── workspace.rs                           # Workspace list: source merge + fuzzy filter
│       ├── prune.rs                               # Prune flow: collect, plan, execute (mirrors bash devbox prune)
│       └── ui.rs                                  # ratatui rendering (three panes, Miller browser, up console, popups, prune views, footer)
└── bin/
    └── devbox                                     # CLI launcher wrapping @devcontainers/cli
```

---

## One-Time Setup

### 1. Install `@devcontainers/cli` (recommended)

`devbox` can fall back to `npx @devcontainers/cli`, but installing it makes container startup instant (no `sudo` required):

```bash
# Via mise (recommended):
mise use -g npm:@devcontainers/cli

# Or via npm into ~/.local:
npm install -g --prefix ~/.local @devcontainers/cli
```

### 2. Clone the repo and add `devbox` to your `PATH`

```bash
git clone https://github.com/nok500/devbox.git
cd devbox
mkdir -p ~/.local/bin
ln -sf "$(pwd)/bin/devbox" ~/.local/bin/devbox
```

### 3. Configure Tailscale Auth Key

In the [Tailscale Admin Console](https://login.tailscale.com/admin/settings/keys):

1. Ensure **MagicDNS** and **HTTPS Certificates** are enabled under **DNS** (Rex's Tailscale listener uses Tailscale TLS certs).
2. Generate an **Auth Key** with:
   - **Reusable**: enabled (so you can spin up multiple dev containers with one key)
   - **Ephemeral**: enabled (recommended — nodes automatically disappear from your tailnet when containers stop)
   - **Tags** (optional, e.g. `tag:devbox`): restrict what dev containers can reach via Tailscale ACLs
3. Copy `.env.example` to `.env` in the repo root and add your key:

```bash
cp .env.example .env
# Edit .env and set REX_TS_AUTHKEY (and REX_TAILSCALE_TAGS if using a tagged key)
```

> **Note:** If you leave `REX_TS_AUTHKEY` blank, Rex still starts with `--tailscale` and prints an interactive sign-in URL (`devbox status` or `rex server tailscale login`).

### 4. Verify Setup (No Local Build Needed!)

```bash
devbox doctor
```

By default, `devbox up` automatically pulls the prebuilt `ghcr.io/nok500/devbox-base:latest` image published by GitHub Actions (no local build needed).

If you want to build a custom local image instead (or build a minimal image without pre-installed `mise` toolchains):

```bash
# Build default local image (devbox-base:latest):
devbox build

# Minimal (just ssh, curl, git, rex, tailscale, mise binary):
devbox build --tools ""

# Custom set (e.g. include Go and Rust):
devbox build --tools "node@lts python@3.12 go@latest rust@stable"
```

---

## Daily Usage

Running bare `devbox` in a terminal opens the interactive three-pane TUI
(see "Interactive TUI" below); the subcommands here are its CLI equivalents.

### Spin up a dev container for any project

No `.devcontainer/` folder is required in the target repo — `devbox up` lets you pick from the available images in `DEVBOX_REGISTRY` (defaulting to `devbox-base:latest`), names the container `devbox-<project-name>` on the base image or `devbox-<image>-<project-name>` on any other image (e.g. `devbox-artex-my-project`), and prints the Tailscale name and URL once the container is ready:

```bash
devbox up ~/path/to/my-project
```

Common options:

```bash
# Skip the image picker and use a specific image directly (e.g. devbox-rea:latest)
devbox up ~/path/to/my-project --image=devbox-rea:latest

# Skip the image picker and immediately use the default image (devbox-base:latest)
devbox up ~/path/to/my-project -y

# Refresh the latest image from GHCR before starting
devbox up ~/path/to/my-project --pull

# Custom container & Tailscale name -> devbox-agent-1 (defaults to
# devbox-<project-name>, or devbox-<image>-<project-name> on non-base images)
devbox up ~/path/to/my-project --name agent-1

# Opt-in host SSH agent forwarding (disabled by default for safety)
devbox up ~/path/to/my-project --ssh-agent

# Also boot rootless userspace tailscaled for the standalone `tailscale` CLI
devbox up ~/path/to/my-project --tailscaled

# Opt out of syncing host Pi & OpenCode configs (synced read-only by default)
devbox up ~/path/to/my-project --no-sync-agent-configs

# Recreate the container cleanly
devbox up ~/path/to/my-project --rebuild
```

### Connect via Rex over Tailscale

`devbox up` automatically waits for Tailscale enrollment and prints the Tailscale name and HTTPS URL directly in the CLI. You can also inspect it any time with:

```bash
devbox status ~/path/to/my-project
```

Then connect from your host (or Rex mobile/desktop app) over Tailscale:

```bash
rex -S https://devbox-my-project.<your-tailnet>.ts.net ls
rex -S https://devbox-my-project.<your-tailnet>.ts.net new
```

Inside the container, every fresh Rex session/pane automatically lands in `/workspaces/<project>` (with `~/workspace` symlinked there too), and `pi` / `opencode` are ready right away (already preconfigured from your host configs):

```bash
pi
opencode
```

---

## Inheriting Host Pi & OpenCode Configs (Read-Only Sync)

By default (`SYNC_AGENT_CONFIGS=true`), `devbox up` mounts your existing host agent config directories **read-only** into `/run/devbox-host-config/` and [boot-services.sh](base/scripts/boot-services.sh) copies them into the container on boot:

| Host directory (mounted `:ro`) | Copied into container | Notes |
| --- | --- | --- |
| `~/.pi/agent` (`PI_AGENT_DIR`) | `~/.pi/agent` | Copies `models.json`, `mcp.json`, `settings.json`, `auth.json`, extensions, skills; excludes `sessions/`, `logs/`, `cache/` |
| `~/.config/opencode` (`OPENCODE_CONFIG_DIR`) | `~/.config/opencode` | Copies `opencode.json(c)`, agents, commands, skills |
| `~/.local/share/opencode` (`OPENCODE_DATA_DIR`) | `~/.local/share/opencode` | Copies `auth.json` and `mcp-auth.json` only (excludes session DBs and logs) |

- **No duplicate configs**: Edit providers or MCPs on your host once, and restarting a devbox (`devbox stop && devbox up`) picks up the changes without rebuilding the Docker image.
- **Host files stay protected**: The host directories are mounted strictly read-only, so an agent inside the container cannot alter or delete your host configs.
- **Env-var API keys / MCP tokens**: If your host `opencode.json`, `models.json`, or `mcp.json` references environment variables (e.g. `{env:ANTHROPIC_API_KEY}` or `$GITHUB_TOKEN`), list those variable names in `DEVBOX_PASSTHROUGH_ENV` in `.env` and `devbox up` will forward them into both Rex sessions and `devbox shell`.
- **Opting out**: Pass `--no-sync-agent-configs` to `devbox up` or set `SYNC_AGENT_CONFIGS=false` in `.env`.

### Local shell, logs, and lifecycle

```bash
devbox shell devbox-my-project            # Open bash by name, ID, or project path
devbox exec devbox-my-project -- git status
devbox logs devbox-my-project -f          # Follow Rex server logs
devbox ls                                 # List devbox containers in any state
devbox stop devbox-my-project             # Gracefully stop Rex + container
devbox rm devbox-my-project               # Stop and delete the container
devbox prune                              # Interactive menu: remove leftovers
```

**HTTPS certificates outlive the container.** Each Tailscale name keeps its
certificates in a Docker volume, `devbox-certs-<name>`. A new certificate can take
several minutes, during which the devbox is on your tailnet but unreachable over
HTTPS, and Let's Encrypt issues only 5 per name every 7 days. `devbox rm`, `--rebuild` and
`devbox prune` all keep the volume. It holds the certificate's private key; delete
it with `docker volume rm devbox-certs-<name>`. Images built before this need
rebuilding (`devbox build`) or pulling (`devbox up --pull`) to use it.

### Interactive TUI (`devbox` / `devbox tui`)

Running `devbox` with no arguments in an interactive terminal opens a ratatui
TUI with three stacked panes:

1. **Workspaces (top, 50%)** — start a devbox from any workspace:
   - **Line 1** is your current directory as the implicit `up` target, showing
     the default image (`devbox-base:latest`), focused at startup (`enter`/`u`
     starts `up`).
   - **Line 2+ (`browse`)** is an always-loaded **ranger-style Miller-column
     directory browser**, visible right away and unfocused at first. Press
     `tab` (or click `browse`, or press `j`/`↓`/`o`) to focus it and navigate
     to any directory.
2. **Images (middle, 25%)** — the images `up` can use: the default
   `devbox-base:latest`, every `templates/<name>` repo template, and any other
   local `devbox-*` image (local ones marked with id + size). Informational
   only — the image is picked when starting a devbox.
3. **Devboxes (bottom, 25%)** — every devbox container in any state (name,
   state, status, workspace), the same data as `devbox ls`, with live refresh.
   Devboxes running on **other tailnet machines** are listed below a
   `── remote (tailscale) ──` separator: they are discovered from
   `tailscale status` peers whose hostname starts with `devbox-` (deduplicated
   against the local containers' `devbox.hostname` label) and probed through
   their rex server for session count, uptime and HTTPS URL. Remote rows offer
   `status` only — the docker actions (start/stop/rm/logs) live on the machine
   running the container.

```bash
cd tui && cargo build --release            # one-time build (requires Rust ≥ 1.88)
devbox                                     # TUI for the current directory
devbox tui                                 # same TUI, explicitly
```

Navigation: `tab`/`shift-tab` cycles the focused pane (its border highlights),
`j`/`k` (or arrows) move within the focused pane, `q`/`esc` quits. The
workspaces list moves like ranger: steps clamp at the ends (no wrap-around),
`gg`/`G` (or Home/End) jump to the top/bottom, `J`/`K` and Ctrl-D/Ctrl-U move
half a page, `PageUp`/`PageDown` a full page, and `%`/`N%` jump to the
middle/N% of the list. A numeric prefix scales any move (`10j`, `2J`, `30%`,
`5gg`), `l`/right-arrow/enter select a path for `up`, and the view scrolls
to follow the cursor.

**Starting a devbox** (top pane) — `/` fuzzy-filters the workspace list
(subsequence match, ranked; `esc` clears, focus stays put). `enter`/`u` on a
workspace opens the image picker (`j`/`k` move, `enter` starts, `esc`/`q`
cancels); the shorthand ref goes to the CLI as `up --image=…`, which resolves
it against `DEVBOX_REGISTRY` (pull, tag, or local-build fallback). The `up`
run is captured and streamed in a **console pane** — the terminal is never
suspended — and the console is interactive:

- **Scroll**: mouse wheel over the pane, or `j`/`k` (one line), `d`/`u`
  (half a page), `PageDown`/`PageUp` (or Ctrl-F/Ctrl-B) a full page, `g`/`G`
  (or Home/End) to the top/bottom. While the `up` runs, the view follows the
  output until you scroll away; scrolling back to the bottom re-arms it.
- **Select & copy**: drag with the left mouse button to mark lines (each
  screen row is exactly one log line — truncated with `…` for display but
  copied in full); `v` marks the top visible line, `y` copies the selection,
  `esc` clears it. The copy uses `wl-copy`/`xclip`/`pbcopy` when available,
  else an OSC 52 escape (the only route over SSH; some terminals need OSC 52
  enabled).
- When the run finishes, the view lands on the Tailscale name/URL/connect
  summary. `a` attaches (`devbox shell`), `enter`/`q` returns to the list.
  `ctrl-c` during a running `up` quits the TUI and stops the startup.

Selecting **Line 2 (`Browse directory…`)** or pressing **`o`** opens a
built-in **ranger-style Miller-column directory browser** inside the top pane
(keeping the Images and Devboxes panes visible below):

- **Three columns (`1:3:4`)**: parent directories on the left, current
  directories (dirs only) in the middle, and a live preview of the highlighted
  directory's contents (subdirectories + files) on the right, with a
  `[devcontainer]` badge when `.devcontainer` is present.
- **Navigation**: `h`/`←` ascends to parent, `l`/`→` descends into the
  highlighted directory, `j`/`k`/`gg`/`G`/`J`/`K`/`Ctrl-D`/`Ctrl-U`/`PageUp`/`PageDown`/`%`
  (with numeric prefixes) move vertically, `H`/`L` step through visit history,
  `gh`/`gr`/`gc` jump to `$HOME`/`/`/initial CWD, `zh`/`.` toggle hidden
  directories, and `/` live-filters the current directory.
- **Selecting a path**: `enter` picks the highlighted directory (or the open
  directory if it has no subdirectories) and opens the image picker; `space`
  or `u` picks the currently open directory itself; `esc`/`q` returns to the
  workspaces list.

**Container actions** (bottom pane) — `enter` opens an action menu for the
selected container; offered actions depend on its state:

- `shell` — always (auto-starts a stopped container first); suspends the TUI
  and hands the terminal to the real `devbox` CLI.
- `logs`, `logs -f` — while running; also suspend the TUI, then pause on the
  main screen until `enter` returns.
- `status`, `stop` — while running; run in the background and show their
  captured output in a popup.
- `rm` — behind a confirm step, captured output popup after.
- `start` — when stopped.

`p` in the bottom pane opens the prune flow.

**Prune flow** — same semantics as `devbox prune`, but as a visual
multi-select instead of a category menu: stopped devbox containers, volumes
attached only to stopped devbox containers, and stale `vsc-*` build images are
listed as candidates.

- `j`/`k` (or arrows) to move, `space` to toggle an item, `a` to toggle all.
- `enter` builds the removal plan and shows it for review; selecting a volume
  or a full image removal automatically pulls in the stopped containers that
  own it (marked `*` in the plan), and removing a container sweeps its volumes
  when nothing that stays references them.
- `y`/`enter` executes the plan (containers → volumes → images), `n`/`esc`
  goes back; the results popup offers `enter`/`r` to rescan or `q` to return.
  `ctrl-c` quits from anywhere.

The binary is looked up at `tui/target/release/devbox-tui`, then on `PATH`, or
via `$DEVBOX_TUI_BIN`. Without a TTY (or without the binary), bare `devbox`
prints the usual usage instead.

### Optional: Global config (`~/.config/devbox/config.toml`)

`devbox up` and `devbox doctor` read an optional global TOML config from
`${XDG_CONFIG_HOME:-$HOME/.config}/devbox/config.toml` — machine-wide
defaults for every project. Precedence (later layers win):

1. `~/.config/devbox/config.toml` — global (this file)
2. `<repo>/.env` — repo-wide
3. `<project>/.env.devbox` — per project

Empty values are inert at **every** layer: an empty `[env]` entry is skipped,
and an empty `KEY=` in a `.env`/`.env.devbox` file never blanks out a non-empty
value from an earlier layer (template placeholders like `DEVBOX_PASSTHROUGH_ENV=`
ship empty, so they can't shadow your global config). A later layer only wins
when it actually sets a value.

Two sections:

- **`[env]`** — plain environment variables, exported before `.env` /
  `.env.devbox` are read: machine-wide values like `DEVBOX_PASSTHROUGH_ENV`,
  `ANTHROPIC_API_KEY`, or `ARTEX_LLM_*` defaults. Empty values are skipped,
  so placeholders stay inert until you fill them in.
- **`[[llm]]`** — an array of named LLM profiles, used by the
  [artex template](#artex-platform-template): every boot, each entry is
  reconciled as an ARTEX profile by `name` (created or updated — the config
  is a declaration, so console edits to declared profiles are overwritten on
  the next boot). The entry flagged `default = true` is activated, and every
  `base_url`'s `host:port` joins the private-endpoint allowlist
  automatically. See **LLM configuration** below.

```toml
[env]
ANTHROPIC_API_KEY = ""
DEVBOX_PASSTHROUGH_ENV = "ANTHROPIC_API_KEY"

# Two local models on two LAN machines:
[[llm]]
name = "basalt-a"
provider = "openai"             # openai | openai-responses | anthropic | ollama | bedrock-gateway
model = "basalt-8b"
base_url = "http://192.168.1.10:8081/v1"
api_key = "replace-me"          # ARTEX expects a non-empty key for every
context_window_k = 16           # provider but ollama; local servers ignore it
default = true                  # activated on boot

[[llm]]
name = "basalt-b"
provider = "openai"
model = "basalt-70b"
base_url = "http://192.168.1.11:8082/v1"
api_key = "replace-me"          # or api_key_env = "OPENAI_API_KEY" (resolved
context_window_k = 32           # inside the devbox); the two are exclusive
```

Per `[[llm]]` entry: `name`, `provider`, `model` are required; `base_url`,
`proxy`, `api_key` *or* `api_key_env`, `context_window_k` (0–1000, 0 = ARTEX
default), `priority` (failover chain, higher first), `default` (bool) and
`streaming` (bool, default true) are optional. ARTEX requires a non-empty
`api_key` for every provider except `ollama` — local OpenAI-compatible
servers (llama-server, vLLM, …) never check the Bearer token, so a
placeholder like `"replace-me"` is enough; a profile left keyless is saved
but unusable. An invalid config is reported by `devbox doctor` and skipped
with a warning on `devbox up` — never fatal.

### Optional: Mounting Extra Host Paths (`.env` / `.env.devbox`)

If a project needs access to additional local host paths (for example, SDKs, shared libraries, datasets, or local toolchains referenced in the project's `AGENTS.md`), add them to `DEVBOX_EXTRA_MOUNTS` in `.env` (for all containers) or in `<project>/.env.devbox` (for a single project):

```bash
# Space-separated specs (read-only by default; use :rw for read-write):
#   /host/path                     -> /host/path (ro)
#   /host/path:rw                  -> /host/path (rw)
#   /host/path:/container/path     -> /container/path (ro)
#   /host/path:/container/path:rw  -> /container/path (rw)
DEVBOX_EXTRA_MOUNTS="$HOME/sdk:/opt/sdk:ro ../shared-lib:/workspaces/shared-lib:ro"
```

- Relative host paths are resolved against the project workspace, and `~` expands to your host `$HOME`.
- **Applying changes to a running devbox**: Docker cannot attach new bind mounts to an already-running container. After adding or updating `DEVBOX_EXTRA_MOUNTS`, recreate the container with:
  ```bash
  devbox up ~/path/to/my-project --rebuild
  ```
- **Live toolchain / `$PATH` updates (no rebuild needed)**: If a project only needs extra CLI tools or runtime versions inside the container (not host paths), you can install them live via `mise use` or append `export PATH=...` entries to `~/.local/state/devbox/env.sh` inside the container, which takes effect in every new shell / Rex pane immediately.

### Optional: Per-project `.devcontainer/devcontainer.json`

If a project needs custom ports, mounts, or VS Code extensions, scaffold a local `containers.dev` config into it:

```bash
devbox init ~/path/to/my-project
# Or initialize from a specific template (e.g. rea):
devbox init ~/path/to/my-project --template rea
```

`devbox up` (and VS Code / JetBrains Dev Containers) will automatically pick up `<project>/.devcontainer/devcontainer.json`.

---

## Templates & Adding New Images

Templates live under `templates/<name>/` and build on top of `devbox-base`:

| Image | Template | Contents |
| --- | --- | --- |
| `ghcr.io/nok500/devbox-base:latest` | `default` | Base image (`ssh`, `curl`, `git`, `mise`, `rex`, `tailscale`, `pi`, `opencode`) |
| `ghcr.io/nok500/devbox-artex:latest` | `artex` | Base + [ARTEX](https://github.com/BaaRai/ARTEX) pentest platform (server + PostgreSQL + MCP bridge for OpenCode & Pi), plus `adb` and `gdb`, `binutils`, `file`, `strace`, `patchelf`, `xxd` |
| `ghcr.io/nok500/devbox-rea:latest` | `rea` | Base + [REA (`morluto/rea`)](https://github.com/morluto/rea) pre-registered for OpenCode & Pi, plus `gdb`, `binutils`, `file`, `strace`, `patchelf`, `xxd` |

Run any template directly (shorthand `devbox-<name>:latest` automatically pulls `ghcr.io/nok500/devbox-<name>:latest` if not cached locally):

```bash
# container: devbox-rea-project (image component + project name)
devbox up /path/to/project --image=devbox-rea:latest
```

When the project has no `.devcontainer/devcontainer.json` of its own,
`devbox up` uses the matching `templates/<name>/` config as the base — so
the template's `runArgs` and `remoteEnv` (e.g. the artex `ARTEX_LLM_*`
forwarding) apply without `devbox init`. A project config, once present,
always takes precedence.

### ARTEX platform template

The `artex` template runs the [ARTEX](https://github.com/BaaRai/ARTEX)
autonomous pentest platform *inside* the devbox, next to your own projects:
the single Go binary (Next.js console embedded, built from a pinned source
tag), PostgreSQL 15, `adb` for device testing, the `artex-android-surface`
APK extractor, and the `artex-mcp-server` bridge pre-registered for OpenCode
& Pi. Point ARTEX at artifacts you own — e.g. an APK your project just
built — and let its agents inspect, test and report.

On first boot the `10-artex-platform.sh` hook starts PostgreSQL and the
server (idempotent — recreating the devbox never disturbs a healthy
instance). The platform then sets itself up completely: it claims the
one-time `/setup` token with a generated admin password, and issues an
operator JWT that feeds the MCP bridge. Show everything you need to log in:

```bash
artex credentials   # console URLs, admin username + password, JWT location
artex url           # console URLs: inside the devbox, from the host, via tailscale
```

Open the **from host** URL in your host browser — the container IP is
routable over the Docker bridge, and no host port is published, so several
artex devboxes can run side by side. Log in as `ARTEX` with the password
above, then configure an LLM (next section, or **System → LLM** in the
console) before creating tasks. Prefer your own admin password from the
start? Set
`ARTEX_NO_AUTO_SETUP=1` (host env or `.env`, before `devbox up`) and claim
`/setup` yourself with the token from `artex token`. The control script
covers the rest:

| Command | Purpose |
| --- | --- |
| `artex start` / `stop` / `restart` | Manage PostgreSQL + the server (`stop` leaves PostgreSQL running; `start`/`restart` also refresh the operator JWT) |
| `artex status` | Server/database health, console URLs, install paths |
| `artex logs [-n N] [-f]` | Server log (rotated at 50 MB) |
| `artex credentials` | Console login (admin password) + operator JWT location |
| `artex token` | Re-print the recorded one-time `/setup` token |
| `artex url` | Console URLs (container IP + tailscale IP when available) |
| `artex llm status` | LLM env config, declared profiles, engine state and saved profiles |
| `artex llm apply [--force]` | Save the `ARTEX_LLM_*` env config as the `"default"` profile (auto mode skips when it exists; `--force` overwrites) and reconcile the global config's `[[llm]]` named profiles by name |
| `artex llm test [name]` | Send a real completion request to the active profile — or to the named one |

Override the defaults with `ARTEX_BIND_ADDR` (default `0.0.0.0:8787`) and
`ARTEX_PROXY_ADDR` (traffic-capture proxy, default `127.0.0.1:8788`).

**LLM configuration.** The engine needs a model. Set `ARTEX_LLM_*` vars in
the host `.env`, a per-project `.env.devbox`, or the global config's `[env]`
table (see [Global config](#optional-global-config-homedotconfigdevboxconfigtoml))
and they reach the devbox on every boot:

```bash
# .env — a local Ollama on the host machine
ARTEX_LLM_PROVIDER=ollama
ARTEX_LLM_MODEL=llama3.2
ARTEX_LLM_BASE_URL=http://host.docker.internal:11434/v1
ARTEX_LLM_CONTEXT_WINDOW_K=8
```

The template maps `host.docker.internal` to the Docker host gateway, so a
service on the host's `localhost:11434` is `host.docker.internal:11434`
inside the devbox. LAN endpoints (llama-server, vLLM, …) work the same way:
`ARTEX_LLM_BASE_URL=http://192.168.1.50:8080/v1` — but ARTEX expects a
non-empty API key for every provider except `ollama`, even though these
local servers never check the Bearer token: set a placeholder like
`ARTEX_LLM_API_KEY=replace-me` (the boot hook saves it with the profile).
Both the var forwarding and the gateway mapping live in the template's
devcontainer config —
`devbox up` picks it up automatically when the project has no
`.devcontainer/` of its own (a project config always wins; use
`devbox init <project> --template artex` to copy the artex config into
the project). Container→host connections must also be allowed by the host
firewall (docker bridge → host port). For hosted providers, the generic
credential names are opt-in passthrough — they are not artex-specific and
are never forwarded automatically:

```bash
# .env — hosted Anthropic / OpenAI
DEVBOX_PASSTHROUGH_ENV="ANTHROPIC_API_KEY"
ARTEX_LLM_PROVIDER=anthropic
ARTEX_LLM_MODEL=<model-id>
```

The config is applied in two layers:

1. **Env bootstrap** — the `ARTEX_LLM_*` vars reach the server process, so
   the engine works immediately at startup (`ARTEX_LLM_PROVIDER`, `_MODEL`,
   `_BASE_URL`, `_PROXY`, `_API_KEY` — bedrock-gateway only,
   `_CUSTOM_HEADERS`, `_STREAM`; credentials via the passthrough vars above).
2. **Default profile** — once the instance is initialized, the
   `15-artex-llm.sh` boot hook saves the same config through `POST /api/llm`.
   That is what makes it visible in the console and what sets
   `ARTEX_LLM_CONTEXT_WINDOW_K` — the env bootstrap cannot express it, and a
   local model left at the 200K default overflows before compaction. Auto
   mode skips when a profile named `default` already exists, so console
   edits to it are never clobbered by a reboot; re-apply the env config over
   them with `artex llm apply --force`.

**Multiple named profiles.** The flat flow configures exactly one model. To
run several — e.g. two basalt checkpoints on two LAN machines — declare them
in the global config's `[[llm]]` table (see
[Global config](#optional-global-config-homedotconfigdevboxconfigtoml)):

```toml
# ~/.config/devbox/config.toml
[[llm]]
name = "basalt-a"
provider = "openai"
model = "basalt-8b"
base_url = "http://192.168.1.10:8081/v1"
api_key = "replace-me"          # ARTEX expects a non-empty key for every
context_window_k = 16           # provider but ollama; local servers ignore it
default = true

[[llm]]
name = "basalt-b"
provider = "openai"
model = "basalt-70b"
base_url = "http://192.168.1.11:8082/v1"
api_key = "replace-me"
context_window_k = 32
```

`bin/devbox` serializes the entries into `ARTEX_LLM_PROFILES_JSON`, the
template forwards it, and the same boot hook reconciles every entry as an
ARTEX profile by `name`: existing names are updated in place, new ones
created. The config is a declaration — console edits to declared profiles
are overwritten on the next boot (profiles you manage in the console alone
are never touched). The `default = true` entry is activated; with none
flagged, the first entry is activated only when nothing is active yet.
Inspect with `artex llm status` (declared + saved), verify a specific one
with `artex llm test basalt-b` (sends a real completion). Note that
`ARTEX_LLM_PROFILES_JSON` — like every `remoteEnv` var — lives in the boot
context (boot hooks, the artex server start), not in interactive shells: the
rex daemon scrubs its environment by design, and shells only receive
`DEVBOX_PASSTHROUGH_ENV` vars via `~/.local/state/devbox/env.sh`. That is
deliberate — the JSON can carry inline `api_key` values that should not leak
into every shell. In a pane, `artex llm status` and `artex llm test <name>`
read the saved profiles from the API, so they work regardless.

ARTEX refuses model requests to private/loopback endpoints unless their
exact `host:port` is allowlisted. The template derives the
`ARTEX_LLM_BASE_URL` and every named profile `base_url` host:port
automatically and merges them into the server's
`ARTEX_LLM_PRIVATE_ENDPOINTS` — no manual allowlist step for local models
on any machine. Public endpoints are never blocked, so the merge is always
safe.

A saved config wins over the env vars at server restart. For profiles
declared in the global config, the config wins over the console again on
the next boot; otherwise the console stays the source of truth. When
running local models, size them per ARTEX's
[local-models doc](https://github.com/BaaRai/ARTEX/blob/main/docs/local-models.md)
— parallel slots ≈ workers + 3, prompt budget and `run_seconds` — those are
console settings the template does not automate.

**Pentesting your own APKs.** Build the app as usual (e.g. `./gradlew
assembleDebug`), then either let ARTEX agents ingest it (the `android_apk`
task profile and the `android-surface` / `android-device` skills ship with
the install) or extract the static surface yourself and hand it over:

```bash
artex-android-surface -o android_surface.json path/to/app-debug.apk
```

`adb` works over the network from inside the container (`adb connect
<phone-ip>:5555`); USB devices need pass-through args added to the
devcontainer `runArgs`.

**MCP bridge.** The `20-artex-mcp.sh` hook registers `artex-mcp-server` into
OpenCode & Pi on every boot. Its agents can inspect companies, tasks,
coverage and findings, and start tasks or finding retests (turbo stays off by
default: target-gate decisions remain in the Web UI). The instance URL
resolves as `ARTEX_URL` passthrough → the local platform's recorded URL →
`http://127.0.0.1:8787`, and the operator Bearer token as `ARTEX_TOKEN`
passthrough → `~/.local/state/artex/operator-token` — auto-issued on first
start and rotated on every `artex start`/`restart`, with the registration
kept in sync (JWTs are valid for 7 days; recreate the devbox after a week of
continuous uptime). For an *external* ARTEX instance, forward the connection
from the host:

```bash
# .env (or per-project .env.devbox)
DEVBOX_PASSTHROUGH_ENV="ARTEX_URL ARTEX_TOKEN"
```

Setting `ARTEX_URL` also switches the template to an *external* ARTEX
instance: the boot hooks then skip the local platform and register the
bridge against the forwarded URL (recreate the devbox after changing
either value).

**Notes.**

- *Data lifetime:* PostgreSQL data and ARTEX state (`~/.local/share/artex`)
  live in the container filesystem — they survive stop/start but are lost on
  `devbox rm` / `--rebuild`. Export findings/reports before tearing down.
- *Admin password:* changing it in the console leaves
  `~/.local/state/artex/admin-password` stale — the next `artex start`
  warns about the failed login; update the file, or forward `ARTEX_TOKEN`
  from the host instead.
- *Security posture:* the server runs in ARTEX's documented development
  modes (`ARTEX_SANDBOX=off`, `ARTEX_ALLOW_UNISOLATED=1`): no Docker socket,
  non-root start, so agent isolation is degraded (agents run as `dev` and
  can read the server's keys, config and DB credentials). Suitable for
  targets you own or are authorized to test; egress enforcement is off.
- *Version pin:* bump `ARG ARTEX_VERSION` in `templates/artex/Dockerfile`
  (CI rebuilds weekly), or build locally with
  `docker build templates/artex --build-arg ARTEX_VERSION=vX.Y.Z`.

### Adding a new template

1. Create `templates/<name>/Dockerfile` starting with:
   ```dockerfile
   ARG BASE_IMAGE=ghcr.io/nok500/devbox-base:latest
   FROM ${BASE_IMAGE}
   ```
2. Optionally add:
   - Boot hooks installed to `/etc/devbox/boot.d/*.sh` (executed automatically by `boot-services.sh` after host Pi/OpenCode configs are synced)
   - `templates/<name>/smoke-test.sh` (run automatically in CI)
   - `templates/<name>/.devcontainer/devcontainer.json` (for `devbox init --template <name>`)
3. Push to `main` — [build-images.yml](.github/workflows/build-images.yml) automatically discovers every `templates/*/Dockerfile`, builds it on top of the latest `devbox-base`, runs smoke tests, and publishes `ghcr.io/<owner>/devbox-<name>:latest`.

---

## Using the Standalone `tailscale` CLI Inside a Container

Rex uses its own embedded `tsnet` node and does not depend on `tailscaled`. If you also want to use the `tailscale` CLI (`tailscale status`, `tailscale ssh`, `tailscale ping`, etc.) inside a running container without elevating container privileges:

- Start on demand inside the container:
  ```bash
  start-tailscaled.sh
  tailscale up
  ```
- Or auto-start on boot with `devbox up --tailscaled` (or `ENABLE_TAILSCALED=true` in `.env`).
- Outbound proxy for tools inside the container: `ALL_PROXY=socks5://127.0.0.1:1055` or `HTTP_PROXY=http://127.0.0.1:1055`.

---

## Host Isolation & Security Model

- **Unprivileged container**: Runs as non-root user `dev` (matching your host UID/GID) with no `--privileged`, no `CAP_NET_ADMIN`, no `/dev/net/tun`, and no Docker socket mounted.
- **Scoped filesystem**: Only the target project folder is bind-mounted read-write into `/workspaces/<project>`. Your host `$HOME` and `~/.ssh` are never mounted; when `SYNC_AGENT_CONFIGS=true`, only Pi & OpenCode config directories are mounted strictly **read-only** and copied locally on boot.
- **Opt-in SSH agent**: Host `SSH_AUTH_SOCK` is not forwarded unless you explicitly pass `--ssh-agent` (or set `FORWARD_SSH_AGENT=true`).
- **Auth key scrubbing**: `REX_TS_AUTHKEY` is passed only to the boot hook, written to a `0600` temp file in `$XDG_RUNTIME_DIR`, immediately `unset` before Rex starts (so agent shells never see it in `env`), and deleted once Rex enrolls.
- **Network containment (recommended)**: Tag your auth key (e.g. `tag:devbox`) and use Tailscale ACLs so dev containers can accept connections from your personal devices without being able to initiate connections to your private machines.

---

## License

[MIT](LICENSE)
