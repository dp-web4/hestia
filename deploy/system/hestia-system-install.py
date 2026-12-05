#!/usr/bin/env python3
"""The root install step for a hestia system host (#1763 slice 2). One reviewed `sudo` per release.

    sudo hestia-system-install BUNDLE --expect MANIFEST_SHA256            # verify and print the plan
    sudo hestia-system-install BUNDLE --expect MANIFEST_SHA256 --apply    # install, restart, check, or roll back

BUNDLE is a directory made by hestia-system-stage.py as the operator. This helper:

1. VERIFIES before it changes anything. The manifest's sha256 must equal --expect, the digest the
   operator reviewed. Every listed file must hash to its manifest entry, nothing unlisted may be
   present, no entry may be a symlink, nothing may be group- or world-writable, and every entry must
   be owned by root or by the operator who invoked sudo. Paths are limited to bin/hestia,
   shared.builds/<engine>/<file> and hooks/<member>/<file>.
2. INSTALLS each piece beside the live one, then flips it with a rename: the binary
   (/usr/local/bin/hestia), the engine (/opt/hestia/shared -> shared.builds/<engine>) and the gate
   entry files (/opt/hestia/hooks -> hooks.builds/<build>). Every installed file is root's and not
   writable by anyone else.
3. RESTARTS hestia.service and waits for the daemon to answer as the bundle's build.
4. CHECKS that every gate entry file under /opt/hestia/hooks is root's, and that neither it nor any
   directory above it is writable by anyone but root (guarantee 1 on #1763).
5. On any failure after the first change, ROLLS BACK by the same path: the previous binary and
   both previous links are put back and the service is restarted on them (guarantee 5).

The helper is not part of the bundle. It is installed once, root-owned, and changes only when the
operator installs a new copy, so no release can change the step that installs it.

`--destdir` runs everything under a staging root as the current user, for tests; only then may
--restart-cmd replace systemctl.
"""
import argparse
import datetime
import hashlib
import json
import os
import pwd
import re
import shutil
import stat
import subprocess
import sys
import time
import urllib.request

FORMAT = "hestia-system-bundle/1"
MEMBER_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,62}$")
NAME_RE = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9._-]{0,127}$")
BUILD_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._+-]{0,127}$")
ENGINE_RE = re.compile(r"^[0-9a-f]{16}$")
KEEP_BUILDS = 3


class Refused(Exception):
    """Nothing was changed."""


class Failed(Exception):
    """Something was changed; the caller rolls back."""


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def describe_of(text):
    m = re.search(r"\(([^)]+)\)", text or "")
    return m.group(1) if m else ""


def log(msg):
    print(f"{datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')} {msg}", flush=True)


class Paths:
    def __init__(self, destdir):
        d = destdir or ""
        self.destdir = destdir
        self.bin = d + "/usr/local/bin/hestia"
        self.client = d + "/opt/hestia"
        self.state = d + "/var/lib/hestia"
        self.shared = self.client + "/shared"
        self.shared_builds = self.client + "/shared.builds"
        self.hooks = self.client + "/hooks"
        self.hooks_builds = self.client + "/hooks.builds"
        self.endpoint = self.client + "/endpoint"
        self.releases = self.client + "/releases"
        self.prev_bin = self.releases + "/hestia.prev"
        # The daemon's deploy record, read through HESTIA_CURRENT_BUILD_FILE (deploy/system/hestia.service).
        self.current_build = self.state + "/current-build.json"


# ---- 1. verify ---------------------------------------------------------------------------------

def allowed_owners(destdir):
    if destdir:
        return {os.getuid()}
    owners = {0}
    sudo_uid = os.environ.get("SUDO_UID", "")
    if sudo_uid.isdigit():
        owners.add(int(sudo_uid))
    return owners


def check_entry(path, owners, what):
    st = os.lstat(path)
    if stat.S_ISLNK(st.st_mode):
        raise Refused(f"{what} is a symlink: {path}")
    if st.st_mode & 0o022:
        raise Refused(f"{what} is group- or world-writable ({oct(st.st_mode & 0o777)}): {path}")
    if st.st_uid not in owners:
        raise Refused(f"{what} is owned by uid {st.st_uid}, not root or the invoking operator: {path}")
    return st


def allowed_path(rel, engine):
    parts = rel.split("/")
    if rel != os.path.normpath(rel) or rel.startswith("/") or ".." in parts:
        return False
    if parts == ["bin", "hestia"]:
        return True
    if len(parts) == 3 and parts[0] == "shared.builds" and parts[1] == engine and NAME_RE.match(parts[2]):
        return True
    if len(parts) == 3 and parts[0] == "hooks" and MEMBER_RE.match(parts[1]) and NAME_RE.match(parts[2]):
        return True
    return False


def verify_bundle(bundle, expect, destdir):
    bundle = os.path.abspath(bundle)
    if os.path.realpath(bundle) != bundle:
        raise Refused(f"the bundle path goes through a symlink: {bundle}")
    owners = allowed_owners(destdir)
    check_entry(bundle, owners, "the bundle directory")
    mpath = os.path.join(bundle, "MANIFEST.json")
    check_entry(mpath, owners, "the manifest")
    if not re.match(r"^[0-9a-f]{64}$", expect or ""):
        raise Refused("--expect must be the 64-hex sha256 of MANIFEST.json, as the stage step printed it")
    # ONE READ (Nova's review of #1788): the bytes that are hashed are the bytes that are parsed,
    # so a manifest swapped between a hash and a later re-read cannot be the one acted on.
    fd = os.open(mpath, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise Refused("the manifest is not a regular file")
        chunks = []
        while True:
            chunk = os.read(fd, 1 << 20)
            if not chunk:
                break
            chunks.append(chunk)
    finally:
        os.close(fd)
    raw = b"".join(chunks)
    got = hashlib.sha256(raw).hexdigest()
    if got != expect:
        raise Refused(f"MANIFEST.json is not the one reviewed: sha256 {got}, expected {expect}")
    try:
        m = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as e:
        raise Refused(f"the reviewed manifest does not parse: {e}")
    if not isinstance(m, dict):
        raise Refused("the reviewed manifest is not a JSON object")
    m["_verified_manifest_sha256"] = got
    if m.get("format") != FORMAT:
        raise Refused(f"unknown bundle format {m.get('format')!r}")
    build, engine = m.get("build", ""), m.get("engine_digest", "")
    if not BUILD_RE.match(build) or not ENGINE_RE.match(engine):
        raise Refused(f"unusable build {build!r} or engine digest {engine!r}")
    listed = {}
    for row in m.get("files") or []:
        rel, digest, mode = row.get("path", ""), row.get("sha256", ""), row.get("mode", "")
        if not allowed_path(rel, engine):
            raise Refused(f"manifest lists a path this helper does not install: {rel!r}")
        if mode not in ("0644", "0755") or not re.match(r"^[0-9a-f]{64}$", digest):
            raise Refused(f"manifest entry {rel!r} has an unusable mode or digest")
        if rel in listed:
            raise Refused(f"manifest lists {rel!r} twice")
        listed[rel] = (digest, int(mode, 8))
    if "bin/hestia" not in listed:
        raise Refused("the bundle has no daemon binary")
    if not any(r.startswith("shared.builds/") for r in listed):
        raise Refused("the bundle has no engine")
    present = set()
    for dirpath, dirnames, filenames in os.walk(bundle):
        for d in dirnames:
            check_entry(os.path.join(dirpath, d), owners, "a bundle directory")
        for f in filenames:
            full = os.path.join(dirpath, f)
            rel = os.path.relpath(full, bundle)
            if rel == "MANIFEST.json":
                continue
            check_entry(full, owners, "a bundle file")
            present.add(rel)
    extra, missing = present - set(listed), set(listed) - present
    if extra:
        raise Refused(f"the bundle holds files the manifest does not list: {sorted(extra)}")
    if missing:
        raise Refused(f"the manifest lists files the bundle does not hold: {sorted(missing)}")
    for rel, (digest, _) in listed.items():
        actual = sha256(os.path.join(bundle, rel))
        if actual != digest:
            raise Refused(f"{rel} does not match the manifest: sha256 {actual}, manifest {digest}")
    return bundle, m, listed


def verify_layout(p, destdir):
    for d in (p.client, p.state):
        if not os.path.isdir(d):
            raise Refused(f"the system layout is not built ({d} is missing): run hestia-system-layout.sh first")
    if not os.path.isfile(p.endpoint):
        raise Refused(f"{p.endpoint} is missing: the layout names the daemon's address there")
    for link in (p.shared, p.hooks):
        if os.path.lexists(link) and not os.path.islink(link):
            raise Refused(f"{link} exists and is not a link: this helper only flips links it owns")
    if not destdir:
        if os.geteuid() != 0:
            raise Refused("the install step runs as root (sudo); use --destdir to stage as a user")
        try:
            pwd.getpwnam("hestia")
        except KeyError:
            raise Refused("there is no `hestia` account: run hestia-system-layout.sh first")


# ---- 2-5. install, restart, check, roll back -----------------------------------------------------

def put_file(src, dst, mode, destdir, expect_sha256=None):
    """Copy `src` to `dst` through `dst.new`, then rename.

    With `expect_sha256` (every copy OUT OF THE BUNDLE), the bytes are hashed AS THEY ARE WRITTEN
    and the rename happens only if they match (review of #1788, mcnugget-claude): the bundle is the
    operator's, so a process at the operator's uid could swap a file between `verify_bundle` and
    this copy. The staged copy, which root owns, is what is checked, so a swap after verification
    is refused instead of installed. The source is opened with O_NOFOLLOW, so a file swapped for a
    symlink is refused too, not followed."""
    tmp = dst + ".new"
    if os.path.lexists(tmp):
        os.unlink(tmp)
    h = hashlib.sha256()
    src_fd = os.open(src, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    try:
        if not stat.S_ISREG(os.fstat(src_fd).st_mode):
            raise Failed(f"{src} is no longer a regular file")
        dst_fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            while True:
                chunk = os.read(src_fd, 1 << 20)
                if not chunk:
                    break
                h.update(chunk)
                view = memoryview(chunk)
                while view:  # os.write may write fewer bytes than asked (Nova's review)
                    n = os.write(dst_fd, view)
                    if n <= 0:
                        raise Failed(f"writing {tmp} made no progress")
                    view = view[n:]
            os.fsync(dst_fd)
        finally:
            os.close(dst_fd)
    finally:
        os.close(src_fd)
    if expect_sha256 is not None:
        # The bytes read must match, and so must the finished staged file: a write that came up
        # short or a staged file changed underneath is caught before the rename.
        staged = sha256(tmp)
        if h.hexdigest() != expect_sha256 or staged != expect_sha256:
            os.unlink(tmp)
            raise Failed(f"{src} does not match what was reviewed (read {h.hexdigest()}, staged "
                         f"{staged}, reviewed {expect_sha256}); nothing from it was installed")
    os.chmod(tmp, mode)
    if not destdir:
        os.chown(tmp, 0, 0)
    os.replace(tmp, dst)


def flip_link(link, target):
    tmp = link + ".new"
    if os.path.lexists(tmp):
        os.unlink(tmp)
    os.symlink(target, tmp)
    os.replace(tmp, link)


def install_tree(bundle, prefix, listed, dest, destdir):
    """Copy every listed file under `prefix` into `dest` via a staging directory, then rename."""
    staging = dest + f".staging.{os.getpid()}"
    if os.path.lexists(staging):
        shutil.rmtree(staging)
    for rel, (digest, mode) in listed.items():
        if not rel.startswith(prefix + "/"):
            continue
        out = os.path.join(staging, rel[len(prefix) + 1:])
        os.makedirs(os.path.dirname(out), mode=0o755, exist_ok=True)
        try:
            put_file(os.path.join(bundle, rel), out, mode, destdir, expect_sha256=digest)
        except Failed:
            shutil.rmtree(staging, ignore_errors=True)
            raise
    for dirpath, dirnames, _ in os.walk(staging):
        for d in [dirpath] + [os.path.join(dirpath, x) for x in dirnames]:
            os.chmod(d, 0o755)
            if not destdir:
                os.chown(d, 0, 0)
    os.replace(staging, dest)


def engine_in_place(p, engine, listed, bundle, destdir):
    dest = os.path.join(p.shared_builds, engine)
    os.makedirs(p.shared_builds, mode=0o755, exist_ok=True)
    if os.path.isdir(dest):
        # Reused only if it holds exactly this engine: every listed file, by hash, and nothing
        # else, all root's and writable by no one else (review of #1788: a stray module in a
        # reused engine directory would otherwise be imported by every gate).
        want = {rel.split("/", 2)[2]: digest for rel, (digest, _) in listed.items()
                if rel.startswith(f"shared.builds/{engine}/")}
        owner = os.getuid() if destdir else 0
        present = set()
        for name in os.listdir(dest):
            f = os.path.join(dest, name)
            st = os.lstat(f)
            present.add(name)
            if (stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode)
                    or st.st_uid != owner or st.st_mode & 0o022):
                raise Failed(f"{f} in the existing engine is not a root-owned file writable by no one "
                             "else; refusing to reuse it")
        if present != set(want):
            raise Failed(f"{dest} exists and holds other files than this engine "
                         f"(extra {sorted(present - set(want))}, missing {sorted(set(want) - present)})")
        for name, digest in want.items():
            if sha256(os.path.join(dest, name)) != digest:
                raise Failed(f"{dest} exists and does not hold this engine ({name}); refusing to reuse it")
        return dest
    install_tree(bundle, f"shared.builds/{engine}", listed, dest, destdir)
    return dest


def restart(cmd):
    log(f"restart: {' '.join(cmd)}")
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=120)
    if r.returncode != 0:
        raise Failed(f"restart failed (rc={r.returncode}): {(r.stderr or r.stdout).strip()[:300]}")


def running_version(endpoint_file):
    try:
        base = open(endpoint_file, encoding="utf-8").read().strip()
    except OSError:
        return ""
    if not base:
        return ""
    url = base if base.endswith("/mcp") else base.rstrip("/") + "/mcp"
    if not url.startswith("http"):
        url = "http://" + url
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                       "params": {"protocolVersion": "2025-03-26", "capabilities": {},
                                  "clientInfo": {"name": "hestia-system-install", "version": "0"}}}).encode()
    req = urllib.request.Request(url, data=body, method="POST", headers={
        "Content-Type": "application/json", "Accept": "application/json, text/event-stream"})
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            text = resp.read().decode("utf-8", "replace")
    except Exception:
        return ""
    m = re.search(r'"serverInfo"\s*:\s*\{[^}]*\}', text)
    return describe_of(m.group(0)) if m else ""


def wait_for(endpoint_file, build, ready_secs):
    deadline = time.time() + ready_secs
    got = ""
    while time.time() < deadline:
        got = running_version(endpoint_file)
        if got == build:
            return got
        time.sleep(1)
    raise Failed(f"the daemon did not answer as {build} within {ready_secs}s (got {got or 'nothing'!r})")


def gates_protected(p, destdir):
    """Guarantee 1: every gate entry file is root's and nothing above it is writable by others."""
    owner = os.getuid() if destdir else 0
    stop = os.path.dirname(p.client) if destdir else "/"
    if not os.path.lexists(p.hooks):
        raise Failed(f"{p.hooks} is missing after the install")
    real = os.path.realpath(p.hooks)
    problems = []
    for dirpath, dirnames, filenames in os.walk(real):
        for name in dirnames + filenames:
            full = os.path.join(dirpath, name)
            st = os.lstat(full)
            if stat.S_ISLNK(st.st_mode) or st.st_uid != owner or st.st_mode & 0o022:
                problems.append(full)
    d = real
    while True:
        st = os.stat(d)
        wrong_owner = (not destdir) and st.st_uid != 0
        sticky_root = bool(st.st_mode & stat.S_ISVTX) and st.st_uid == 0
        writable = bool(st.st_mode & 0o022) and not sticky_root
        if wrong_owner or writable:
            problems.append(d)
        if d == stop or d == "/":
            break
        d = os.path.dirname(d)
    if problems:
        raise Failed(f"gate entry files or their directories are not protected: {problems[:5]}")


def deploy_record(p, m, listed):
    """The record the daemon compares installed gates against (`deployed_gate_digests`), in the
    shape install-members.sh writes for a user host. Paths are the STABLE names a registration
    carries (/opt/hestia/hooks/<member>/<file>, /opt/hestia/shared/<file>), not build directories."""
    members, shared = {}, []
    for rel, (digest, _) in sorted(listed.items()):
        parts = rel.split("/")
        if parts[0] == "hooks":
            members.setdefault(parts[1], []).append(
                {"file": parts[2], "path": f"{p.hooks}/{parts[1]}/{parts[2]}", "sha256": digest})
        elif parts[0] == "shared.builds":
            shared.append({"file": parts[2], "path": f"{p.shared}/{parts[2]}", "sha256": digest})
    now = time.time()
    return {
        "build_id": m["build"],
        "head_sha": m.get("head_sha", ""),
        "installed_at": int(now),
        "installed_at_iso": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now)),
        "members": [{"member": k, "declared_dest": f"{p.hooks}/{k}", "files": v} for k, v in sorted(members.items())],
        "shared_engine": shared,
        "identity_seeds": [],
        "installed_by": "hestia-system-install",
    }


def write_json(path, doc, destdir, mode=0o644):
    restore_text(path, json.dumps(doc, indent=2, sort_keys=True), destdir, mode)


def restore_text(path, text, destdir, mode=0o644):
    """Put `text` back at `path` atomically with the intended mode and owner, whatever the umask
    (Nova's review: under umask 077 the restored record was 0600 and unreadable by the daemon)."""
    tmp = path + ".restore"
    if os.path.lexists(tmp):
        os.unlink(tmp)
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        data = text.encode("utf-8")
        view = memoryview(data)
        while view:
            n = os.write(fd, view)
            if n <= 0:
                raise OSError(f"writing {tmp} made no progress")
            view = view[n:]
        os.fsync(fd)
    finally:
        os.close(fd)
    os.chmod(tmp, mode)
    if not destdir:
        os.chown(tmp, 0, 0)
    os.replace(tmp, path)


def read_link(link):
    return os.readlink(link) if os.path.islink(link) else None


def apply(p, bundle, m, listed, restart_cmd, ready_secs, destdir):
    build, engine = m["build"], m["engine_digest"]
    os.makedirs(p.releases, mode=0o755, exist_ok=True)
    prev = {
        "bin": os.path.isfile(p.bin),
        "shared": read_link(p.shared),
        "hooks": read_link(p.hooks),
        "build": None,
    }
    record = os.path.join(p.releases, "installed.json")
    if os.path.isfile(record):
        try:
            prev["build"] = json.load(open(record, encoding="utf-8")).get("build")
        except ValueError:
            prev["build"] = None
    if prev["bin"]:
        put_file(p.bin, p.prev_bin, 0o755, destdir)
    prev["record"] = None
    if os.path.isfile(p.current_build):
        prev["record"] = open(p.current_build, encoding="utf-8").read()
    prev["installed_path"] = record
    prev["installed"] = open(record, encoding="utf-8").read() if os.path.isfile(record) else None

    changed = False
    try:
        engine_in_place(p, engine, listed, bundle, destdir)
        # BUILD TREES ARE IMMUTABLE (Nova's review of #1788). Each install stages a NEW directory,
        # so reinstalling the build that is live never touches the tree the live link points at,
        # and every live or rollback target survives until the transaction commits.
        hooks_name = f"{build}.{time.strftime('%Y%m%dT%H%M%S', time.gmtime())}.{os.getpid()}"
        hooks_dest = os.path.join(p.hooks_builds, hooks_name)
        os.makedirs(p.hooks_builds, mode=0o755, exist_ok=True)
        if os.path.lexists(hooks_dest):
            raise Failed(f"{hooks_dest} already exists; refusing to touch it")
        install_tree(bundle, "hooks", listed, hooks_dest, destdir)
        # The binary is staged and verified here too, before anything live changes, so a swap
        # of bin/hestia after verification is a refusal, not a rollback.
        os.makedirs(os.path.dirname(p.bin), exist_ok=True)
        put_file(os.path.join(bundle, "bin/hestia"), p.bin + ".staged", 0o755, destdir,
                 expect_sha256=listed["bin/hestia"][0])
        changed = True
        os.replace(p.bin + ".staged", p.bin)
        flip_link(p.shared, f"shared.builds/{engine}")
        flip_link(p.hooks, f"hooks.builds/{hooks_name}")
        write_json(p.current_build, deploy_record(p, m, listed), destdir)
        log(f"installed {build}: binary, engine {engine}, gate entry files for {', '.join(m.get('members') or [])}")
        restart(restart_cmd)
        wait_for(p.endpoint, build, ready_secs)
        gates_protected(p, destdir)
        # The release record is part of the transaction (Nova's review): a failure writing it
        # rolls everything back, and the rollback restores the previous record too.
        entry = {"build": build, "engine_digest": engine, "hooks_tree": hooks_name,
                 "manifest_sha256": m["_verified_manifest_sha256"],
                 "installed_at": int(time.time()), "previous": prev["build"],
                 "operator_uid": os.environ.get("SUDO_UID") or os.getuid()}
        write_json(record, entry, destdir)
    except (Failed, OSError, subprocess.SubprocessError) as e:
        if not changed:
            if os.path.lexists(p.bin + ".staged"):
                os.unlink(p.bin + ".staged")
            staged_tree = locals().get("hooks_dest")
            if staged_tree and os.path.isdir(staged_tree) and staged_tree != os.path.realpath(p.hooks):
                shutil.rmtree(staged_tree, ignore_errors=True)
            raise Failed(f"{e} (nothing live was changed)")
        log(f"FAILED: {e}; rolling back")
        rollback(p, prev, restart_cmd, ready_secs, destdir)
        raise Failed(str(e))

    # COMMITTED. What follows is housekeeping, with stated semantics: the release is installed,
    # running and recorded, so a failure here is reported as a warning and never rolls back.
    housekeeping = []
    try:
        with open(os.path.join(p.releases, "history.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps(entry, sort_keys=True) + "\n")
    except OSError as e:
        housekeeping.append(f"history.jsonl not appended: {e}")
    try:
        prune(p, keep_hooks={hooks_name, (prev["hooks"] or "").split("/")[-1]},
              keep_engines={engine, (prev["shared"] or "").split("/")[-1]})
    except OSError as e:
        housekeeping.append(f"old builds not pruned: {e}")
    for h in housekeeping:
        log(f"WARN {h} (the release itself is installed and recorded)")
    log(f"DEPLOYED {prev['build'] or 'none'} -> {build}")


def rollback(p, prev, restart_cmd, ready_secs, destdir):
    try:
        if prev["bin"] and os.path.isfile(p.prev_bin):
            put_file(p.prev_bin, p.bin, 0o755, destdir)
        for path, text in ((p.current_build, prev.get("record")), (prev["installed_path"], prev.get("installed"))):
            if text is not None:
                restore_text(path, text, destdir)
            elif os.path.isfile(path):
                os.unlink(path)
        for link, target in ((p.shared, prev["shared"]), (p.hooks, prev["hooks"])):
            if target:
                flip_link(link, target)
            elif os.path.islink(link):
                os.unlink(link)
        restart(restart_cmd)
        if prev["build"]:
            wait_for(p.endpoint, prev["build"], ready_secs)
            log(f"ROLLED BACK: running {prev['build']} again")
        else:
            log("ROLLED BACK: previous files restored; no previous build was recorded to check against")
    except Exception as e:  # the one place a second failure must still be reported, not raised over
        log(f"ROLLBACK INCOMPLETE: {e}. The service may be down: restore {p.prev_bin} by hand.")


def prune(p, keep_hooks, keep_engines):
    for base, names in ((p.hooks_builds, keep_hooks), (p.shared_builds, keep_engines)):
        if not os.path.isdir(base):
            continue
        entries = sorted((e for e in os.listdir(base) if not e.startswith(".")),
                         key=lambda e: os.stat(os.path.join(base, e)).st_mtime, reverse=True)
        for e in entries[KEEP_BUILDS:]:
            if e not in names:
                shutil.rmtree(os.path.join(base, e), ignore_errors=True)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("bundle")
    ap.add_argument("--expect", required=True, help="sha256 of the bundle's MANIFEST.json, as reviewed")
    ap.add_argument("--apply", action="store_true", help="install; without it, verify and print the plan only")
    ap.add_argument("--destdir", help="stage under this root as the current user (tests)")
    ap.add_argument("--restart-cmd", help="replace `systemctl restart hestia.service`; only with --destdir")
    ap.add_argument("--ready-secs", type=int, default=120)
    a = ap.parse_args(argv)

    if a.restart_cmd and not a.destdir:
        print("REFUSED: --restart-cmd is only accepted with --destdir", file=sys.stderr)
        return 2
    destdir = os.path.abspath(a.destdir) if a.destdir else None
    p = Paths(destdir)
    restart_cmd = ["sh", "-c", a.restart_cmd] if a.restart_cmd else ["systemctl", "restart", "hestia.service"]
    try:
        bundle, m, listed = verify_bundle(a.bundle, a.expect, destdir)
        verify_layout(p, destdir)
    except (Refused, OSError, ValueError) as e:
        print(f"REFUSED (nothing changed): {e}", file=sys.stderr)
        return 1
    print(f"bundle {bundle}\n  build {m['build']}, engine {m['engine_digest']}, {len(listed)} files, "
          f"members {', '.join(m.get('members') or [])}")
    print(f"plan:\n  {p.bin}  <- bin/hestia (previous kept as {p.prev_bin})"
          f"\n  {p.shared} -> shared.builds/{m['engine_digest']}"
          f"\n  {p.hooks} -> hooks.builds/{m['build']}"
          f"\n  restart: {' '.join(restart_cmd)}; wait for the daemon to answer as {m['build']}"
          f"\n  check: every gate entry file root's and not writable by others; roll back on any failure")
    if not a.apply:
        print("verified; nothing changed (add --apply to install)")
        return 0
    try:
        apply(p, bundle, m, listed, restart_cmd, a.ready_secs, destdir)
    except Failed as e:
        print(f"FAILED: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
