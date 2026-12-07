#!/usr/bin/env python3
"""Stage one hestia release for the root install step (#1763 slice 2). Runs as the operator; no root.

The operator's workflow keeps building and testing as the operator. This collects what a system
host installs into one bundle directory:

    <out>/<build>/bin/hestia                      the daemon binary that was built
    <out>/<build>/shared.builds/<engine>/<file>   the gate engine (plugins/_shared, RUNTIME_MANIFEST.txt)
    <out>/<build>/hooks/<member>/<file>           each member's gate entry files (expects.json install.files)
    <out>/<build>/MANIFEST.json                   every file above with its sha256 and mode

and prints the MANIFEST's sha256. The operator reviews that digest and hands it to the root helper
(`hestia-system-install.py --expect <digest>`), which refuses a bundle whose manifest is not
exactly the one reviewed. Nothing here touches the system layout.

The engine directory is named the way install-members.sh names it (first 16 hex of the sha256 of
"<sha256>  <name>\\n" lines, in RUNTIME_MANIFEST order), so a build staged here and a build the
user-mode installer writes for the same engine carry the same name.
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys

MEMBER_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,62}$")


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def describe_of(text):
    """The build identity inside the first parentheses, as hestia-deploy.sh reads it."""
    m = re.search(r"\(([^)]+)\)", text or "")
    return m.group(1) if m else ""


def engine_files(repo):
    manifest = os.path.join(repo, "plugins", "_shared", "RUNTIME_MANIFEST.txt")
    names = [ln.strip() for ln in open(manifest, encoding="utf-8")
             if ln.strip() and not ln.lstrip().startswith("#")]
    if not names:
        raise SystemExit("RUNTIME_MANIFEST.txt declares no files: refusing to stage an empty engine")
    pairs = []
    for n in names:
        if "/" in n or n.startswith("."):
            raise SystemExit(f"engine name {n!r} is not a plain file name")
        src = os.path.join(repo, "plugins", "_shared", n)
        if not os.path.isfile(src):
            raise SystemExit(f"RUNTIME_MANIFEST.txt declares {n!r} but {src} does not exist")
        pairs.append((n, src, sha256(src)))
    fingerprint = "".join(f"{h}  {n}\n" for n, _, h in pairs)
    return hashlib.sha256(fingerprint.encode()).hexdigest()[:16], pairs


def member_files(repo):
    out = {}
    plugins = os.path.join(repo, "plugins")
    for member in sorted(os.listdir(plugins)):
        exp = os.path.join(plugins, member, "expects.json")
        if member.startswith("_") or not os.path.isfile(exp):
            continue
        files = (json.load(open(exp, encoding="utf-8")).get("install") or {}).get("files") or []
        if not files:
            continue
        if not MEMBER_RE.match(member):
            raise SystemExit(f"member directory {member!r} is not a valid member name")
        rows = []
        for rel in files:
            src = os.path.join(plugins, member, rel)
            base = os.path.basename(rel)
            if not os.path.isfile(src):
                raise SystemExit(f"{member} declares {rel!r} but {src} does not exist")
            if base.startswith(".") or not base:
                raise SystemExit(f"{member} declares an unusable file name {rel!r}")
            rows.append((base, src))
        out[member] = rows
    return out


def copy(src, dst, mode):
    os.makedirs(os.path.dirname(dst), mode=0o755, exist_ok=True)
    shutil.copyfile(src, dst)
    os.chmod(dst, mode)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--repo", required=True, help="the hestia checkout the binary was built from")
    ap.add_argument("--binary", required=True, help="the built daemon binary")
    ap.add_argument("--out", required=True, help="directory to stage into (a <build> subdirectory is made)")
    ap.add_argument("--build", help="build identity; default: the binary's own --version")
    a = ap.parse_args(argv)

    repo, binary = os.path.abspath(a.repo), os.path.abspath(a.binary)
    build = a.build
    if not build:
        out = subprocess.run([binary, "--version"], capture_output=True, text=True, timeout=30)
        build = describe_of(out.stdout)
    if not build or not re.match(r"^[A-Za-z0-9][A-Za-z0-9._+-]{0,127}$", build):
        raise SystemExit(f"no usable build identity (got {build!r})")

    engine_digest, engine = engine_files(repo)
    members = member_files(repo)
    root = os.path.join(os.path.abspath(a.out), build)
    if os.path.exists(root):
        raise SystemExit(f"{root} already exists: a staged bundle is never rewritten in place")
    os.makedirs(root, mode=0o755)
    os.chmod(root, 0o755)

    rows = []

    def add(rel, src, mode):
        dst = os.path.join(root, rel)
        copy(src, dst, mode)
        rows.append({"path": rel, "sha256": sha256(dst), "mode": format(mode, "04o")})

    add("bin/hestia", binary, 0o755)
    for name, src, _ in engine:
        add(f"shared.builds/{engine_digest}/{name}", src, 0o644)
    for member, files in members.items():
        for base, src in files:
            add(f"hooks/{member}/{base}", src, 0o755)

    head = subprocess.run(["git", "-C", repo, "rev-parse", "HEAD"], capture_output=True, text=True)
    head_sha = head.stdout.strip() if head.returncode == 0 else ""
    manifest = {
        "format": "hestia-system-bundle/1",
        "build": build,
        "head_sha": head_sha,
        "engine_digest": engine_digest,
        "members": sorted(members),
        "files": rows,
    }
    # makedirs' mode is masked by the umask, so under the common 0002 every subdirectory came out
    # 0775 and the root step refused the whole bundle as group-writable. Set them explicitly.
    for dirpath, dirnames, _ in os.walk(root):
        for d in dirnames:
            os.chmod(os.path.join(dirpath, d), 0o755)
    mpath = os.path.join(root, "MANIFEST.json")
    with open(mpath, "w", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2, sort_keys=True)
        f.write("\n")
    os.chmod(mpath, 0o644)
    digest = sha256(mpath)
    print(f"staged {build}: {len(rows)} files, engine {engine_digest}, members {', '.join(sorted(members))}")
    print(f"bundle   {root}")
    print(f"manifest sha256 {digest}")
    print("review, then run the root step:")
    print(f"  sudo hestia-system-install {root} --expect {digest}            # prints the plan")
    print(f"  sudo hestia-system-install {root} --expect {digest} --apply")
    return 0


if __name__ == "__main__":
    sys.exit(main())
