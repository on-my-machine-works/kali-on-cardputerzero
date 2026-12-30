# Linux uptime in centiseconds includes I/O and is immune to wall clock adjustments.
read -r stage_started _ < /proc/uptime
timing() {
    local now
    read -r now _ < /proc/uptime
    printf '[timing] %s %d ms\n' "$1" "$(( (10#${now/./} - 10#${stage_started/./}) * 10 ))" >&2
    stage_started=$now
}
