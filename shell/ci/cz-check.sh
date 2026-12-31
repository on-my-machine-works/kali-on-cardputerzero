#!/bin/sh
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$root/.." && pwd)
cd "$root"

features="flipctl/device,flipctl/slint,flipctl/remote,flipctl/wayland"
ui_features="device,remote,wayland,screens,bundle"
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0

echo "== rustfmt"
# The virtual workspace checks all shell members. --all follows cz-hub into Deck.
cargo fmt --check

echo "== clippy (shell)"
cargo clippy --workspace --all-targets --locked --keep-going --features "$features" -- -D warnings
cargo clippy -p flipper-ui --all-targets --locked --keep-going --features "$ui_features" -- -D warnings
cargo clippy -p cz-term --all-targets --locked --keep-going --features test-queries -- -D warnings

echo "== clippy (shell without the device)"
# The Slint shell alone, as a desktop preview builds it: nothing that reads the
# keypad may leak in.
cargo clippy -p flipctl --all-targets --locked --keep-going --features flipctl/slint -- -D warnings

echo "== clippy (deck)"
cargo clippy --manifest-path "$repo/deck/Cargo.toml" --workspace --all-targets --locked --keep-going -- -D warnings
cargo clippy --manifest-path "$repo/deck/Cargo.toml" -p cz-sys -p cz-tunnel --features cz-sys/test-faults --all-targets --locked --keep-going -- -D warnings
cargo clippy --manifest-path "$repo/deck/Cargo.toml" -p cz-nfc -p cz-subghz -p cz-loramon --no-default-features --all-targets --locked --keep-going -- -D warnings

echo "== clippy (unleashed)"
cargo clippy --manifest-path "$repo/emulation/cz-unleashed/Cargo.toml" --all-targets --locked --keep-going -- -D warnings

echo "== tests (shell)"
cargo test --workspace --locked --features "$features"

echo "== colour tokens"
sh ci/no-raw-colours.sh

echo "== OTA install plan"
python3 -IB -m unittest discover -q -s "$repo/scripts/tests"

echo "== all passed"
