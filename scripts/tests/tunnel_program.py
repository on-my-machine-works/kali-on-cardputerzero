import functools
import json
import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


@functools.cache
def cz_tunnel() -> str:
    """The program that `CZ_TUNNEL_BIN` names, or a new debug build that can fail on demand."""
    if named := os.environ.get("CZ_TUNNEL_BIN"):
        return str(Path(named).absolute())
    messages = subprocess.run(
        ["cargo", "build", "--manifest-path", "deck/Cargo.toml", "-p", "cz-tunnel", "--features", "test-faults",
         "--locked", "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True).stdout
    return next(path for line in messages.splitlines() if (path := json.loads(line).get("executable")))
