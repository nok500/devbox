# syntax=docker/dockerfile:1.7
ARG BASE_IMAGE=ghcr.io/nok500/devbox-base:latest
FROM ${BASE_IMAGE}

# Linux reverse-engineering utilities complementing binary-analysis workflows,
# plus the platform runtime: PostgreSQL (ARTEX's datastore; bookworm's PG 15
# is compatible — the schema avoids PG16+ features) and adb (the ARTEX
# android-device skill reaches devices over network adb from inside the box).
USER root
RUN apt-get update && apt-get install -y --no-install-recommends \
    android-tools-adb \
    binutils \
    file \
    gdb \
    patchelf \
    postgresql \
    strace \
    xxd \
    && rm -rf /var/lib/apt/lists/*

USER dev
WORKDIR /home/dev

# Build the ARTEX platform from a pinned release tag in the README's
# single-binary mode ("Option 4"): the Next.js console is built statically and
# embedded into the Go server (-tags embedui); the android-surface worker
# helper and the MCP bridge ship alongside it. Go and the build caches are
# removed again afterwards to keep the image lean; Node stays for user
# projects. The server binary anchors its BaseDir (data/, keys/, skills/) at
# ~/.local/share/artex — never run it from a scratch directory like /tmp.
ARG ARTEX_VERSION=v0.7.3
RUN mise use -g go@latest \
    && git clone --quiet --depth 1 --branch "${ARTEX_VERSION}" https://github.com/BaaRai/ARTEX.git /tmp/ARTEX \
    && (cd /tmp/ARTEX/web \
        && npm ci --no-audit --no-fund \
        && npm run build:static) \
    && rm -rf /tmp/ARTEX/server/webui/dist \
    && mkdir -p /tmp/ARTEX/server/webui \
    && cp -r /tmp/ARTEX/web/out /tmp/ARTEX/server/webui/dist \
    && revision="$(git -C /tmp/ARTEX rev-parse HEAD)" \
    && go build -C /tmp/ARTEX -trimpath -tags embedui \
        -ldflags "-X main.version=${ARTEX_VERSION} -X main.revision=${revision}" \
        -o /tmp/artex ./cmd/artex \
    && go build -C /tmp/ARTEX -trimpath -o /tmp/artex-android-surface ./cmd/artex-android-surface \
    && go build -C /tmp/ARTEX -trimpath -o /tmp/artex-mcp-server ./cmd/artex-mcp-server \
    && mkdir -p "${HOME}/.local/share/artex" "${HOME}/.local/bin" \
    && install -m 0755 /tmp/artex "${HOME}/.local/share/artex/artex" \
    && cp -r /tmp/ARTEX/skills "${HOME}/.local/share/artex/skills" \
    && install -m 0755 /tmp/artex-android-surface /tmp/artex-mcp-server "${HOME}/.local/bin/" \
    && printf '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"devbox-build","version":"0"}}}\n' \
       | ARTEX_URL=http://127.0.0.1:1 "${HOME}/.local/bin/artex-mcp-server" \
       | grep -q '"serverInfo"' \
    && go clean -cache -modcache \
    && mise rm -y go \
    && rm -rf /tmp/ARTEX "${HOME}/.npm" "${HOME}/.cache/mise" /tmp/*

# Boot hooks (local platform start + MCP registration) and the artex control
# script. Installed last so script edits reuse cached build layers.
COPY --chmod=0755 scripts/10-artex-platform.sh scripts/15-artex-llm.sh scripts/20-artex-mcp.sh /etc/devbox/boot.d/
COPY --chown=dev:dev --chmod=0755 scripts/artex "${HOME}/.local/bin/artex"

WORKDIR /workspaces