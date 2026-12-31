"""Read the released Net Map schema without letting SQLite touch the original files."""
import json
import os
import resource
import sqlite3
import stat
import sys
import tempfile
import time
from pathlib import Path

source = Path(sys.argv[1])
limit = int(sys.argv[2])
resource.setrlimit(resource.RLIMIT_AS, (128 << 20, 128 << 20))
resource.setrlimit(resource.RLIMIT_CPU, (2, 2))
os.umask(0o077)


def copy_to_ram(target, suffix):
    path = source.with_name(source.name + suffix)
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        if suffix:
            return
        raise
    with os.fdopen(fd, "rb") as f:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
            raise ValueError("invalid legacy history")
        data = f.read(limit + 1)
        if len(data) != info.st_size:
            raise ValueError("history changed")
        target.with_name(target.name + suffix).write_bytes(data)


# WAL recovery can create a shared-memory sidecar even on a read-only connection.
with tempfile.TemporaryDirectory(dir="/dev/shm") as tmp:
    db = Path(tmp, "netmap.db")
    copy_to_ram(db, "")
    copy_to_ram(db, "-wal")
    conn = sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0)
    conn.execute("PRAGMA trusted_schema=OFF")
    conn.execute("PRAGMA temp_store=MEMORY")
    deadline = time.monotonic() + 1.5
    conn.set_progress_handler(lambda: time.monotonic() > deadline, 10000)
    scans = []
    for scan, cidr, preset, ts, command in conn.execute(
        "SELECT id, network_cidr, preset, timestamp, command FROM scans ORDER BY id"
    ):
        if len(scans) >= 4096 or not 0 < scan < (1 << 62):
            raise ValueError("invalid scan history")
        hosts = []
        for ip, mac, vendor, hostname, ports in conn.execute(
            "SELECT host_ip, mac, vendor, hostname, open_ports_json FROM hosts WHERE scan_id=?", (scan,)
        ):
            hosts.append(dict(ip=ip, mac=mac, vendor=vendor, hostname=hostname, ports=json.loads(ports)))
        meta = dict(id=scan, cidr=cidr, preset=preset, timestamp=ts, command=command, hosts_up=len(hosts))
        scans.append(dict(meta=meta, hosts=hosts))
    conn.close()
    output = json.dumps(scans, separators=(",", ":")).encode()
    if len(output) > limit:
        raise ValueError("history too large")
    sys.stdout.buffer.write(output)
