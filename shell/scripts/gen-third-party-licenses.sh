#!/bin/sh
# Regenerate THIRD-PARTY-LICENSES.md in shell/, deck/, and emulation/cz-unleashed/.
#
# Run this whenever dependencies change. Requires `cargo-about`:
#     cargo install cargo-about --features cli
#
# Config lives in about.toml (accepted licenses, target, dev-dep exclusion) and
# the output layout in about.hbs.
set -eu

cd "$(dirname "$0")/.."

if ! cargo about --version >/dev/null 2>&1; then
    echo "error: cargo-about not found, install with:" >&2
    echo "    cargo install cargo-about --features cli" >&2
    exit 1
fi

# --fail: error out if any linked crate uses a license not in about.toml's
# `accepted` list, so a new dependency can never silently ship unlicensed.
# The whole workspace, because the image ships every binary in it: czctl
# (flipctl), kali-usb-deck and cz-term.
cargo about generate --fail --workspace \
    --features flipctl/device,flipctl/slint,flipctl/remote,flipctl/wayland \
    -c about.toml about.hbs -o THIRD-PARTY-LICENSES.md
echo "wrote shell/THIRD-PARTY-LICENSES.md"

cd ../deck
cargo about generate --fail --workspace \
    -c ../shell/about.toml about.hbs -o THIRD-PARTY-LICENSES.md
echo "wrote deck/THIRD-PARTY-LICENSES.md"

cd ../emulation/cz-unleashed
python3 tools/gen-third-party-licenses.py
