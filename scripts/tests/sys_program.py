"""The system tools as links to one debug build of cz-sys, like on the device."""
import functools
import json
import os
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LINKS = tempfile.TemporaryDirectory()


@functools.cache
def cz_sys() -> Path:
    """The program that `CZ_SYS_BIN` names, or a new debug build that can fail on demand."""
    if named := os.environ.get("CZ_SYS_BIN"):
        return Path(named).absolute()
    messages = subprocess.run(
        ["cargo", "build", "--manifest-path", "deck/Cargo.toml", "-p", "cz-sys", "--features", "test-faults",
         "--locked", "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True).stdout
    return Path(next(path for line in messages.splitlines() if (path := json.loads(line).get("executable"))))


@functools.cache
def tool(name: str) -> str:
    link = Path(LINKS.name, name)
    link.symlink_to(cz_sys())
    return str(link)
