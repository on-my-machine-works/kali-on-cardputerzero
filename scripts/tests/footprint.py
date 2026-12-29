"""Opt-in size checks for the tunnel, the vault, the camera and cz-sys, from paired ARM64 release builds.

Each check compares the pairs of commits in REVISIONS and adds up their growth, so other
features do not count against its budget. LIMITS holds the budgets. The tests use temporary
directories and need no root access.

    CZ_TEST_TUNNEL_FOOTPRINT=1 CZ_TEST_VAULT_FOOTPRINT=1 CZ_TEST_CAMERA_FOOTPRINT=1 CZ_TEST_SYS_FOOTPRINT=1 \
        python3 scripts/tests/footprint.py

To compare HEAD against the latest semantic release tag (or CZ_RELEASE_BASE..CZ_RELEASE_CANDIDATE):

    CZ_TEST_RELEASE_FOOTPRINT=1 python3 scripts/tests/footprint.py

Without the variables, only the fast tests of these checks run. A check that has no build
or cache to compare prints what is missing, and is skipped.

Setup, with the same ARM64 build environment for both commits:

0. Keep the Git history for both commits, the minbase in work/rootfs and the
   ARM64 APT indices in cache/indices.
1. Run each commit's own scripts/build-cz-shell.sh with PREBUILT_SHELL_DIR set to
   the absolute path of work/baseline-<short-sha>-prebuilt-shell in this checkout.
   Use the seven characters in REVISIONS. All checks except the tunnel one also
   accept work/prebuilt-shell when the build fingerprint matches. When a build is
   missing, the check prints the command.
2. Put the added ARM64 packages in work/footprint/ with their archive filenames.
   work/tunnel-base-debs/ and cache/desktop-ota/ also work. The dependency list and
   each SHA-256 must match the APT records. If the vault packages are newer than the
   cached index, save the matching trusted ARM64 records:
   apt-cache show cryptsetup-bin libcryptsetup12 > work/footprint/Packages
3. For the vault and cz-sys, keep the OTA caches in cache/apps, cache/camera and
   cache/desktop-ota. From each image build, copy
   work/prebuilt-kmod/<kernel>/powerfail_suo.ko to work/footprint/<short-sha>.ko.
   For cz-sys, also keep the other drivers in work/prebuilt-kmod.

To measure another commit, set CZ_TUNNEL_CANDIDATE, CZ_VAULT_CANDIDATE, CZ_CAMERA_CANDIDATE or
CZ_SYS_CANDIDATE and supply its artifacts. It takes the place of the last commit of the last pair. All changes
since the baseline count, so use a branch with only that feature's changes.

The vault and cz-sys checks build two complete unsigned OTA bundles. They estimate image
growth from XZ-compressed ext4 samples of the installed files. A full SD image can differ
because of filesystem layout.
"""

from __future__ import annotations

import gzip
import hashlib
import json
import lzma
import os
import re
import shutil
import stat
import subprocess
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WORK = ROOT / "work"
CACHE = ROOT / "cache"
FIXTURES = WORK / "footprint"
MIB = 1024 * 1024
# Pairs of a baseline and a candidate. A path is the commit that adds this file.
REVISIONS = {
    "tunnel": [("6829c3d", "872e706")],
    "vault": [("9c63b86", "c03ca3d")],
    "camera": [("8c45a78", "0b54141")],
    # First cz-vault as a program and cz-tunnel as a script, then the tools that came later.
    "sys": [("b1771c4", "deck/crates/cz-sys/Cargo.toml"), ("2417dd8", "deck/crates/cz-sys/src/backlight.rs")],
}
PACKAGES = {
    "tunnel": {"libproxychains4", "nftables", "proxychains4", "redsocks", "wireguard-tools"},
    "vault": {"cryptsetup-bin", "libcryptsetup12"},
    "camera": set(),
    "sys": set(),
}
# Growth in MiB.
LIMITS = {
    "tunnel": {"apparent": 5, "allocated": 5},
    "vault": {"apparent": 5, "allocated": 5, "image.xz sample": 1, "OTA": 1},
    "camera": {"apparent": 5, "allocated": 5},
    "sys": {"apparent": 0.5, "allocated": 0.5, "image.xz sample": 0.25, "OTA": 0.25},
}
RELEASE_CANDIDATE = "HEAD"
RELEASE_TAG = re.compile(r"^v(?!20\d\d\.)\d+\.\d+\.\d+$")
RELEASE_METRICS = ("apparent", "allocated", "image.xz sample", "OTA")


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def skip(feature, missing):
    message = f"The {feature} size check needs files that are not in Git:\n" + "".join(f"  - {m}\n" for m in missing)
    print(message + "See Setup in scripts/tests/footprint.py.")
    raise unittest.SkipTest(message)


def package_seeds(script):
    packages = set()
    for group in re.findall(r'--include=([^\s"\\]+)', script):
        packages.update(group.split(","))
    for line in script.replace("\\\n", " ").splitlines():
        command = line.split("#", 1)[0]
        if "apt-get install" in command:
            args = re.sub(r" -o\s+\S+", "", command.split("apt-get install", 1)[1])
            packages.update(args.split())
    return {p for p in packages if re.fullmatch(r"[a-z0-9][a-z0-9.+-]*", p)}


def records(stream):
    fields = {}
    key = None
    for line in stream:
        if not line.strip():
            if fields:
                yield fields
                fields = {}
                key = None
        elif line[0].isspace():
            require(key, "APT continuation without a field")
            fields[key] += " " + line.strip()
        else:
            key, value = line.split(":", 1)
            fields[key] = value.strip()
    if fields:
        yield fields


def package_index(feature):
    status = WORK / "rootfs/var/lib/dpkg/status"
    seeds = set(output("dpkg-query", f"--admindir={status.parent}", "-W", "-f=${Package}\n").splitlines())
    require(len(seeds) > 100, f"Incomplete minbase in {status}")
    indices = sorted((CACHE / "indices").iterdir(), key=lambda p: (p.suffix == ".gz", p.stat().st_size, p.name))
    sources = [status] + [p for p in indices if p.suffix in (".gz", ".xz")]
    if feature in ("vault", "sys", "release") and (FIXTURES / "Packages").exists():
        sources.append(FIXTURES / "Packages")
    packages = {}
    for path in sources:
        opener = {".gz": gzip.open, ".xz": lzma.open}.get(path.suffix, open)
        with opener(path, "rt", encoding="utf-8", errors="replace") as stream:
            for entry in records(stream):
                if entry.get("Architecture") not in ("arm64", "all"):
                    continue
                if path == FIXTURES / "Packages" and entry["Package"] not in PACKAGES["vault"]:
                    continue
                packages[entry["Package"]] = entry
    providers = {}
    for name, entry in packages.items():
        for alias in entry.get("Provides", "").split(","):
            if alias.strip():
                providers.setdefault(alias.split()[0].split(":")[0], name)
    return seeds, packages, providers


def closure(seeds, packages, providers, unchanged):
    pending, seen = sorted(seeds), set()
    while pending:
        dep = pending.pop()
        if dep not in packages and dep in unchanged:
            continue
        name = dep if dep in packages else providers.get(dep)
        require(name in packages, f"Missing arm64 metadata for {dep}")
        if name in seen:
            continue
        seen.add(name)
        for key in ("Pre-Depends", "Depends"):
            for group in packages[name].get(key, "").split(","):
                choices = [s.split()[0].split(":")[0] for s in group.split("|") if s.strip()]
                if choices:
                    chosen = next((p for p in choices if p in seen or p in seeds), None)
                    pending.append(chosen or next((p for p in choices if p in packages or p in providers), choices[0]))
    return seen


def resolve_debs(feature, packages, names):
    debs = {}
    for name in sorted(names):
        meta = packages[name]
        require(meta.get("Installed-Size", "").isdigit(), f"Missing Installed-Size for {name}")
        filename = Path(meta["Filename"]).name
        locations = [FIXTURES, WORK / "tunnel-base-debs", CACHE / "desktop-ota"]
        deb = next((d / filename for d in locations if (d / filename).is_file()), None)
        if not deb:
            skip(feature, [f"{filename}, in {FIXTURES}"])
        require(hashlib.sha256(deb.read_bytes()).hexdigest() == meta["SHA256"], f"SHA256 mismatch for {deb}")
        require(output("dpkg-deb", "-f", deb, "Package") == name, f"Wrong package in {deb}")
        require(output("dpkg-deb", "-f", deb, "Architecture") in ("arm64", "all"), f"Wrong architecture in {deb}")
        debs[name] = deb
    return debs


def package_delta(feature, scripts):
    seeds, packages, providers = package_index(feature)
    left, right = (seeds | package_seeds(text) for text in scripts)
    # The contrib-only driver has no entry in the cached main index.
    unchanged = {"realtek-rtl88xxau-dkms"} & left & right
    base, candidate = (closure(s, packages, providers, unchanged) for s in (left, right))
    if feature == "tunnel":
        require("libnftables1" in base, "Expected libnftables1 in the baseline via dnsmasq-base")
    return packages, base - candidate, candidate - base


def incremental_debs(feature, scripts):
    packages, _, added = package_delta(feature, scripts)
    require(added == PACKAGES[feature], f"{feature} added {sorted(added)}, expected {sorted(PACKAGES[feature])}")
    return resolve_debs(feature, packages, added)


def unpack_packages(debs, tree):
    info = tree / "var/lib/dpkg/info"
    info.mkdir(parents=True)
    for name, deb in debs.items():
        subprocess.run(["dpkg-deb", "-x", deb, tree], check=True)
        with tempfile.TemporaryDirectory() as tmp:
            subprocess.run(["dpkg-deb", "-e", deb, tmp], check=True)
            for f in Path(tmp).iterdir():
                if f.name == "control":
                    with (info.parent / "status").open("a") as status:
                        status.write(f.read_text().strip() + "\nStatus: install ok installed\n\n")
                else:
                    shutil.copyfile(f, info / f"{name}.{f.name}")
        with (info / f"{name}.list").open("w") as listing:
            for line in output("dpkg-deb", "-c", deb).splitlines():
                path = line.split(None, 5)[5].split(" -> ")[0].rstrip("/")
                print(path.removeprefix(".") or "/.", file=listing)


def snapshot(rev, directory):
    src = directory / rev
    src.mkdir()
    archive = directory / "sources.tar"
    subprocess.run(["git", "-C", ROOT, "archive", "-o", archive, rev], check=True)
    subprocess.run(["tar", "-xf", archive, "-C", src], check=True)
    archive.unlink()
    return src


def prebuilt(src):
    """The ARM64 build of a commit, or None if there is none."""
    tree = WORK / f"baseline-{src.name}-prebuilt-shell"
    latest = WORK / "prebuilt-shell"
    inputs = src / "scripts/cz-shell-inputs.sh"
    if inputs.exists():
        wanted = output(inputs)

        def matches(build):
            stamp = build / ".inputs.sha256"
            return stamp.exists() and stamp.read_text().strip() == wanted

        if not tree.exists():
            return latest if matches(latest) else None
        require(matches(tree), f"Stale shell build for {src.name} in {tree}")
    elif not tree.exists():
        return None
    else:
        # The tunnel revisions predate shell fingerprints. Their Web KVM assets differ.
        asset = tree / "share/czctl/assets/remote/remote.js"
        expected = src / "shell/crates/flipper-ui/src/remote/remote.js"
        require(asset.read_bytes() == expected.read_bytes(), f"Wrong Web KVM build for {src.name}")
        worker = tree / "bin/hev-socks5-tunnel"
        tools = json.loads((src / "upstream.lock.json").read_text()).get("tools", {})
        if "hev-socks5-tunnel" in tools:
            require(hashlib.sha256(worker.read_bytes()).hexdigest() == tools["hev-socks5-tunnel"]["sha256"],
                    f"Wrong tunnel worker for {src.name}")
    return tree


def missing_files(feature, sources, builds):
    """What a fresh clone does not have, and how to get it."""
    has_ota = feature == "release" or "OTA" in LIMITS[feature]
    missing = [f"the ARM64 build of {src.name}. To make it, run:\n"
               f"      src=$(mktemp -d) && git -C {ROOT} archive {src.name} | tar -x -C \"$src\" &&\n"
               f"      PREBUILT_SHELL_DIR={WORK}/baseline-{src.name}-prebuilt-shell \"$src/scripts/build-cz-shell.sh\""
               for src, build in zip(sources, builds) if not build]
    from_image = [WORK / "rootfs/var/lib/dpkg/status", CACHE / "indices"]
    if has_ota:
        from_image += [CACHE / "apps", CACHE / "camera", CACHE / "desktop-ota"]
        missing += [f"{module}, the powerfail_suo.ko that `sudo ./build.sh` makes from {src.name}"
                    for src in sources if not (module := FIXTURES / f"{src.name}.ko").exists()]
    if feature in ("sys", "release"):
        from_image.append(WORK / "prebuilt-kmod")
    return missing + [f"{path}, from `sudo ./build.sh`" for path in from_image if not path.exists()]


def install(source, dest):
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, dest)


def stage(src, build, binaries, debs, module):
    tree = src / "sample"
    unpack_packages(debs, tree)
    shutil.copytree(src / "overlays/rootfs", tree, symlinks=True, dirs_exist_ok=True)
    install(src / "overlays/etc/sudoers.d/czctl-helpers", tree / "etc/sudoers.d/czctl-helpers")
    scripts = re.search(r'for s in (.*?);\s*do\s+install -m 755 "\$SCRIPT_DIR/scripts/\$s"', build, re.S)
    bins = re.search(r"local shell_bins=\(([^)]+)\)", build)
    require(scripts and bins, f"Cannot parse installed files for {src.name}")
    local = tree / "usr/local/bin"
    local.mkdir(parents=True, exist_ok=True)
    install(src / "scripts/gpspipe", local / "gpspipe")
    for name in scripts[1].replace("\\\n", " ").split():
        install(src / "scripts" / name, tree / "usr/bin" / name)
        (local / name).symlink_to(f"../../bin/{name}")
    for name in bins[1].split():
        binary = binaries / "bin" / name
        if name not in ("cz-unleashed", "cz-jack-guard", "zmx"):
            with binary.open("rb") as f:
                header = f.read(20)
            require(header[:4] == b"\x7fELF" and header[18:20] == b"\xb7\x00", f"Expected ARM64 ELF in {binary}")
        install(binary, tree / "usr/bin" / name)
        if name.startswith("cz-"):
            (local / name).symlink_to(f"../../bin/{name}")
    for names, program in re.findall(r'for tool in (.+?); do\s+ln -sfn (\S+) "\$MNT_ROOT/usr/bin/\$tool"', build):
        for name in names.split():
            (tree / "usr/bin" / name).symlink_to(program)
            (local / name).symlink_to(f"../../bin/{name}")
    for folder in ("lib/cz-unleashed", "share/czctl/assets/remote", "share/czctl/apps"):
        shutil.copytree(binaries / folder, tree / "usr" / folder, dirs_exist_ok=True, symlinks=True)
    for unit in re.findall(r'install -m 644 "\$SCRIPT_DIR/overlays/systemd/([^"]+)"', build):
        install(src / "overlays/systemd" / unit, tree / "etc/systemd/system" / unit)
    if module:
        install(module, tree / "usr/lib/modules/extra/powerfail_suo.ko")
        install(src / "src/powerfail_suo.c", tree / "usr/share/czctl/ota-tools/powerfail_suo.c")
    if "shutdown.target.wants/cz-vault-shutdown.service" in build:
        wants = tree / "etc/systemd/system/shutdown.target.wants"
        wants.mkdir(exist_ok=True)
        (wants / "cz-vault-shutdown.service").symlink_to("/etc/systemd/system/cz-vault-shutdown.service")
    return tree


def installed_size(tree):
    apparent = allocated = 0
    seen = set()
    for path in tree.rglob("*"):
        st = path.lstat()
        inode = st.st_dev, st.st_ino
        if inode in seen or stat.S_ISDIR(st.st_mode):
            continue
        seen.add(inode)
        apparent += st.st_size
        # ext4 keeps short symlink targets in the inode.
        if not stat.S_ISLNK(st.st_mode) or st.st_size >= 60:
            allocated += (st.st_size + 4095) // 4096 * 4096
    return apparent, allocated


def compressed_sample(tree):
    image = tree.with_suffix(".img")
    subprocess.run(["mkfs.ext4", "-q", "-b", "4096", "-E", "lazy_itable_init=0,lazy_journal_init=0",
                    "-U", "6b7db162-e814-4c88-8891-1cda89158315", "-d", tree, image, "256M"], check=True)
    subprocess.run(["xz", "-6", "-T2", image], check=True)
    return image.with_suffix(".img.xz").stat().st_size


def power_module(src, abi):
    module = FIXTURES / f"{src.name}.ko"
    version = re.findall(r'MODULE_VERSION\("([^"]+)"\)', (src / "src/powerfail_suo.c").read_text())
    require(output("modinfo", "-F", "vermagic", module).split()[0] == abi and
            output("modinfo", "-F", "version", module) == "".join(version), f"Wrong module for {src.name}")
    return module


def ota_size(feature, src, binaries, debs, module, abi):
    script = src / "scripts/build-ota-bundle.sh"
    drivers = src / "work/prebuilt-kmod"
    lists = [path for path in (script, src / "scripts/lib/drivers.sh") if path.exists()]
    if any("tca8418_keypad_m5stack" in path.read_text() for path in lists):
        shutil.copytree(WORK / "prebuilt-kmod", drivers)
    install(module, drivers / abi / "powerfail_suo.ko")
    for name in ("camera", "apps"):
        shutil.copytree(CACHE / name, src / "cache" / name)
    desktop = src / "cache/desktop-ota"
    desktop.mkdir()
    required = re.search(r"for dpkg_name in (.*?); do", script.read_text(), re.S)
    require(required, f"Cannot determine offline packages for {src.name}")
    names = set(required[1].replace("\\\n", " ").split())
    if feature in PACKAGES:
        require(names & PACKAGES[feature] == set(debs), f"Unexpected {feature} packages in OTA for {src.name}")
    for name in sorted(names):
        choices = [debs[name]] if name in debs else list((CACHE / "desktop-ota").glob(f"{name}_*.deb"))
        require(len(choices) == 1, f"Expected one cached .deb for {name}")
        install(choices[0], desktop / choices[0].name)
    env = dict(os.environ, PREBUILT_SHELL_DIR=str(binaries), OUT_DIR=str(src / "out"),
               OTA_KERNEL_ABI=abi, OTA_BUILD_NUM="1", OTA_COMMIT=src.name, OTA_VERSION="v2026.12.20",
               OTA_BUILD_DATE="2026-12-20T00:00:00Z", OTA_SIGNING_KEY="", OTA_SIGNING_KEY_FILE="")
    subprocess.run([script], cwd=src, env=env, check=True, stdout=subprocess.DEVNULL)
    archive, = (src / "out").glob("*.tar.xz")
    return archive.stat().st_size


def check_budget(feature, growth):
    for metric, limit in LIMITS[feature].items():
        delta = growth[metric]
        message = f"{feature} {metric} growth {delta:,} bytes ({delta / MIB:.3f} MiB), limit {limit} MiB"
        require(delta < limit * MIB, message)
        print(message)
    if feature == "tunnel":
        require(growth["apparent"] > 1_500_000, "Unexpectedly small tunnel footprint")


def revisions(feature):
    pairs = [list(pair) for pair in REVISIONS[feature]]
    if override := os.getenv(f"CZ_{feature.upper()}_CANDIDATE"):
        rev = output("git", "-C", ROOT, "rev-parse", "--verify", "--end-of-options", f"{override}^{{commit}}")
        pairs[-1][1] = rev[:7]
    for pair in pairs:
        if "/" in pair[1]:
            added = output("git", "-C", ROOT, "log", "--diff-filter=A", "--format=%H", "--", pair[1])
            require(added, f"No commit adds {pair[1]}")
            pair[1] = added.splitlines()[-1][:7]
        require(pair[0] != pair[1], f"Cannot compare {feature} baseline {pair[0]} with itself")
    return [tuple(pair) for pair in pairs]


def growth(feature, base, candidate):
    print(f"Comparing {feature} {base}..{candidate}")
    with tempfile.TemporaryDirectory() as tmp:
        sources = [snapshot(rev, Path(tmp)) for rev in (base, candidate)]
        shells = [prebuilt(src) for src in sources]
        if missing := missing_files(feature, sources, shells):
            skip(feature, missing)
        builds = [(src / "build.sh").read_text() for src in sources]
        added = incremental_debs(feature, builds)
        results = []
        for src, build, binaries, debs in zip(sources, builds, shells, ({}, added)):
            module = None
            if "OTA" in LIMITS[feature]:
                abi = json.loads((src / "upstream.lock.json").read_text())["kernel"]["kver"]
                module = power_module(src, abi)
            tree = stage(src, build, binaries, debs, module)
            apparent, allocated = installed_size(tree)
            sizes = {"apparent": apparent, "allocated": allocated}
            if "OTA" in LIMITS[feature]:
                sizes["image.xz sample"] = compressed_sample(tree)
                sizes["OTA"] = ota_size(feature, src, binaries, debs, module, abi)
            results.append(sizes)
        before, after = results
        grown = {metric: after[metric] - before[metric] for metric in after}
        print(f"{feature} {base}..{candidate}: " + ", ".join(f"{metric} {n:+,}" for metric, n in grown.items()))
        return grown


def latest_release_tag(cand_commit):
    tags = output("git", "-C", ROOT, "tag", "--merged", f"{cand_commit}^", "--sort=-version:refname").splitlines()
    if tag := next((t for t in tags if RELEASE_TAG.fullmatch(t)), None):
        return tag
    skip("release", ["release tags before the candidate. To fetch them, run `git fetch --tags`"])


def release_revisions():
    cand_ref = os.getenv("CZ_RELEASE_CANDIDATE", RELEASE_CANDIDATE)
    cand_full = output("git", "-C", ROOT, "rev-parse", "--verify", "--end-of-options", f"{cand_ref}^{{commit}}")
    base_ref = os.getenv("CZ_RELEASE_BASE") or latest_release_tag(cand_full)
    base = output("git", "-C", ROOT, "rev-parse", "--verify", "--end-of-options", f"{base_ref}^{{commit}}")[:7]
    cand = cand_full[:7]
    require(base != cand, f"Cannot compare release baseline {base} ({base_ref}) with itself")
    return base, cand, base_ref, cand_ref


def release_growth(base, candidate, base_ref, cand_ref=RELEASE_CANDIDATE):
    print(f"Comparing release {base_ref}..{cand_ref} ({base}..{candidate})")
    with tempfile.TemporaryDirectory() as tmp:
        sources = [snapshot(rev, Path(tmp)) for rev in (base, candidate)]
        shells = [prebuilt(src) for src in sources]
        if missing := missing_files("release", sources, shells):
            skip("release", missing)
        builds = [(src / "build.sh").read_text() for src in sources]
        packages, removed, added = package_delta("release", builds)
        removed_debs = resolve_debs("release", packages, removed)
        added_debs = resolve_debs("release", packages, added)
        results = []
        for src, build, binaries, debs in zip(sources, builds, shells, (removed_debs, added_debs)):
            abi = json.loads((src / "upstream.lock.json").read_text())["kernel"]["kver"]
            module = power_module(src, abi)
            tree = stage(src, build, binaries, debs, module)
            apparent, allocated = installed_size(tree)
            sizes = {
                "apparent": apparent,
                "allocated": allocated,
                "image.xz sample": compressed_sample(tree),
                "OTA": ota_size("release", src, binaries, debs, module, abi),
            }
            results.append(sizes)
        before, after = results
        grown = {metric: after[metric] - before[metric] for metric in RELEASE_METRICS}
        print(f"release {base_ref}..{cand_ref} ({base}..{candidate}): "
              + ", ".join(f"{metric} {n:+,}" for metric, n in grown.items()))
        for metric in RELEASE_METRICS:
            delta = grown[metric]
            print(f"release {metric} delta {delta:+,} bytes ({delta / MIB:+.3f} MiB)")
        return grown


def check_release():
    if output("git", "-C", ROOT, "rev-parse", "--is-shallow-repository") == "true":
        skip("release", ["the history of this shallow clone. To get it, run `git fetch --unshallow`"])
    base, cand, base_ref, cand_ref = release_revisions()
    return release_growth(base, cand, base_ref, cand_ref)


def check_feature(feature):
    if output("git", "-C", ROOT, "rev-parse", "--is-shallow-repository") == "true":
        skip(feature, ["the history of this shallow clone. To get it, run `git fetch --unshallow`"])
    with ThreadPoolExecutor() as pool:
        parts = list(pool.map(lambda pair: growth(feature, *pair), revisions(feature)))
    check_budget(feature, {metric: sum(part[metric] for part in parts) for metric in LIMITS[feature]})


if __name__ == "__main__":
    # The tests have a file of their own, because discovery takes only test_*.py.
    unittest.main(module="test_footprint")
