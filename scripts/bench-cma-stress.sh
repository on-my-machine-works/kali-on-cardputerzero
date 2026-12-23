#!/usr/bin/env bash
# bench-cma-stress.sh - check on the device that the camera, the displays, and the
# hardware video codec fit in CMA and in gpu_mem.
#
# Takes full-size photos (if there is a camera), records and plays back 720p H.264, lists
# the active displays, and looks for failed allocations in dmesg from this run.

set -euo pipefail
umask 077

export PATH="/usr/sbin:/usr/bin:/sbin:/bin${PATH:+:$PATH}"

BURST=2
REQUIRE_CAMERA=0
REQUIRE_PANEL=0
AS_JSON=0

usage() {
    cat <<'EOF'
Usage: bench-cma-stress.sh [--burst N] [--require-camera] [--require-panel] [--json]

Options:
  --burst N          Number of 8MP IMX219 frames to capture when camera is present (default: 2)
  --require-camera   Fail if no CSI camera (IMX219) is detected
  --require-panel    Fail if no 320x170 internal SPI/DSI DRM connector is detected
  --json             Emit a JSON summary line at the end
  -h, --help         Show this help text
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --burst)
            if [[ $# -lt 2 || ! "$2" =~ ^[1-9][0-9]{0,2}$ ]]; then
                echo "bench-cma-stress: --burst requires an integer 1..999" >&2
                exit 64
            fi
            BURST="$2"
            shift 2
            ;;
        --require-camera)
            REQUIRE_CAMERA=1
            shift
            ;;
        --require-panel)
            REQUIRE_PANEL=1
            shift
            ;;
        --json)
            AS_JSON=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "bench-cma-stress: unknown option: $1" >&2
            usage >&2
            exit 64
            ;;
    esac
done

MEMINFO_BEFORE_PATH="${CZ_BENCH_MEMINFO:-/proc/meminfo}"
MEMINFO_AFTER_PATH="${CZ_BENCH_MEMINFO_AFTER:-$MEMINFO_BEFORE_PATH}"
DRM_DIR="${CZ_BENCH_DRM_DIR:-/sys/class/drm}"
V4L_DIR="${CZ_BENCH_V4L_DIR:-/sys/class/video4linux}"
SWAY_SOCK="${CZ_BENCH_SWAY_SOCK:-/run/user/1000/cz-desktop-sway.sock}"

select_tmp_base() {
    local uid_dir
    uid_dir="/run/user/$(id -u)"
    if [[ -n "${CZ_BENCH_TMPDIR:-}" ]]; then
        case "$CZ_BENCH_TMPDIR" in
            /var/tmp|/var/tmp/*)
                echo "bench-cma-stress: /var/tmp is forbidden for transient state" >&2
                exit 1
                ;;
        esac
        printf '%s\n' "$CZ_BENCH_TMPDIR"
        return
    fi
    if [[ -d "$uid_dir" && -w "$uid_dir" ]]; then
        printf '%s\n' "$uid_dir"
    else
        printf '/tmp\n'
    fi
}

TMP_BASE="$(select_tmp_base)"
mkdir -p "$TMP_BASE"
TMP_WORK="$(mktemp -d "${TMP_BASE%/}/cz-cma-stress.XXXXXX")"
chmod 0700 "$TMP_WORK"
trap 'rm -rf "$TMP_WORK"' EXIT INT TERM

failures=()
record_fail() {
    echo "[FAIL] $*" >&2
    failures+=("$*")
}

read_mem_kb() {
    local file="$1" key="$2"
    awk -v k="${key}:" '$1 == k { print $2; found=1; exit } END { if (!found) print 0 }' "$file" 2>/dev/null || echo 0
}

if [[ ! -r "$MEMINFO_BEFORE_PATH" ]]; then
    echo "bench-cma-stress: cannot read $MEMINFO_BEFORE_PATH" >&2
    exit 1
fi

mem_total_kb="$(read_mem_kb "$MEMINFO_BEFORE_PATH" MemTotal)"
mem_avail_before_kb="$(read_mem_kb "$MEMINFO_BEFORE_PATH" MemAvailable)"
cma_total_kb="$(read_mem_kb "$MEMINFO_BEFORE_PATH" CmaTotal)"
cma_free_before_kb="$(read_mem_kb "$MEMINFO_BEFORE_PATH" CmaFree)"

printf "=== CardputerZero VPU/CMA Stress Benchmark ===\n"
printf "Meminfo (before): MemTotal=%d KiB (%d MiB) MemAvailable=%d KiB (%d MiB) CmaTotal=%d KiB (%d MiB) CmaFree=%d KiB (%d MiB)\n" \
    "$mem_total_kb" "$((mem_total_kb / 1024))" \
    "$mem_avail_before_kb" "$((mem_avail_before_kb / 1024))" \
    "$cma_total_kb" "$((cma_total_kb / 1024))" \
    "$cma_free_before_kb" "$((cma_free_before_kb / 1024))"

if (( mem_total_kb <= 0 )); then
    record_fail "MemTotal is missing or zero in $MEMINFO_BEFORE_PATH"
fi
if (( cma_total_kb <= 0 )); then
    record_fail "CmaTotal is missing or zero (expected vc4-kms-v3d,cma-64 pool)"
fi

# Kernel messages up to here are from before this run.
dmesg_since="${CZ_BENCH_DMESG_SINCE:-}"
if [[ -z "$dmesg_since" && -z "${CZ_BENCH_DMESG_FILE:-}${CZ_BENCH_DMESG_CMD:-}" ]]; then
    dmesg_since="$(dmesg 2>/dev/null | sed -n 's/^\[ *\([0-9.]*\)\].*/\1/p' | tail -n 1 || true)"
fi

panel_summary="none"
panel_found=0
panel_mode_ok=0
hdmi_summary="none"

if [[ -d "$DRM_DIR" ]]; then
    for conn_dir in "$DRM_DIR"/card*-*; do
        [[ -d "$conn_dir" && -r "$conn_dir/status" ]] || continue
        conn_name="$(basename "$conn_dir")"
        case "$conn_name" in
            *-Writeback-*) continue ;;
        esac
        st="$(tr -d '[:space:]' < "$conn_dir/status" 2>/dev/null || echo "unknown")"
        en="unknown"
        if [[ -r "$conn_dir/enabled" ]]; then
            en="$(tr -d '[:space:]' < "$conn_dir/enabled" 2>/dev/null || echo "unknown")"
        fi
        first_mode="none"
        all_modes=""
        if [[ -r "$conn_dir/modes" ]]; then
            all_modes="$(tr '\n' ' ' < "$conn_dir/modes" 2>/dev/null || true)"
            first_mode="$(head -n 1 "$conn_dir/modes" 2>/dev/null | tr -d '[:space:]' || true)"
            [[ -n "$first_mode" ]] || first_mode="none"
        fi

        if [[ "$conn_name" == *-HDMI-A-* ]]; then
            hdmi_summary="${conn_name}:${st}(enabled=${en},mode=${first_mode})"
        elif [[ "$conn_name" == *-SPI-* || "$conn_name" == *-DSI-* || "$all_modes" == *320x170* || "$all_modes" == *170x320* ]]; then
            panel_found=1
            panel_summary="${conn_name}:${st}(enabled=${en},mode=${first_mode})"
            if [[ "$all_modes" == *320x170* || "$all_modes" == *170x320* ]]; then
                panel_mode_ok=1
            fi
        fi
    done
fi

sway_state="inactive"
if [[ -n "${CZ_BENCH_SWAY_STATE:-}" ]]; then
    sway_state="$CZ_BENCH_SWAY_STATE"
elif [[ -S "$SWAY_SOCK" ]]; then
    sway_state="active(socket)"
elif command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet cz-desktop.service 2>/dev/null; then
    sway_state="active(service)"
elif pgrep -f 'sway.*sway-config' >/dev/null 2>&1; then
    sway_state="active(proc)"
fi

printf "DRM Panel       : %s\n" "$panel_summary"
printf "DRM HDMI / Sway : %s sway=%s\n" "$hdmi_summary" "$sway_state"

if (( panel_found == 1 && panel_mode_ok == 0 )); then
    record_fail "Internal panel connector ($panel_summary) does not report 320x170 mode"
fi
if (( REQUIRE_PANEL == 1 && panel_found == 0 )); then
    record_fail "Required 320x170 internal SPI/DSI DRM connector not found under $DRM_DIR"
fi

camera_detected=0
if [[ -n "${CZ_BENCH_CAMERA_CMD:-}" ]]; then
    camera_detected=1
elif [[ -d "$V4L_DIR" ]]; then
    for vname in "$V4L_DIR"/*/name; do
        [[ -r "$vname" ]] || continue
        if grep -qiE 'imx219|unicam' "$vname" 2>/dev/null; then
            camera_detected=1
            break
        fi
    done
fi

camera_result="skipped"
if (( camera_detected == 0 )); then
    printf "CSI Camera      : not detected (capture skipped)\n"
    if (( REQUIRE_CAMERA == 1 )); then
        record_fail "Required IMX219 CSI camera was not detected"
    fi
else
    cam_err="$TMP_WORK/camera.err"
    : > "$cam_err"
    chmod 0600 "$cam_err"
    if [[ -n "${CZ_BENCH_CAMERA_CMD:-}" ]]; then
        if CZ_BENCH_TMP_WORK="$TMP_WORK" CZ_BENCH_BURST="$BURST" bash -c "$CZ_BENCH_CAMERA_CMD" >"$TMP_WORK/camera.out" 2>"$cam_err"; then
            camera_result="ok(custom:${BURST})"
            printf "CSI Camera      : PASS (%s)\n" "$camera_result"
        else
            camera_result="failed(custom)"
            record_fail "Camera stress command failed: $(tail -n 3 "$cam_err" | tr '\n' ' ')"
        fi
    elif command -v rpicam-still >/dev/null 2>&1; then
        cam_ok=1
        for (( i = 1; i <= BURST; i++ )); do
            out_jpg="$TMP_WORK/imx219_${i}.jpg"
            if ! rpicam-still -n --immediate --timeout 2000 --width 3280 --height 2464 -o "$out_jpg" >>"$TMP_WORK/camera.out" 2>>"$cam_err" || [[ ! -s "$out_jpg" ]]; then
                cam_ok=0
                rm -f "$out_jpg"
                break
            fi
            rm -f "$out_jpg"
        done
        if (( cam_ok == 1 )) && command -v cz-qr-scan >/dev/null 2>&1; then
            out_pgm="$TMP_WORK/imx219_qr.pgm"
            if ! cz-qr-scan --hi-res --out "$out_pgm" --burst 1 --stats >>"$TMP_WORK/camera.out" 2>>"$cam_err" || [[ ! -s "$out_pgm" ]]; then
                cam_ok=0
            fi
            rm -f "$out_pgm"
        fi
        if (( cam_ok == 1 )); then
            camera_result="ok(rpicam-still:3280x2464x${BURST})"
            printf "CSI Camera      : PASS (%s)\n" "$camera_result"
        else
            camera_result="failed(rpicam-still)"
            record_fail "8MP IMX219 capture failed: $(tail -n 3 "$cam_err" | tr '\n' ' ')"
        fi
    elif command -v cz-qr-scan >/dev/null 2>&1; then
        out_pgm="$TMP_WORK/imx219_qr.pgm"
        if cz-qr-scan --hi-res --out "$out_pgm" --burst "$BURST" --stats >"$TMP_WORK/camera.out" 2>"$cam_err" && [[ -s "$out_pgm" ]]; then
            rm -f "$out_pgm"
            camera_result="ok(cz-qr-scan:hi-res-burst-${BURST})"
            printf "CSI Camera      : PASS (%s)\n" "$camera_result"
        else
            rm -f "$out_pgm"
            camera_result="failed(cz-qr-scan)"
            record_fail "8MP cz-qr-scan --hi-res capture failed: $(tail -n 3 "$cam_err" | tr '\n' ' ')"
        fi
    else
        camera_result="failed(missing-tool)"
        record_fail "IMX219 detected in V4L2 but neither rpicam-still nor cz-qr-scan is installed"
    fi
fi

# The codec works in gpu_mem, which the camera and the displays hardly use.
codec_result="skipped"
codec_detected=0
if [[ -n "${CZ_BENCH_CODEC_CMD:-}" ]]; then
    codec_detected=1
elif command -v ffmpeg >/dev/null 2>&1 && grep -qsx 'bcm2835-codec-encode' "$V4L_DIR"/*/name; then
    codec_detected=1
fi

codec_step() {
    local name="$1" rc=0
    shift
    timeout -k 2 20 "$@" </dev/null >/dev/null 2>"$TMP_WORK/codec.err" || rc=$?
    (( rc == 0 )) && return 0
    codec_result="failed(${name})"
    if (( rc == 124 || rc == 137 )); then
        record_fail "720p H.264 ${name} hung; restart the device before you use the codec again"
    else
        record_fail "720p H.264 ${name} failed: $(tail -n 3 "$TMP_WORK/codec.err" | tr '\n' ' ')"
    fi
    return 1
}

if (( codec_detected == 0 )); then
    printf "Video codec     : not detected (test skipped)\n"
elif [[ -n "${CZ_BENCH_CODEC_CMD:-}" ]]; then
    codec_step "test" bash -c "$CZ_BENCH_CODEC_CMD" && codec_result="ok(custom)"
else
    clip="$TMP_WORK/codec.mp4"
    if codec_step "recording" ffmpeg -v error -f lavfi -i testsrc2=s=1280x720:r=30:d=1 \
            -pix_fmt yuv420p -c:v h264_v4l2m2m -b:v 4M "$clip" \
        && codec_step "playback" ffmpeg -v error -c:v h264_v4l2m2m -i "$clip" -f null -; then
        codec_result="ok(h264:1280x720)"
    fi
    rm -f "$clip"
fi
if [[ "$codec_result" == ok* ]]; then
    printf "Video codec     : PASS (%s)\n" "$codec_result"
fi

mem_avail_after_kb="$(read_mem_kb "$MEMINFO_AFTER_PATH" MemAvailable)"
cma_free_after_kb="$(read_mem_kb "$MEMINFO_AFTER_PATH" CmaFree)"
cma_delta_kb="$((cma_free_after_kb - cma_free_before_kb))"

printf "Meminfo (after) : MemAvailable=%d KiB (%d MiB) CmaFree=%d KiB (%d MiB) delta=%+d KiB\n" \
    "$mem_avail_after_kb" "$((mem_avail_after_kb / 1024))" \
    "$cma_free_after_kb" "$((cma_free_after_kb / 1024))" \
    "$cma_delta_kb"

dmesg_log="$TMP_WORK/dmesg.log"
: > "$dmesg_log"
chmod 0600 "$dmesg_log"
dmesg_readable=0
if [[ -n "${CZ_BENCH_DMESG_FILE:-}" ]]; then
    if [[ -r "$CZ_BENCH_DMESG_FILE" ]]; then
        cat "$CZ_BENCH_DMESG_FILE" > "$dmesg_log"
        dmesg_readable=1
    else
        record_fail "Cannot read CZ_BENCH_DMESG_FILE: $CZ_BENCH_DMESG_FILE"
    fi
elif [[ -n "${CZ_BENCH_DMESG_CMD:-}" ]]; then
    if bash -c "$CZ_BENCH_DMESG_CMD" > "$dmesg_log" 2>/dev/null; then
        dmesg_readable=1
    else
        record_fail "CZ_BENCH_DMESG_CMD failed"
    fi
elif dmesg > "$dmesg_log" 2>/dev/null; then
    dmesg_readable=1
elif command -v journalctl >/dev/null 2>&1 && journalctl -k --no-pager -n 2000 > "$dmesg_log" 2>/dev/null; then
    dmesg_readable=1
fi

if [[ -n "$dmesg_since" ]]; then
    awk -v since="$dmesg_since" '
        match($0, /^\[ *[0-9.]+\]/) { new = substr($0, 2, RLENGTH - 2) + 0 > since + 0 }
        new' "$dmesg_log" > "$TMP_WORK/dmesg.new"
    mv "$TMP_WORK/dmesg.new" "$dmesg_log"
fi

# The camera and the codec ask again when CMA is short for a moment, so their failed
# allocations count only when a test above failed. The displays do not ask again.
dmesg_hits=0
if (( dmesg_readable == 1 )); then
    fail_re='(page allocation failure|out of memory|cma:.*(fail|err|busy|unable|exhaust|cannot|no space|enomem|-12([^0-9]|$))|(cma_alloc|alloc_contig_range|dma.alloc).*(fail|err|busy)|(vc4|v3d|unicam|imx219|dma_heap|vidbuf).*((alloc|cma|dma|gem|bo|buf|mem|contig|frame|page).*(fail|err|enomem|exhaust|unable|cannot)|out of memory|enomem|-12([^0-9]|$))|failed to allocate.*cma|cma.*allocation failed)'
    hits_file="$TMP_WORK/dmesg.hits"
    if grep -v 'Modules linked in:' "$dmesg_log" | grep -iE "$fail_re" > "$hits_file"; then
        dmesg_hits="$(wc -l < "$hits_file" | tr -d '[:space:]')"
        if (( ${#failures[@]} > 0 )) || grep -qE '^\[[^]]*\] (\[drm:)?(vc4|v3d)' "$hits_file"; then
            printf "Kernel dmesg    : FAIL (%s allocation error line(s))\n" "$dmesg_hits"
            head -n 10 "$hits_file" >&2
            record_fail "Kernel dmesg contains ${dmesg_hits} CMA/VC4/Unicam allocation failure(s)"
        else
            printf "Kernel dmesg    : PASS (%s failed allocation(s), all retried)\n" "$dmesg_hits"
        fi
    else
        printf "Kernel dmesg    : PASS (0 CMA/VC4/Unicam allocation failures)\n"
    fi
else
    printf "Kernel dmesg    : WARN (dmesg restricted; run with sudo for ring-buffer scan)\n"
fi

status_word="pass"
if (( ${#failures[@]} > 0 )); then
    status_word="fail"
fi

if (( AS_JSON == 1 )); then
    printf '{"status":"%s","mem_total_kb":%d,"mem_available_before_kb":%d,"mem_available_after_kb":%d,"cma_total_kb":%d,"cma_free_before_kb":%d,"cma_free_after_kb":%d,"panel":"%s","hdmi":"%s","sway":"%s","camera":"%s","codec":"%s","dmesg_failures":%d}\n' \
        "$status_word" "$mem_total_kb" "$mem_avail_before_kb" "$mem_avail_after_kb" \
        "$cma_total_kb" "$cma_free_before_kb" "$cma_free_after_kb" \
        "$panel_summary" "$hdmi_summary" "$sway_state" "$camera_result" "$codec_result" "$dmesg_hits"
fi

if (( ${#failures[@]} > 0 )); then
    printf "[FAIL] %d check(s) failed.\n" "${#failures[@]}" >&2
    exit 1
fi

printf "[OK] VPU/CMA stress benchmark passed.\n"
exit 0
