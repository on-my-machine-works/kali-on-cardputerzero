#!/usr/bin/env python3
"""
sync-flipctl.py — Full-tree 3-way upstream synchronizer & verifier for `shell/`
against `flipperdevices/flipctl-slint`.

Design principles:
  1. Never cherry-pick/skip individual commits inside `crates/flipper-ui`,
     `crates/flipper-tokens`, or `crates/flipctl-app`: merges the whole synced
     subtree `(upstream@locked_sha -> local shell/ <- upstream@target_sha)` via
     true Git 3-way file merge so shared types, Slint components, and IPC wire
     formats (`GET /status`, `POST /leave`, etc.) never drift.
  2. Excludes only standalone Flipper One boot-menu modules (`boot.rs`,
     `boot_menu.rs`, `boot.slint`) and `256x144`-hardcoded pixel-golden PNG tests
     recorded in `upstream.lock.json["flipctl"]["excluded_paths"]`.
  3. Enforces token-key superset invariants on `shell/crates/flipper-ui/tokens.toml`
     (retaining CardputerZero `320x170` geometry & Kali Dark / OG Flipper / Mono
     palettes while guaranteeing every new upstream token key is present).

Usage:
  ./scripts/sync-flipctl.py status [--no-fetch] [--target <ref>]
  ./scripts/sync-flipctl.py sync   [--no-fetch] [--target <ref>]
  ./scripts/sync-flipctl.py verify [--target <ref>] [--build-arm64] [--stamp]
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib


REPO_ROOT = Path(__file__).resolve().parent.parent
LOCK_PATH = REPO_ROOT / "upstream.lock.json"
SHELL_DIR = REPO_ROOT / "shell"
CACHE_GIT = REPO_ROOT / "cache" / "flipctl-slint.git"


def load_lock() -> dict:
    with open(LOCK_PATH, "r", encoding="utf-8") as f:
        return json.load(f)


def save_lock(data: dict) -> None:
    with open(LOCK_PATH, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=2)
        f.write("\n")


def git_up(*args: str, binary: bool = False) -> str | bytes:
    out = subprocess.check_output(["git", "--git-dir", str(CACHE_GIT), *args])
    return out if binary else out.decode("utf-8", "replace")


def ensure_upstream_mirror(repo: str, branch: str, do_fetch: bool) -> None:
    url = f"https://github.com/{repo}.git"
    if not (CACHE_GIT / "HEAD").exists():
        CACHE_GIT.parent.mkdir(parents=True, exist_ok=True)
        subprocess.check_call(["git", "clone", "--bare", url, str(CACHE_GIT)])
    elif do_fetch:
        subprocess.check_call(
            ["git", "--git-dir", str(CACHE_GIT), "fetch", "--prune", url, f"+refs/heads/{branch}:refs/heads/{branch}"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )


def is_synced_path(rel: str, prefixes: list[str], excluded: list[str]) -> bool:
    if not any(rel.startswith(p) for p in prefixes):
        return False
    for ex in excluded:
        if ex.endswith("/") and rel.startswith(ex):
            return False
        if rel == ex:
            return False
    return True


def blob_exists(rev: str, path: str) -> bool:
    rc = subprocess.call(
        ["git", "--git-dir", str(CACHE_GIT), "cat-file", "-e", f"{rev}:{path}"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return rc == 0


def read_blob(rev: str, path: str) -> bytes:
    return git_up("show", f"{rev}:{path}", binary=True)  # type: ignore[return-value]


def check_tokens_superset(target_sha: str) -> list[str]:
    up_raw = read_blob(target_sha, "crates/flipper-ui/tokens.toml").decode("utf-8")
    up_tok = tomllib.loads(up_raw)
    loc_tok = tomllib.loads((SHELL_DIR / "crates/flipper-ui/tokens.toml").read_text(encoding="utf-8"))

    missing: list[str] = []
    for section, up_sec in up_tok.items():
        if not isinstance(up_sec, dict):
            continue
        loc_sec = loc_tok.get(section, {})
        for k, v in up_sec.items():
            if isinstance(v, dict):
                continue
            if k not in loc_sec:
                missing.append(f"[{section}].{k} (upstream={v!r})")

    base_color_keys = {k for k, v in loc_tok.get("color", {}).items() if not isinstance(v, dict)}
    for variant, sub in loc_tok.get("palette", {}).items():
        if isinstance(sub, dict):
            for k in sorted(base_color_keys - set(sub.keys())):
                missing.append(f"[palette.{variant}].{k} (missing in theme variant)")
    return missing


def compute_plan(base_sha: str, target_sha: str, prefixes: list[str], excluded: list[str]) -> dict:
    diff_raw = str(git_up("diff", "--name-status", "-M", base_sha, target_sha))
    plan: dict[str, list] = {
        "added": [],
        "deleted": [],
        "already": [],
        "fast_forward": [],
        "clean_3way": [],
        "conflicts": [],
        "skipped_excluded": [],
    }

    with tempfile.TemporaryDirectory() as td:
        for line in diff_raw.splitlines():
            if not line.strip():
                continue
            parts = line.split("\t")
            st = parts[0]
            new_rel = parts[-1]
            old_rel = parts[1] if len(parts) > 2 else new_rel

            if any(new_rel.startswith(p) for p in prefixes) and not is_synced_path(new_rel, prefixes, excluded):
                plan["skipped_excluded"].append(new_rel)
                continue
            if not is_synced_path(new_rel, prefixes, excluded):
                continue

            loc_file = SHELL_DIR / new_rel
            if st.startswith("A"):
                t_bytes = read_blob(target_sha, new_rel)
                if loc_file.exists() and loc_file.read_bytes() == t_bytes:
                    plan["already"].append(new_rel)
                else:
                    plan["added"].append(new_rel)
            elif st.startswith("D"):
                if loc_file.exists():
                    plan["deleted"].append(new_rel)
            else:
                t_bytes = read_blob(target_sha, new_rel)
                b_bytes = read_blob(base_sha, old_rel) if blob_exists(base_sha, old_rel) else b""
                if not loc_file.exists():
                    plan["added"].append(new_rel)
                    continue
                o_bytes = loc_file.read_bytes()
                if o_bytes == t_bytes:
                    plan["already"].append(new_rel)
                    continue
                if o_bytes == b_bytes:
                    plan["fast_forward"].append(new_rel)
                    continue

                fb, fo, ft = Path(td) / "base", Path(td) / "ours", Path(td) / "theirs"
                fb.write_bytes(b_bytes)
                fo.write_bytes(o_bytes)
                ft.write_bytes(t_bytes)
                res = subprocess.run(
                    ["git", "merge-file", "-L", "LOCAL", "-L", "BASE", "-L", "UPSTREAM", "-p", str(fo), str(fb), str(ft)],
                    capture_output=True,
                )
                if res.returncode == 0:
                    plan["clean_3way"].append((new_rel, res.stdout))
                else:
                    plan["conflicts"].append((new_rel, res.stdout, res.returncode))
    return plan


def cmd_status(args: argparse.Namespace) -> int:
    lock = load_lock()
    cfg = lock["flipctl"]
    ensure_upstream_mirror(cfg["repo"], cfg["branch"], not args.no_fetch)

    base_sha = str(git_up("rev-parse", cfg["commit"])).strip()
    target_ref = args.target or cfg["branch"]
    target_sha = str(git_up("rev-parse", target_ref)).strip()

    print(f"Upstream Repo : {cfg['repo']} ({target_ref})")
    print(f"Locked Commit : {base_sha[:12]} ({str(git_up('log', '-1', '--format=%cs %s', base_sha)).strip()})")
    print(f"Target Commit : {target_sha[:12]} ({str(git_up('log', '-1', '--format=%cs %s', target_sha)).strip()})")

    if base_sha == target_sha:
        print("\n[OK] shell/ is already synced to the latest upstream commit.")
        return 0

    commits = str(git_up("log", "--oneline", "--reverse", f"{base_sha}..{target_sha}")).splitlines()
    print(f"\nUpstream commits pending ({len(commits)}):")
    for c in commits:
        sha = c.split()[0]
        touched = str(git_up("diff-tree", "--no-commit-id", "--name-only", "-r", sha)).splitlines()
        in_sync = any(is_synced_path(p, cfg["synced_prefixes"], cfg["excluded_paths"]) for p in touched)
        tag = "SYNC" if in_sync else "SKIP"
        print(f"  [{tag}] {c}")

    plan = compute_plan(base_sha, target_sha, cfg["synced_prefixes"], cfg["excluded_paths"])
    print("\nDry-run 3-way merge summary:")
    print(f"  Added files        : {len(plan['added'])}")
    print(f"  Deleted files      : {len(plan['deleted'])}")
    print(f"  Already identical  : {len(plan['already'])}")
    print(f"  Fast-forward clean : {len(plan['fast_forward'])}")
    print(f"  3-way auto-merged  : {len(plan['clean_3way'])}")
    print(f"  Needs resolution   : {len(plan['conflicts'])}")
    for rel, _, n_conf in plan["conflicts"]:
        print(f"    - {rel} ({n_conf} hunk(s))")

    missing_tok = check_tokens_superset(target_sha)
    if missing_tok:
        print(f"\nNew upstream tokens to add to tokens.toml ({len(missing_tok)}):")
        for m in missing_tok:
            print(f"    - {m}")
    else:
        print("\nTokens check: local tokens.toml already covers 100% of upstream keys.")
    return 0


def cmd_sync(args: argparse.Namespace) -> int:
    lock = load_lock()
    cfg = lock["flipctl"]
    ensure_upstream_mirror(cfg["repo"], cfg["branch"], not args.no_fetch)

    base_sha = str(git_up("rev-parse", cfg["commit"])).strip()
    target_ref = args.target or cfg["branch"]
    target_sha = str(git_up("rev-parse", target_ref)).strip()

    if base_sha == target_sha:
        print("[OK] Already at target commit", target_sha[:12])
        return 0

    plan = compute_plan(base_sha, target_sha, cfg["synced_prefixes"], cfg["excluded_paths"])

    for rel in plan["added"] + plan["fast_forward"]:
        dst = SHELL_DIR / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes(read_blob(target_sha, rel))
        if rel.startswith("ci/") and rel.endswith(".sh"):
            os.chmod(dst, 0o755)

    for rel in plan["deleted"]:
        dst = SHELL_DIR / rel
        if dst.exists():
            dst.unlink()

    for rel, merged_bytes in plan["clean_3way"]:
        dst = SHELL_DIR / rel
        dst.write_bytes(merged_bytes)

    for rel, conflict_bytes, _ in plan["conflicts"]:
        dst = SHELL_DIR / rel
        dst.write_bytes(conflict_bytes)

    print(
        f"[+] Applied upstream {base_sha[:7]}..{target_sha[:7]}: "
        f"+{len(plan['added'])} added, -{len(plan['deleted'])} deleted, "
        f"{len(plan['fast_forward'])} fast-forwarded, {len(plan['clean_3way'])} 3-way merged."
    )
    if plan["conflicts"]:
        print(f"[!] {len(plan['conflicts'])} file(s) have conflict markers to resolve before running 'verify --stamp':")
        for rel, _, n_conf in plan["conflicts"]:
            print(f"    - shell/{rel} ({n_conf} conflict block(s))")
        return 0

    cfg["commit"] = target_sha
    save_lock(lock)
    print(f"[OK] Clean merge! Updated upstream.lock.json flipctl.commit -> {target_sha[:12]}")
    return 0


def find_conflict_markers() -> list[str]:
    bad: list[str] = []
    for root, dirs, files in os.walk(SHELL_DIR):
        dirs[:] = [d for d in dirs if d != "target"]
        for fn in files:
            if not fn.endswith((".rs", ".slint", ".toml", ".sh", ".md")):
                continue
            p = Path(root) / fn
            txt = p.read_text(encoding="utf-8", errors="ignore")
            if "<<<<<<< " in txt or "\n>>>>>>> " in txt:
                bad.append(str(p.relative_to(REPO_ROOT)))
    return sorted(bad)


def cmd_verify(args: argparse.Namespace) -> int:
    lock = load_lock()
    cfg = lock["flipctl"]
    ensure_upstream_mirror(cfg["repo"], cfg["branch"], False)

    target_ref = args.target or cfg["branch"]
    target_sha = str(git_up("rev-parse", target_ref)).strip()

    markers = find_conflict_markers()
    if markers:
        print("ERROR: Unresolved merge conflict markers found:", file=sys.stderr)
        for m in markers:
            print(f"  - {m}", file=sys.stderr)
        return 1

    missing_tok = check_tokens_superset(target_sha)
    if missing_tok:
        print("ERROR: tokens.toml is missing upstream or theme-variant keys:", file=sys.stderr)
        for m in missing_tok:
            print(f"  - {m}", file=sys.stderr)
        return 1
    print("[1/4] Token superset & palette variant check passed.")

    subprocess.check_call(["sh", str(SHELL_DIR / "ci/no-raw-colours.sh")], cwd=str(REPO_ROOT))
    subprocess.check_call(["bash", str(REPO_ROOT / "scripts/lint-linux-policy.sh")], cwd=str(REPO_ROOT))
    print("[2/4] shell/ci/no-raw-colours.sh & scripts/lint-linux-policy.sh passed.")

    env = os.environ.copy()
    env["CARGO_PROFILE_DEV_DEBUG"] = "0"
    env["CARGO_PROFILE_TEST_DEBUG"] = "0"
    env.setdefault("CARGO_BUILD_JOBS", "2")
    subprocess.check_call(
        [
            "cargo",
            "test",
            "--manifest-path",
            str(SHELL_DIR / "Cargo.toml"),
            "--workspace",
            "--features",
            "flipctl/device,flipctl/slint,flipctl/remote,flipctl/wayland",
        ],
        cwd=str(REPO_ROOT),
        env=env,
    )
    print("[3/4] Rust workspace unit & integration tests passed.")

    if args.build_arm64:
        subprocess.check_call([str(REPO_ROOT / "scripts/build-cz-shell.sh")], cwd=str(REPO_ROOT))
        print("[4/4] Cortex-A53 ARMv8.0-A release build & LSE audit passed.")
    else:
        print("[4/4] Skipped ARM64 cross-build (pass --build-arm64 to include).")

    if args.stamp:
        cfg["commit"] = target_sha
        save_lock(lock)
        print(f"[+] Stamped upstream.lock.json flipctl.commit = {target_sha}")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="3-way upstream synchronizer for shell/ (flipctl-slint)")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_st = sub.add_parser("status", help="Fetch upstream & show pending commits + 3-way merge preview")
    p_st.add_argument("--no-fetch", action="store_true")
    p_st.add_argument("--target", default=None)
    p_st.set_defaults(func=cmd_status)

    p_sy = sub.add_parser("sync", help="Run full-tree 3-way merge into shell/")
    p_sy.add_argument("--no-fetch", action="store_true")
    p_sy.add_argument("--target", default=None)
    p_sy.set_defaults(func=cmd_sync)

    p_ve = sub.add_parser("verify", help="Run conflict, token-superset, colour, test & ARMv8.0 LSE gates")
    p_ve.add_argument("--target", default=None)
    p_ve.add_argument("--build-arm64", action="store_true")
    p_ve.add_argument("--stamp", action="store_true")
    p_ve.set_defaults(func=cmd_verify)

    args = ap.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
