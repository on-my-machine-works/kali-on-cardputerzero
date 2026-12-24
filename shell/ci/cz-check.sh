#!/bin/sh
# The checks the shell workspace keeps to: formatting, clippy with every warning an
# error, the tests, a build without the device, the colour tokens, and cz-ota's
# install plan. Run from anywhere; exits non-zero on the first that fails.
#
# The features are the device build's, so the code behind them is checked too: the
# default build leaves out the whole Slint shell. Debug info and incremental caches
# are off because nothing here needs them, and with them the target directory runs
# to several gigabytes per feature set.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

features="flipctl/device,flipctl/slint,flipctl/remote,flipctl/wayland"
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0

echo "== rustfmt"
# The virtual workspace checks all shell members. --all follows cz-hub into Deck.
cargo fmt --check

echo "== clippy"
cargo clippy --workspace --all-targets --locked --features "$features" -- -D warnings

echo "== tests"
cargo test --workspace --locked --features "$features"

echo "== build without the device"
# The Slint shell alone, as a desktop preview builds it: nothing that reads the
# keypad may leak in. Upstream's own code warns here, so only errors count.
cargo check -p flipctl --all-targets --locked --features flipctl/slint

echo "== colour tokens"
sh ci/no-raw-colours.sh

echo "== OTA install plan"
python3 -I -m unittest discover -q -s "$root/../scripts/tests"

echo "== all passed"
