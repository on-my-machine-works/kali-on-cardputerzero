"""The half of deploy-live.sh that finds and replaces what changed on the device.

deploy-live.sh copies this file to the device, next to `manifest`. That lists all that the device
must have, with four tab-separated fields on each line:

    f MODE SHA256 PATH      a file. When the device needs it, it comes as files/PATH.
    l - TARGET PATH         a link
    d - - PATH              a folder with only the files of this list
    s - SHA256 NAME         a step of _deploy_remote.sh, with the hash of all that it uses
    p - VERSION PACKAGE     the launcher package of M5

`list` runs on the build machine, `probe` as the login user, the rest as root.
"""

import contextlib
import hashlib
import os
import shutil
import stat
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = Path(os.environ.get("CZ_DEPLOY_ROOT") or "/")
FILES = HERE / "files"
# One file for each finished step: the hash of what it used, then its results, as in the manifest.
RECORDS = ROOT / "var/lib/cz-ota/live"
LAUNCHER = "usr/share/APPLaunch"
# Files of the launcher that old releases of ours moved to /usr/lib/cz-kali. Installing it again
# brings them back.
MOVED_BY_US = {
    "bin/M5CardputerZero-APPLaunch": "M5CardputerZero-APPLaunch.m5",
    "applications/zclaw.desktop": "zclaw.desktop.disabled",
    "bin/ZClaw": "ZClaw.disabled",
    "preinstalled-desktop-apps.tsv": "preinstalled-desktop-apps.tsv.disabled",
    "share/images/logo_lcd.png": "logo_lcd.png.m5",
    "share/images/lockscreen.png": "lockscreen.png.m5",
}


def sha256(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def entries(path, base):
    """The manifest lines of a file, or of all files and links in a folder."""
    found = path.rglob("*") if path.is_dir() and not path.is_symlink() else [path]
    for path in sorted(p for p in found if p.is_symlink() or not p.is_dir()):
        if path.is_symlink():
            fields = "l", "-", os.readlink(path)
        else:
            fields = "f", f"{stat.S_IMODE(path.stat().st_mode):04o}", sha256(path)
        yield "\t".join((*fields, str(path.relative_to(base))))


def masked(path):
    """The user turned this unit off for good, with `systemctl mask`."""
    return path.is_symlink() and os.readlink(path) == "/dev/null"


def manifest(*kinds):
    for line in (HERE / "manifest").read_text().splitlines():
        kind, mode, value, path = line.split("\t")
        if kind not in kinds:
            continue
        # Drivers load only in the kernel that they were built for.
        if path.startswith("usr/lib/modules/") and path.split("/")[3] != os.uname().release:
            continue
        if path.startswith("etc/systemd/") and masked(ROOT / path):
            continue
        yield kind, mode, value, path


def current(item):
    kind, _, value, path = item
    path = ROOT / path
    try:
        if kind == "l":
            return path.is_symlink() and os.readlink(path) == value
        return stat.S_ISREG(path.lstat().st_mode) and sha256(path) == value
    except OSError:
        return False


def has_owner_and_mode(path, mode):
    info = path.lstat()
    return (info.st_uid, info.st_gid, stat.S_IMODE(info.st_mode)) == (os.geteuid(), os.getegid(), int(mode, 8))


def set_owner_and_mode(path, mode):
    if not has_owner_and_mode(path, mode):
        os.chown(path, os.geteuid(), os.getegid())
        path.chmod(int(mode, 8))


def step_done(name, inputs, pool):
    try:
        first, *results = (RECORDS / name).read_text().splitlines()
    except (OSError, ValueError):
        return False
    return first == inputs and bool(results) and all(pool.map(current, [line.split("\t") for line in results]))


def record(name, *paths):
    """Notes that a step is done. The next run repeats it when its input or a result differs."""
    inputs, = (value for _, _, value, step in manifest("s") if step == name)
    results = [line for path in paths for line in entries(ROOT / path.lstrip("/"), ROOT)]
    with replacing(RECORDS / name) as new:
        new.write_text("\n".join([inputs, *results, ""]))


def launcher_done(version):
    query = ["dpkg-query", "-W", "-f=${Version}", "applaunch"]
    installed = subprocess.run(query, capture_output=True, text=True).stdout
    if subprocess.run(["dpkg", "--compare-versions", installed, "lt", version]).returncode == 0:
        return False
    if installed != version:
        return True
    diverted = (ROOT / "var/lib/dpkg/diversions").read_text().splitlines()
    return (ROOT / LAUNCHER / "applications/zclaw.desktop").is_file() and not any(
        f"/{LAUNCHER}/{name}" in diverted or (ROOT / "usr/lib/cz-kali" / moved).exists()
        for name, moved in MOVED_BY_US.items())


def probe(full):
    """Prints the files that the device needs, and the steps that it has to run."""
    with ThreadPoolExecutor(os.cpu_count()) as pool:
        files = list(manifest("f"))
        for item, same in zip(files, pool.map(current, files)):
            if full or not same:
                print(f"files/{item[3]}")
        for kind, _, value, name in manifest("s", "p"):
            if full or not (launcher_done(value) if kind == "p" else step_done(name, value, pool)):
                print(f"step:{name}")


def find_changes(full):
    """The files and links to place, and what else is in the folders that are only ours."""
    files, links, extra = [], [], []
    for item in manifest("f", "l"):
        path = item[3]
        if item[0] == "l":
            if full or not current(item):
                links.append(item)
        elif (FILES / path).is_file():
            if full or not current(item):
                files.append(item)
        elif not (ROOT / path).is_file():
            sys.exit(f"/{path} is gone since the check. Run the deployment again.")
    wanted = {ROOT / path for *_, path in manifest("f", "l")}
    for *_, folder in manifest("d"):
        extra += (p for p in (ROOT / folder).rglob("*") if (p.is_symlink() or not p.is_dir()) and p not in wanted)
    return files, links, extra


@contextlib.contextmanager
def replacing(path):
    """A name next to the path. It takes the place of the path at the end, in one step."""
    path.parent.mkdir(parents=True, exist_ok=True)
    new = path.with_name(f".{path.name}.new")
    new.unlink(missing_ok=True)
    try:
        yield new
        os.replace(new, path)
    finally:
        new.unlink(missing_ok=True)


def place(full):
    files, links, extra = find_changes(full)
    # The links come last: the kernel can start cz-vault, a link, at any moment.
    for _, mode, _, path in files:
        with replacing(ROOT / path) as new:
            shutil.copyfile(FILES / path, new)
            set_owner_and_mode(new, mode)
    for _, mode, _, path in manifest("f"):
        set_owner_and_mode(ROOT / path, mode)
    for _, _, target, path in links:
        with replacing(ROOT / path) as new:
            new.symlink_to(target)
    for path in extra:
        path.unlink()
        # The apps menu would show an empty folder. This stops at the first one that is in use.
        with contextlib.suppress(OSError):
            for folder in path.parents:
                folder.rmdir()


def main():
    command, *args = sys.argv[1:]
    if command == "list":
        for line in entries(Path(args[0]), Path(args[0])):
            print(line)
    elif command == "record":
        record(*args)
    elif command == "changed":
        files, links, extra = find_changes(full=False)
        paths = {path for *_, path in files + links} | {str(p.relative_to(ROOT)) for p in extra}
        paths |= {path for _, mode, _, path in manifest("f") if path not in paths and not has_owner_and_mode(ROOT / path, mode)}
        for path in sorted(paths):
            print(path)
    else:
        {"probe": probe, "place": place}[command]("--full" in args)


if __name__ == "__main__":
    main()
