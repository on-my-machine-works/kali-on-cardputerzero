#!/bin/bash
# The license notices for the image, the OTA bundle and the live deploy.
set -euo pipefail

[[ $# -eq 1 ]] || { echo "usage: install-notices.sh DIR" >&2; exit 2; }
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="$1"

put() { install -m 644 "$ROOT/$1" "$DEST/$2"; }

install -d -m 755 "$DEST"
put LICENSE LICENSE
put shell/LICENSE LICENSE-flipctl-MIT.txt
put overlays/rootfs/usr/share/doc/czctl/copyright copyright
put shell/THIRD-PARTY-LICENSES.md THIRD-PARTY-LICENSES.md
put deck/THIRD-PARTY-LICENSES.md THIRD-PARTY-LICENSES-deck.md
put shell/crates/flipper-ui/assets/icons/NOTICE.md NOTICE-icons.md
put shell/LICENSES/CC-BY-SA-4.0.txt LICENSE-CC-BY-SA-4.0.txt
put shell/third_party/flipctl-fonts/HaxrCorp4090-FlipCTL/LICENSE LICENSE-HaxrCorp4090-CC-BY-SA-3.0.txt
put shell/third_party/flipctl-fonts/Busy9px-FlipCTL/LICENSE LICENSE-Busy9px-MIT.txt
put shell/bin/cz-term/fonts/LICENSE-ProFont.txt LICENSE-ProFont.txt
