#!/usr/bin/env bash
# Hash names and contents so deletions and backdated edits trigger a rebuild.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export LC_ALL=C
find shell deck emulation/cz-unleashed src/cz-qr-scan.cpp src/cz-camera-engine.cpp src/*.h overlays/apps \
    upstream.lock.json scripts/lib/known-stock-conffiles.tsv scripts/zmx.wrapper scripts/build-cz-shell.sh scripts/cz-shell-inputs.sh \
    \( -name target -o -name tests -o -name __pycache__ -o -name '*.md' \) -prune \
    -o -type f -print0 | sort -z | xargs -0 sha256sum --zero | sha256sum | cut -d' ' -f1
