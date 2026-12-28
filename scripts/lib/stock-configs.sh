#!/usr/bin/env bash
# Gives the table of known config files to the scripts that go to a device. cz-ota has the same
# table built in.

STOCK_CONFIGS_FROM="$(dirname "${BASH_SOURCE[0]}")/known-stock-conffiles.tsv"

# The table as Python code.
stock_configs_py() {
    awk -F'\t' '
        /^#/ { next }
        NF != 2 || $1 !~ /^etc\/[A-Za-z0-9._\/-]+$/ || $2 !~ /^[0-9a-f]+$/ || length($2) != 64 { exit bad = 1 }
        !($1 in hashes) { paths[++n] = $1 }
        { hashes[$1] = hashes[$1] "        \"" $2 "\",\n" }
        END {
            if (bad || !n) exit 1
            print "KNOWN_STOCK_SHA256 = dict(("
            for (i = 1; i <= n; i++) printf "    (\"%s\", {\n%s    }),\n", paths[i], hashes[paths[i]]
            print "))"
        }' "$STOCK_CONFIGS_FROM"
}

# Copies its input, with the table in place of the line @KNOWN_STOCK_SHA256@.
fill_stock_configs() {
    local table text mark=$'\n@KNOWN_STOCK_SHA256@\n'
    text="$(cat)"
    if ! table="$(stock_configs_py)" || [[ "$text" != *"$mark"* || "${text/"$mark"/}" == *"$mark"* ]]; then
        echo "ERROR: cannot fill in KNOWN_STOCK_SHA256 from $STOCK_CONFIGS_FROM" >&2
        return 1
    fi
    printf '%s\n' "${text/"$mark"/$'\n'"$table"$'\n'}"
}
