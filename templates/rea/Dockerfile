# syntax=docker/dockerfile:1.7
ARG BASE_IMAGE=ghcr.io/nok500/devbox-base:latest
FROM ${BASE_IMAGE}

# Linux reverse-engineering utilities complementing REA
USER root
RUN apt-get update && apt-get install -y --no-install-recommends \
    binutils \
    file \
    gdb \
    patchelf \
    strace \
    xxd \
    && rm -rf /var/lib/apt/lists/*

USER dev
WORKDIR /home/dev

# Install REA (https://github.com/morluto/rea) globally and pre-register for OpenCode & Pi
ARG REA_VERSION=latest
RUN npm install --global "rea-agents@${REA_VERSION}" \
    && mise reshim \
    && command -v rea \
    && rea setup --yes --client opencode --client pi --json >/dev/null \
    && npm cache clean --force \
    && rm -rf "${HOME}/.npm" /tmp/*

# Boot hook that re-applies REA registration into OpenCode & Pi after host config sync
# Installed last so hook edits reuse cached REA install layers
COPY --chmod=0755 scripts/10-rea-setup.sh /etc/devbox/boot.d/10-rea-setup.sh

WORKDIR /workspaces
