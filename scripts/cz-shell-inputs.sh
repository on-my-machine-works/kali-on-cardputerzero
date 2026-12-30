#!/usr/bin/env bash
# Hash names and contents so deletions and backdated edits trigger a rebuild.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export LC_ALL=C
{
    find .cargo/config.toml scripts/lib/{shell-stage,timing}.sh overlays/{apps,payloads} \
        shell deck emulation/cz-unleashed src/cz-qr-scan.cpp src/cz-camera-engine.cpp src/*.h \
        scripts/lib/known-stock-conffiles.tsv scripts/zmx.wrapper scripts/build-cz-shell.sh scripts/cz-shell-inputs.sh \
        \( -name target -o -name tests -o -name __pycache__ -o -name '*.md' \) -prune \
        -o -type f -print0 | sort -z | xargs -0 sha256sum --zero
    sha256sum --zero docs/flipper-zero-unleashed.md emulation/cz-unleashed/THIRD-PARTY-LICENSES.md
    # Image verification can update app versions before the OTA step. Only the
    # pinned tools in this lockfile are consumed by build-cz-shell.sh.
    python3 -c 'import json; print(json.dumps(json.load(open("upstream.lock.json"))["tools"], sort_keys=True))'
} | sha256sum | cut -d' ' -f1
