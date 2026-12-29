"""A folder that cz-ota takes for the device, with stand-ins for the programs of the system."""
import hashlib
import io
import json
import os
import subprocess
import tarfile
import tempfile
from pathlib import Path

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

# Each writes its call to the log. systemd-run starts the real cz-ota and waits, like the unit.
PROGRAMS = {
    "systemctl": """case "$*" in
  *is-active*czctl.service) [ -e "$DEVICE/shell-is-on" ] ;;
  *is-active*) exit 3 ;;
  "restart czctl.service") [ ! -e "$DEVICE/shell-breaks" ] || rm -f "$DEVICE/shell-breaks" "$DEVICE/shell-is-on" ;;
esac""",
    "systemd-run": """[ ! -e "$DEVICE/unit-says" ] || { cat "$DEVICE/unit-says" > "$CZ_OTA_ROOT/run/cz-ota-commit.status"; exit 1; }
for last; do :; done
exec "$CZ_OTA" "$last" """,
    "nft": "exit 1",
    "vcgencmd": "echo gpu=48M",
    "cz-board": 'echo "Reboot Pending : no"',
    # Without the owner, which only root can set.
    "runuser": 'shift 3; exec "$@"',
    **{name: ":" for name in ("udevadm", "depmod", "systemd-tmpfiles")},
}
COMMIT_LOG = ("systemctl", "postinstall")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class Device:
    def __init__(self, test):
        tmp = tempfile.TemporaryDirectory()
        test.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name)
        self.root = self.base / "root"
        self.state = self.root / "var/lib/cz-ota"
        self.bin = self.base / "bin"
        self.log_file = self.base / "log"
        for folder in (self.bin, self.state / "rollback", self.root / "run", self.root / "etc",
                       self.root / "var/cache/cz-ota", self.root / "boot/firmware", self.root / "home/kali"):
            folder.mkdir(parents=True)
        for name, body in PROGRAMS.items():
            self.program(name, f'echo "{name} $*" >> "$LOG"\n{body}')
        self.env = {
            **{key: value for key, value in os.environ.items() if not key.startswith("CZ_OTA_")},
            "PATH": f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin",
            "HOME": str(self.base),
            "LOG": str(self.log_file),
            "DEVICE": str(self.base),
            "CZ_OTA": tool("cz-ota"),
            "CZ_OTA_ROOT": str(self.root),
        }
        self.write("etc/cz-release", b'CZ_VERSION="v1"\nCZ_BUILD_NUM="100"\nCZ_COMMIT="aaaaaaaaaa"\n')

    def program(self, name: str, body: str):
        path = self.bin / name
        path.write_text(f"#!/bin/sh\n{body}\n")
        path.chmod(0o755)

    def write(self, rel: str, data: bytes, mode: int = 0o644) -> Path:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        path.chmod(mode)
        return path

    def read(self, rel: str) -> bytes:
        return (self.root / rel).read_bytes()

    def run(self, *args: str, **env: str) -> subprocess.CompletedProcess:
        return subprocess.run([self.env["CZ_OTA"], *args], env={**self.env, **env}, stdin=subprocess.DEVNULL,
                              capture_output=True, text=True)

    def ok(self, *args: str, **env: str) -> str:
        done = self.run(*args, **env)
        assert done.returncode == 0, f"cz-ota {args}: {done.returncode}\n{done.stdout}{done.stderr}"
        return done.stdout

    def log(self) -> list[str]:
        """What the stand-ins were called with since the last time."""
        lines = self.log_file.read_text().splitlines() if self.log_file.exists() else []
        self.log_file.unlink(missing_ok=True)
        return lines

    def bundle(self, files: dict[str, bytes | tuple[bytes, int]], links: dict[str, str] | None = None,
               with_hashes: bool = True, name: str = "update.tar.gz") -> Path:
        """An archive with its two lists first and its links last, like build-ota-bundle.sh makes it."""
        entries, hashes = [], []
        for rel, data in files.items():
            if not isinstance(data, tuple):
                data = (data, 0o755 if data.startswith(b"#!") else 0o644)
            body, mode = data
            entries.append((rel, body, mode, None))
            hashes.append(f"f\t{mode:04o}\t{sha256(body)}\t{rel}\n")
        for rel, to in (links or {}).items():
            entries.append((rel, b"", 0o777, to))
            hashes.append(f"l\t0777\t{sha256(to.encode())}\t{rel}\n")
        lists = [("FILEHASH.txt", "".join(hashes).encode(), 0o644, None)] * with_hashes
        lists.append(("FILELIST.txt", "".join(f"{entry[0]}\n" for entry in entries).encode(), 0o644, None))
        path = self.base / name
        kind = {".gz": "gz", ".xz": "xz"}.get(path.suffix, "")
        with tarfile.open(path, f"w:{kind}") as tar:
            for rel, body, mode, to in lists + entries:
                info = tarfile.TarInfo(f"./{rel}")
                info.size, info.mode, info.mtime = len(body), mode, 1_700_000_000
                if to is not None:
                    info.type, info.linkname = tarfile.SYMTYPE, to
                tar.addfile(info, io.BytesIO(body))
        return path

    def install(self, files, links=None, with_hashes=True, full=False, **env: str) -> tuple[int, int]:
        """Updates, and gives the number of files that were written and that the update has."""
        path = self.bundle(files, links, with_hashes)
        out = self.ok("install", str(path), "--allow-unsigned", CZ_OTA_FULL=str(int(full)), **env)
        line = next(line for line in out.splitlines() if line.endswith("files changed")).split()
        return int(line[1]), int(line[3])

    def status(self) -> dict:
        return json.loads(self.ok("status", "--json"))

    def backup(self) -> tuple[list[str], list[str]]:
        """What the backup has, and what a rollback removes."""
        with tarfile.open(self.state / "rollback/prev.tar.gz") as tar:
            lists = [tar.extractfile(name).read().decode().splitlines() for name in ("FILELIST.present", "NEWLY_ADDED.list")]
            names = [n for n in tar.getnames() if n not in ("FILELIST.present", "NEWLY_ADDED.list", "ADDED.files", "PREV_INSTALLED.files")]
        assert names == lists[0], (names, lists[0])
        return lists[0], lists[1]

    def snapshot(self) -> dict[str, bytes | str]:
        """Every file but the ones of cz-ota itself."""
        out = {}
        for path in sorted(self.root.rglob("*")):
            rel = str(path.relative_to(self.root))
            if rel.startswith(("var/lib/cz-ota/", "var/cache/cz-ota/", "run/")):
                continue
            if path.is_symlink():
                out[rel] = f"-> {os.readlink(path)}"
            elif path.is_file():
                out[rel] = path.read_bytes()
        return out
