# syntax=docker/dockerfile:1.7
FROM debian:bookworm-slim

ARG DEBIAN_FRONTEND=noninteractive
ARG USER_NAME=dev
ARG USER_UID=1000
ARG USER_GID=1000
# Space-separated mise tool specs installed into the base image.
# Override with --build-arg MISE_DEFAULT_TOOLS="" for a minimal image.
ARG MISE_DEFAULT_TOOLS="node@lts python@3.12"
# Pre-install coding agents (pi + opencode) by default
ARG INSTALL_AGENTS=true

# Core utilities, OpenSSH client, curl, git, build tools, and locale support
RUN apt-get update && apt-get install -y --no-install-recommends \
    bash-completion \
    build-essential \
    ca-certificates \
    curl \
    dnsutils \
    fd-find \
    git \
    gnupg \
    iproute2 \
    jq \
    less \
    libssl-dev \
    locales \
    nano \
    openssh-client \
    pkg-config \
    procps \
    ripgrep \
    sudo \
    tzdata \
    unzip \
    vim-tiny \
    wget \
    xz-utils \
    zlib1g-dev \
    && sed -i 's/^# *en_US.UTF-8 UTF-8/en_US.UTF-8 UTF-8/' /etc/locale.gen \
    && locale-gen en_US.UTF-8 \
    && ln -sf /usr/bin/fdfind /usr/local/bin/fd \
    && rm -rf /var/lib/apt/lists/*

ENV LANG=en_US.UTF-8 \
    LC_ALL=en_US.UTF-8

# Install Tailscale CLI and tailscaled (official Debian bookworm repo)
RUN install -d -m 0755 /usr/share/keyrings \
    && curl -fsSL https://pkgs.tailscale.com/stable/debian/bookworm.noarmor.gpg \
       -o /usr/share/keyrings/tailscale-archive-keyring.gpg \
    && curl -fsSL https://pkgs.tailscale.com/stable/debian/bookworm.tailscale-keyring.list \
       -o /etc/apt/sources.list.d/tailscale.list \
    && apt-get update \
    && apt-get install -y --no-install-recommends tailscale \
    && rm -rf /var/lib/apt/lists/*

# Install Rex server & CLI (official Superlogical package repository)
RUN curl -fsSL https://pkgs.superlogical.com/rex/install.sh | sh \
    && rm -rf /var/lib/apt/lists/*

# Install mise (polyglot runtime manager for Node, Python, Go, Rust, etc.)
RUN install -d -m 0755 /etc/apt/keyrings \
    && curl -fsSL https://mise.jdx.dev/gpg-key.pub \
       | gpg --dearmor -o /etc/apt/keyrings/mise-archive-keyring.gpg \
    && echo "deb [signed-by=/etc/apt/keyrings/mise-archive-keyring.gpg arch=$(dpkg --print-architecture)] https://mise.jdx.dev/deb stable main" \
       > /etc/apt/sources.list.d/mise.list \
    && apt-get update \
    && apt-get install -y --no-install-recommends mise \
    && rm -rf /var/lib/apt/lists/*

# Create non-root developer user with passwordless sudo inside the container
RUN groupadd --gid "${USER_GID}" "${USER_NAME}" \
    && useradd --uid "${USER_UID}" --gid "${USER_GID}" -m -s /bin/bash "${USER_NAME}" \
    && echo "${USER_NAME} ALL=(ALL) NOPASSWD:ALL" > "/etc/sudoers.d/${USER_NAME}" \
    && chmod 0440 "/etc/sudoers.d/${USER_NAME}" \
    && install -d -m 0755 -o "${USER_NAME}" -g "${USER_NAME}" /workspaces \
    && mkdir -p \
       "/home/${USER_NAME}/.ssh" \
       "/home/${USER_NAME}/.config/mise" \
       "/home/${USER_NAME}/.config/opencode" \
       "/home/${USER_NAME}/.local/bin" \
       "/home/${USER_NAME}/.local/share/mise" \
       "/home/${USER_NAME}/.local/share/opencode" \
       "/home/${USER_NAME}/.local/state/rex" \
       "/home/${USER_NAME}/.local/state/tailscale" \
       "/home/${USER_NAME}/.local/state/devbox" \
       "/home/${USER_NAME}/.pi/agent" \
    && chmod 0700 \
       "/home/${USER_NAME}/.ssh" \
       "/home/${USER_NAME}/.local/state/rex" \
       "/home/${USER_NAME}/.local/state/tailscale" \
       "/home/${USER_NAME}/.local/state/devbox" \
    && chown -R "${USER_NAME}:${USER_NAME}" "/home/${USER_NAME}"

# Create boot hook directory and ensure login shells preserve devbox PATH
RUN install -d -m 0755 /etc/devbox/boot.d \
    && printf '%s\n' \
    'export PATH="${HOME}/.opencode/bin:${HOME}/.pi/bin:${HOME}/.local/share/mise/shims:${HOME}/.cargo/bin:${HOME}/go/bin:${HOME}/.local/bin:${PATH}:/usr/sbin:/sbin"' \
    > /etc/profile.d/devbox-path.sh \
    && chmod 0644 /etc/profile.d/devbox-path.sh

USER "${USER_NAME}"
WORKDIR "/home/${USER_NAME}"

ENV HOME="/home/${USER_NAME}" \
    XDG_RUNTIME_DIR="/tmp/runtime-${USER_NAME}" \
    MISE_YES=1 \
    PATH="/home/${USER_NAME}/.opencode/bin:/home/${USER_NAME}/.pi/bin:/home/${USER_NAME}/.local/share/mise/shims:/home/${USER_NAME}/.cargo/bin:/home/${USER_NAME}/go/bin:/home/${USER_NAME}/.local/bin:${PATH}:/usr/sbin:/sbin"

# Pre-install default language toolchains via mise (precompiled binaries)
RUN if [ -n "${MISE_DEFAULT_TOOLS}" ]; then \
        mise settings set python.compile false && \
        mise use --global ${MISE_DEFAULT_TOOLS} && \
        mise cache clear && \
        rm -rf "${HOME}/.cache/mise" "${HOME}/.cache/pip" /tmp/*; \
    fi

# Pre-install coding agents (OpenCode + Pi)
RUN if [ "${INSTALL_AGENTS}" = "true" ]; then \
        curl -fsSL https://opencode.ai/v2/install | bash && \
        curl -fsSL https://pi.dev/install.sh | sh && \
        mise reshim && \
        command -v opencode && command -v pi && \
        (npm cache clean --force 2>/dev/null || true) && \
        rm -rf "${HOME}/.npm" "${HOME}/.cache/opencode" "${HOME}/.cache/pi" /tmp/*; \
    fi

# Configure interactive shell activation for mise, forwarded SSH agent, devbox env, and workspace cwd
RUN printf '\n# Activate mise toolchains\nif command -v mise >/dev/null 2>&1; then\n    eval "$(mise activate bash)"\nfi\n\n# Auto-detect opt-in forwarded SSH agent socket\nif [ -S /tmp/ssh-agent.sock ] && [ -z "${SSH_AUTH_SOCK:-}" ]; then\n    export SSH_AUTH_SOCK=/tmp/ssh-agent.sock\nfi\n\n# Load user-configured passthrough env vars (e.g. provider/MCP keys)\nif [ -r "${HOME}/.local/state/devbox/env.sh" ]; then\n    # shellcheck disable=SC1091\n    . "${HOME}/.local/state/devbox/env.sh"\nfi\n\n# Land fresh interactive shells (e.g. new Rex panes) in the project workspace\nif [ "${PWD}" = "${HOME}" ] && [ -z "${DEVBOX_CD_DONE:-}" ] && [ -r "${HOME}/.local/state/devbox/workspace" ]; then\n    _devbox_ws="$(cat "${HOME}/.local/state/devbox/workspace")"\n    if [ -d "${_devbox_ws}" ]; then\n        cd "${_devbox_ws}" || true\n    fi\n    unset _devbox_ws\n    export DEVBOX_CD_DONE=1\nfi\n' \
    >> "${HOME}/.bashrc"

# Install container boot and helper scripts last so script edits reuse cached toolchain/agent layers
COPY --chmod=0755 scripts/boot-services.sh /usr/local/bin/boot-services.sh
COPY --chmod=0755 scripts/start-tailscaled.sh /usr/local/bin/start-tailscaled.sh
COPY --chmod=0755 scripts/rex-ts-status.sh /usr/local/bin/rex-ts-status.sh

WORKDIR /workspaces
CMD ["sleep", "infinity"]
