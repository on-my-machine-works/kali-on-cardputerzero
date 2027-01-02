#!/usr/bin/env bash
# The app asks the session to keep the screen on while a job runs, and only
# then. Uses a private session bus with a stand-in screen saver service.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if ! command -v dbus-run-session >/dev/null || ! python3 -c 'import dbus, gi' 2>/dev/null; then
    echo "[SKIP] needs dbus-run-session, python3-dbus and python3-gi"
    [[ -z "${CI:-}" ]] # CI must not skip this test.
    exit
fi
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
export tmp

cat > "$tmp/test.c" <<'C'
#define main app_main
#include "kali-cyberdeck-installer.c"
#undef main
int main(int argc, char **argv)
{
    static struct app_state st;
    st.job_out_fd = -1;
    st.probe.sudo_nopasswd = 1;
    st.pending_action = ACT_BOOT_KALI;
    if (start_privileged_job(&st, NULL) != 0) return 1;
    usleep(300000);
    if (argc > 1 && strcmp(argv[1], "cancel") == 0) cancel_job(&st);
    while (st.job_pid > 0) { poll_job(&st); usleep(20000); }
    usleep(300000);
    puts("exit");
    return 0;
}
C
mkdir "$tmp/bin"
printf '#!/bin/sh\nexec sleep 1\n' > "$tmp/bin/sudo"
printf '#!/bin/sh\nexec sleep 1\n' > "$tmp/helper"
chmod +x "$tmp/bin/sudo" "$tmp/helper"
"${CC:-cc}" -O2 -DKCI_VERSION='"test"' -I"$ROOT/include" -I"$ROOT/src" \
    "$tmp/test.c" -o "$tmp/test"

cat > "$tmp/service.py" <<'PY'
import sys
import dbus, dbus.mainloop.glib, dbus.service
from gi.repository import GLib
dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
bus = dbus.SessionBus()
NAME = "org.freedesktop.ScreenSaver"
def say(text):
    print(text, flush=True)
class Saver(dbus.service.Object):
    @dbus.service.method(NAME, in_signature="ss", out_signature="u", sender_keyword="who")
    def Inhibit(self, app, reason, who=None):
        say("hold " + app)
        bus.watch_name_owner(who, lambda owner: owner or say("release"))
        return dbus.UInt32(1)
name = dbus.service.BusName(NAME, bus)
saver = Saver(bus, "/org/freedesktop/ScreenSaver")
say("ready")
GLib.MainLoop().run()
PY

export PATH="$tmp/bin:$PATH" KCI_HELPER_BIN="$tmp/helper"
for how in finish cancel; do
    export how
    : > "$tmp/log"
    timeout 20 dbus-run-session -- bash -c '
        python3 "$tmp/service.py" >> "$tmp/log" & svc=$!
        for _ in $(seq 50); do grep -q ready "$tmp/log" && break; sleep 0.1; done
        "$tmp/test" "$how" >> "$tmp/log"
        kill $svc'
    # The release must come with the end of the job, before the app exits.
    mapfile -t got < "$tmp/log"
    [[ "${got[*]}" == "ready hold kali-cyberdeck-installer release exit" ]] || { cat "$tmp/log"; exit 1; }
done
echo "[PASS] screen kept on during a job, released when it finishes or is cancelled"

env -u DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR="$tmp" timeout 20 "$tmp/test" | grep -qx exit
timeout 20 dbus-run-session -- "$tmp/test" | grep -qx exit
echo "[PASS] hosts without the service are unaffected"
