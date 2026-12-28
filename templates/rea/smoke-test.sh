#!/usr/bin/env bash
set -euo pipefail

for bin in rea gdb objdump readelf strings file strace patchelf xxd; do
    command -v "$bin" >/dev/null || { echo "Missing binary: $bin" >&2; exit 1; }
done

test -x /etc/devbox/boot.d/10-rea-setup.sh
rea --help >/dev/null
rea doctor --client opencode --json >/dev/null
rea doctor --client pi --json >/dev/null
echo "REA template smoke test passed."
