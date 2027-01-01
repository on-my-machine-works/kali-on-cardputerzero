# Source with errexit and pipefail. Only complete release builds have all three stamps.
source "$(dirname "${BASH_SOURCE[0]}")/shell-stage.sh"

development_version() {
    [[ "$1" =~ ^(dev|test|local|nightly|weekly)([.-][a-zA-Z0-9._-]+)?$ ||
       "$1" =~ ^v?[0-9]+\.[0-9]+\.[0-9]+-(dev|test|local)([.-][a-zA-Z0-9._-]+)?$ ]]
}

verify_release_shell() {
    local dir=$1 scripts=$2 version=$3 expected actual
    if [[ ! -f "$dir/.profile" || "$(<"$dir/.profile")" != release ||
          ! -f "$dir/.inputs.sha256" || ! -f "$dir/.payload.sha256" ]]; then
        echo "ERROR: Expected a complete release shell in $dir. Run scripts/build-cz-shell.sh without --fast or --only." >&2
        return 1
    fi
    actual=$(shell_payload_hash "$dir") || return 1
    if [[ "$actual" != "$(<"$dir/.payload.sha256")" ]]; then
        echo "ERROR: Release shell contents changed in $dir. Rebuild the shell." >&2
        return 1
    fi
    python3 "$(dirname "${BASH_SOURCE[0]}")/../ci/check_erratum_843419.py" "$dir" || return 1
    expected=$("$scripts/cz-shell-inputs.sh") || return 1
    if [[ "$expected" != "$(<"$dir/.inputs.sha256")" ]]; then
        if [[ "${CZ_ALLOW_STALE_PREBUILT:-0}" == 1 && -z "${OTA_SIGNING_KEY:-}${OTA_SIGNING_KEY_FILE:-}" ]] &&
            development_version "$version"; then
            echo "WARNING: Using stale release inputs for $version" >&2
            return 0
        fi
        echo "ERROR: Stale shell inputs in $dir. Run scripts/build-cz-shell.sh again." >&2
        return 1
    fi
}
