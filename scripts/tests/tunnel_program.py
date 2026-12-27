import functools
import json
import os
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LINKS = tempfile.TemporaryDirectory()


@functools.cache
def cz_tunnel() -> str:
    """The program that `CZ_TUNNEL_BIN` names, or a new debug build that can fail on demand."""
    if named := os.environ.get("CZ_TUNNEL_BIN"):
        return str(Path(named).absolute())
    messages = subprocess.run(
        ["cargo", "build", "--manifest-path", "deck/Cargo.toml", "-p", "cz-sys", "--features", "test-faults",
         "--locked", "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True).stdout
    link = Path(LINKS.name, "cz-tunnel")
    link.symlink_to(next(path for line in messages.splitlines() if (path := json.loads(line).get("executable"))))
    return str(link)
