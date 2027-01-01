#!/usr/bin/env bash
# Exercise the real helper without a network, block device, or privileges.
set -euo pipefail
helper="$(dirname "$0")/../libexec/kali-cz-helper"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
unset KCI_SIM_PROBE_FILE KCI_SIM_RELEASE_FILE
export KCI_USER_HOME="$tmp/home" KCI_CACHE_DIR="$tmp/cache" PYTHONPATH="$tmp"
mkdir -p "$KCI_USER_HOME/Downloads" "$KCI_CACHE_DIR"
img=kali-cardputerzero-arm64.img.xz
truncate -s 101M "$KCI_USER_HOME/Downloads/$img"
printf 'REL_TAG=v1\nREL_XZ_BYTES=4\nREL_XZ_SHA256=%s\n' \
    "$(printf test | sha256sum | cut -d' ' -f1)" > "$KCI_CACHE_DIR/release.meta"
for size in 0 2 4; do
    if (( size > 0 )); then printf test | head -c "$size" > "$KCI_CACHE_DIR/$img"; fi
    result="$("$helper" probe --files)"
    grep -Fxq "LOCAL_XZ=$KCI_USER_HOME/Downloads/$img" <<< "$result"
    if (( size == 4 )); then
        grep -Fxq "CACHED_XZ=$KCI_CACHE_DIR/$img" <<< "$result"
    else
        grep -Fxq 'CACHED_XZ=' <<< "$result"
    fi
done

for mount in media/pi/STICK 'run/media/pi/MY STICK' mnt; do
    rm -rf "$tmp/root"
    mkdir -p "$tmp/root/$mount"
    truncate -s 101M "$tmp/root/$mount/$img"
    result="$(KCI_USER_HOME="$tmp/empty" KCI_MEDIA_ROOT="$tmp/root" "$helper" probe --files)"
    grep -Fxq "LOCAL_XZ=$tmp/root/$mount/$img" <<< "$result"
done

# Stub only urlopen. Even if Range is ignored, never read beyond the XZ header.
cat > "$tmp/sitecustomize.py" <<'PY'
import io, json, os, urllib.error, urllib.request

class Image(io.BytesIO):
    def read(self, n=-1):
        assert n == 6
        return super().read(n)

def get(req, timeout):
    case = os.environ["SCENARIO"]
    if req.host == "api.github.com":
        if case == "limited":
            raise urllib.error.HTTPError(req.full_url, 403, "", {"X-RateLimit-Remaining": "0"}, None)
        name = "kali-cardputerzero-arm64.img.xz"
        assets = [{"name": name + s, "browser_download_url": "https://example.org/image" + s}
                  for s in ("", ".sha256")]
        return io.BytesIO(json.dumps({"tag_name": "v1", "assets": assets}).encode())
    assert req.full_url == "https://example.org/image"
    assert req.get_header("Range") == "bytes=0-5"
    if case == "blocked":
        raise OSError("offline")
    return Image(b"<html>" if case == "portal" else b"\xfd7zXZ\x00more")

urllib.request.urlopen = get
PY

check_probe() {
    local rc=0 result
    result="$(SCENARIO="$1" "$helper" probe-source)" || rc=$?
    [[ "$rc" == "$2" && "$result" == *"$3"* ]] || {
        echo "Unexpected $1 response ($rc): $result" >&2
        exit 1
    }
}
check_probe ready 0 'REL_TAG=v1'
check_probe limited 75 'rate limited'
check_probe blocked 1 'Download server unreachable'
check_probe portal 1 'invalid image'
echo '[PASS] Local and cached file detection, GitHub and download availability'
