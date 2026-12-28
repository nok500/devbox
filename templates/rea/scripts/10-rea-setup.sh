#!/usr/bin/env bash
set -euo pipefail

# Register REA (Reverse Engineer Anything) MCP server and skill into OpenCode & Pi
# after host agent configs have been synced into the container.
if command -v rea >/dev/null 2>&1; then
    rea setup --yes --client opencode --client pi --json >/dev/null 2>&1 || true
fi
