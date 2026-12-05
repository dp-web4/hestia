#!/usr/bin/env python3
"""git manager — one account publishes to GitHub; every other account asks it (M1: the skeleton).

dp, 2026-12-05: "everyone - seats, beings, human user accounts - would submit git requests to the manager that
checks the authorization and only pushes if gate is met, otherwise returns a reasoned refusal. no credential
access at user account level, the role runs as account with the access". This revives the July git-manager
role (shared-context forum, cbp, 2026-07-28; dp ruled for it 2026-08-01). The design is a private PRD.

WHAT M1 IS. The service and its surface, with NOTHING published: the manager holds no GitHub credential yet,
so `push` runs every mechanical check and answers what it WOULD publish (`published: false`). The law check
(is this member allowed this repository?) and the live push arrive in later slices. Callers can be built and
tested against this surface now, and a refusal already reads the way it will when it is real.

THE SURFACE. A unix socket any local account may connect to. The caller is known by the kernel
(SO_PEERCRED), never by what it says, except on an account the members file marks ASSERTING (today: the
operator's account, which every seat shares until each harness has an account of its own). There the request
must name `asserted_member`, and every record says `proof: asserted`, never `uid`.

One request per connection: a JSON header line, then `bundle_bytes` bytes of git bundle (for `push`), then one
JSON answer line. Commits travel as a bundle so the manager never reads a caller's tree and no caller writes
the manager's: no shared directory, no new ACL.

A REFUSAL NAMES ITS PREDICATE, WHAT WOULD SATISFY IT, AND A VERB THAT EXISTS (cbp, July: a deny that points
at a tool that exists nowhere is a wall with a sign on it). Every answer, refusals included, is a line in the
journal under the state directory; hestia receipts replace it when the manager has a member identity.

Usage:
    git_manager.py serve  --socket PATH --state DIR --members FILE --repo NAME=SOURCE [--repo ...]
    git_manager.py status --socket PATH [--repo NAME] [--as MEMBER]
    git_manager.py push   --socket PATH --repo NAME --branch BRANCH [--ref REF] [--base REF] [--as MEMBER] [--force]

The members file: {"uids": {"3000": "legion-being"}, "asserting_uids": [1000]}.
"""
from __future__ import annotations

import argparse
import fcntl
import importlib.util
import json
import os
import re
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path
from typing import Optional

HEADER_MAX = 64 * 1024
BUNDLE_MAX = 64 * 1024 * 1024
BLOB_MAX = 10 * 1024 * 1024
VERBS = ("status", "push")
PROTECTED = ("main", "master")
MEMBER_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
TRAILER_RE = re.compile(r"^(Seat|Being):\s*(\S+)\s*$", re.M)
ADVISORY = ("M1: nothing is published. The manager holds no GitHub credential yet; this is what it would "
            "publish once it does.")


class Refusal(Exception):
    """A reasoned no: which predicate failed, what would satisfy it, and the verb to call next."""

    def __init__(self, code: str, reason: str, predicate: Optional[str] = None,
                 to_satisfy: Optional[str] = None, next_: Optional[str] = None, detail=None):
        super().__init__(reason)
        self.code, self.reason, self.predicate = code, reason, predicate or code
        self.to_satisfy, self.next, self.detail = to_satisfy, next_, detail

    def answer(self) -> dict:
        a = {"ok": False, "code": self.code, "reason": self.reason, "predicate": self.predicate,
             "to_satisfy": self.to_satisfy, "next": self.next or "none exists"}
        if self.detail is not None:
            a["detail"] = self.detail
        return a


# ── the gate's own list of secret-shaped names ──────────────────────────────────────────────────────────────
# Imported, not copied: one list, so a name the gate refuses to read is a name the manager refuses to publish.
_core = None
GATE_CORE = Path(__file__).resolve().parents[1] / "plugins" / "_shared" / "hestia_gate_core.py"


def gate_core():
    global _core
    if _core is None:
        path = GATE_CORE
        spec = importlib.util.spec_from_file_location("hestia_gate_core", path)
        mod = importlib.util.module_from_spec(spec)
        sys.modules.setdefault("hestia_gate_core", mod)
        spec.loader.exec_module(mod)
        _core = mod
    return _core


def secret_shaped(path: str) -> Optional[str]:
    """The gate token this path matches, or None."""
    core, low = gate_core(), "/" + path.lower()
    for token in core.FORBIDDEN_DEFAULT:
        if core.forbidden_hit(token, low):
            return token
    return None


# ── git ─────────────────────────────────────────────────────────────────────────────────────────────────────
GIT_ENV = {"GIT_TERMINAL_PROMPT": "0", "GIT_CONFIG_NOSYSTEM": "1", "LC_ALL": "C"}


def git(repo: Path, *args: str, timeout: float = 120, check: bool = False) -> subprocess.CompletedProcess:
    r = subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, timeout=timeout,
                       env={**os.environ, **GIT_ENV})
    if check and r.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)}: {r.stderr.strip()}")
    return r


# ── who is asking ───────────────────────────────────────────────────────────────────────────────────────────
class Members:
    def __init__(self, uids: dict, asserting_uids):
        self.uids = {int(k): v for k, v in uids.items()}
        self.asserting = {int(u) for u in asserting_uids}
        for name in self.uids.values():
            if not MEMBER_RE.match(name):
                raise ValueError(f"members file: {name!r} is not a member name")

    @classmethod
    def load(cls, path: Path) -> "Members":
        d = json.loads(path.read_text())
        return cls(d.get("uids") or {}, d.get("asserting_uids") or [])

    def resolve(self, uid: int, asserted) -> tuple:
        """(member, proof). The uid decides; an asserting account must name a member, and is recorded as asserted."""
        if uid in self.uids:
            return self.uids[uid], "uid"
        if uid in self.asserting:
            if not asserted or not isinstance(asserted, str) or not MEMBER_RE.match(asserted):
                raise Refusal("member_not_named",
                              f"uid {uid} is shared by several agents, so the request must name which one asks.",
                              to_satisfy="send asserted_member (your seat or member name, e.g. legion-claude)",
                              next_="the same request with --as MEMBER")
            return asserted, "asserted"
        raise Refusal("unknown_caller", f"uid {uid} is not a member this manager knows.",
                      to_satisfy="the operator adds the account to the manager's members file",
                      next_="none exists for the caller; ask the operator")


# ── the manager ─────────────────────────────────────────────────────────────────────────────────────────────
class Manager:
    def __init__(self, state: Path, repos: dict, members: Members, bundle_max: int = BUNDLE_MAX,
                 blob_max: int = BLOB_MAX, fetch: bool = True):
        self.state, self.repos, self.members = Path(state), dict(repos), members
        self.bundle_max, self.blob_max, self.fetch = bundle_max, blob_max, fetch
        (self.state / "mirrors").mkdir(parents=True, exist_ok=True)
        (self.state / "incoming").mkdir(parents=True, exist_ok=True)
        os.chmod(self.state / "incoming", 0o700)
        self.journal = self.state / "journal.jsonl"
        self._locks: dict = {}
        self._locks_guard = threading.Lock()

    def lock(self, repo: str) -> threading.Lock:
        with self._locks_guard:
            return self._locks.setdefault(repo, threading.Lock())

    def mirror(self, name: str) -> tuple:
        """(path, note): a bare copy of the repository's BRANCHES, refreshed when it can be. A failed refresh is a
        note, not a refusal. Branches only: a `--mirror` of a GitHub repository also takes every refs/pull/*."""
        path = self.state / "mirrors" / f"{name}.git"
        if not path.exists():
            r = subprocess.run(["git", "clone", "-q", "--bare", self.repos[name], str(path)],
                               capture_output=True, text=True, timeout=600, env={**os.environ, **GIT_ENV})
            if r.returncode != 0:
                raise Refusal("mirror_unavailable", f"the manager could not clone {name}: {r.stderr.strip()[-300:]}",
                              to_satisfy="the repository source is reachable from the manager's account",
                              next_="status, later; tell the operator if it persists")
            git(path, "config", "remote.origin.fetch", "+refs/heads/*:refs/heads/*", check=True)
            return path, None
        if self.fetch:
            r = git(path, "fetch", "-q", "--prune", "origin", timeout=300)
            if r.returncode != 0:
                return path, f"mirror refresh failed, checks ran on the last copy: {r.stderr.strip()[-200:]}"
        return path, None

    def record(self, entry: dict) -> None:
        with open(self.journal, "a") as f:
            fcntl.flock(f, fcntl.LOCK_EX)
            f.write(json.dumps(entry, sort_keys=True) + "\n")
            f.flush()

    # -- one request ---------------------------------------------------------------------------------------
    def handle(self, uid: int, header: dict, bundle: Optional[Path]) -> dict:
        rid = uuid.uuid4().hex[:16]
        entry = {"id": rid, "at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "uid": uid,
                 "verb": header.get("verb"), "repo": header.get("repo"), "branch": header.get("branch")}
        checks: list = []
        try:
            member, proof = self.members.resolve(uid, header.get("asserted_member"))
            entry.update(member=member, proof=proof)
            verb = header.get("verb")
            if verb == "status":
                answer = self.status(member, proof, header)
            elif verb == "push":
                answer = self.push(member, header, bundle, checks)
            else:
                raise Refusal("unknown_verb", f"{verb!r} is not a verb this manager has.",
                              to_satisfy=f"one of: {', '.join(VERBS)}", next_="status")
        except Refusal as r:
            answer = r.answer()
        except Exception as e:  # a fault is an answer too, never a dropped connection
            answer = Refusal("manager_fault", f"the manager failed: {type(e).__name__}: {e}",
                             next_="retry once; then tell the operator").answer()
        answer["request"] = rid
        entry.update(checks=checks, answer=answer)
        self.record(entry)
        return answer

    def status(self, member: str, proof: str, header: dict) -> dict:
        mine = []
        if self.journal.exists():
            for line in self.journal.read_text().splitlines()[-200:]:
                e = json.loads(line)
                if e.get("member") == member:
                    mine.append({k: e.get(k) for k in ("id", "at", "verb", "repo", "branch")}
                                | {"ok": e["answer"].get("ok"), "code": e["answer"].get("code")})
        repos = {}
        for name in ([header["repo"]] if header.get("repo") in self.repos else sorted(self.repos)):
            path = self.state / "mirrors" / f"{name}.git"
            repos[name] = {"mirrored": path.exists()}
            if path.exists():
                head = git(path, "symbolic-ref", "--short", "HEAD")
                repos[name]["default_branch"] = head.stdout.strip() or None
        return {"ok": True, "member": member, "proof": proof, "prefix": f"{member}/", "publishes": False,
                "mode": ADVISORY, "verbs": list(VERBS), "repos": repos, "recent": mine[-5:]}

    def push(self, member: str, header: dict, bundle: Optional[Path], checks: list) -> dict:
        def passed(name, detail=None):
            checks.append({"predicate": name, "ok": True, **({"detail": detail} if detail else {})})

        def failed(r: Refusal):
            checks.append({"predicate": r.predicate, "ok": False, "code": r.code})
            raise r

        name, branch, force = header.get("repo"), header.get("branch") or "", bool(header.get("force"))
        if name not in self.repos:
            failed(Refusal("unknown_repo", f"{name!r} is not a repository this manager publishes.",
                           to_satisfy=f"one of: {', '.join(sorted(self.repos)) or '(none configured)'}",
                           next_="status"))
        passed("known_repo")
        if not branch or subprocess.run(["git", "check-ref-format", "--branch", branch],
                                        capture_output=True).returncode != 0:
            failed(Refusal("bad_branch", f"{branch!r} is not a valid branch name.", predicate="branch_name",
                           to_satisfy="a branch name git accepts", next_="push with --branch MEMBER/NAME"))
        if branch in PROTECTED:
            failed(Refusal("default_branch", f"the manager never publishes to {branch}; main is the supervisor's.",
                           predicate="not_default_branch", to_satisfy=f"a branch under {member}/, then a PR",
                           next_=f"push --branch {member}/<name>"))
        if not branch.startswith(f"{member}/"):
            failed(Refusal("not_your_prefix", f"{branch!r} is outside {member}/, so it could overwrite someone "
                           f"else's work.", predicate="own_prefix", to_satisfy=f"a branch under {member}/",
                           next_=f"push --branch {member}/{branch.rsplit('/', 1)[-1]}"))
        passed("own_prefix")
        if bundle is None:
            failed(Refusal("bundle_missing", "a push carries its commits as a git bundle; none arrived.",
                           predicate="bundle", to_satisfy="bundle_bytes > 0, followed by the bundle",
                           next_="push (the client makes the bundle)"))
        with self.lock(name):
            mirror, note = self.mirror(name)
            default = git(mirror, "symbolic-ref", "--short", "HEAD").stdout.strip()
            if branch == default:
                failed(Refusal("default_branch", f"{branch} is this repository's default branch.",
                               predicate="not_default_branch", to_satisfy=f"a branch under {member}/",
                               next_=f"push --branch {member}/<name>"))
            passed("not_default_branch", default)
            v = git(mirror, "bundle", "verify", str(bundle))
            if v.returncode != 0:
                failed(Refusal("bundle_prerequisites_missing",
                               "the bundle builds on commits the manager's copy does not have.",
                               predicate="bundle", to_satisfy=f"fetch, rebase onto origin/{default}, bundle again",
                               next_="push --base origin/" + default, detail=v.stderr.strip()[-400:]))
            heads = [ln.split()[0] for ln in git(mirror, "bundle", "list-heads", str(bundle)).stdout.splitlines()
                     if ln.strip()]
            if len(set(heads)) != 1:
                failed(Refusal("bundle_heads", f"the bundle carries {len(set(heads))} heads; a push publishes one.",
                               predicate="bundle", to_satisfy="bundle exactly one ref", next_="push --ref REF"))
            head = heads[0]
            passed("bundle", head)
            quarantine = f"refs/quarantine/{uuid.uuid4().hex[:12]}"
            try:
                git(mirror, "fetch", "-q", str(bundle), f"{head}:{quarantine}", check=True)
                return self._check_range(mirror, member, name, branch, head, quarantine, force, note, passed,
                                         failed)
            finally:
                git(mirror, "update-ref", "-d", quarantine)

    def _check_range(self, mirror, member, name, branch, head, quarantine, force, note, passed, failed) -> dict:
        new = git(mirror, "rev-list", quarantine, "--not", "--branches", check=True).stdout.split()
        if not new:
            failed(Refusal("nothing_to_publish", "every commit in the bundle is already published.",
                           predicate="new_commits", to_satisfy="at least one new commit", next_="status"))
        passed("new_commits", f"{len(new)} new")
        existing = git(mirror, "rev-parse", "-q", "--verify", f"refs/heads/{branch}").stdout.strip()
        forced = False
        if existing and git(mirror, "merge-base", "--is-ancestor", existing, head).returncode != 0:
            if not force:
                failed(Refusal("non_fast_forward", f"{branch} is at {existing[:12]}, which the new head does not "
                               "contain.", predicate="fast_forward",
                               to_satisfy="build on the published branch, or force (your own prefix only)",
                               next_="push --force"))
            forced = True
        passed("fast_forward", "forced on own prefix" if forced else None)
        log = git(mirror, "log", "--format=%H%x00%B%x1e", quarantine, "--not", "--branches", check=True).stdout
        unattributed = []
        for rec in filter(None, (r.strip("\n") for r in log.split("\x1e"))):
            sha, _, body = rec.partition("\x00")
            if member not in {m.group(2) for m in TRAILER_RE.finditer(body)}:
                unattributed.append(sha[:12])
        if unattributed:
            failed(Refusal("unattributed", f"{len(unattributed)} commit(s) carry no Seat: or Being: trailer "
                           f"naming {member}.", predicate="attributed",
                           to_satisfy=f"a trailer line 'Seat: {member}' or 'Being: {member}' on each commit",
                           next_="amend the commits, then push", detail=unattributed[:20]))
        passed("attributed")
        names = git(mirror, "log", "--format=", "--name-only", "--diff-filter=AMR", quarantine, "--not",
                    "--branches", check=True).stdout.split("\n")
        hits = sorted({(p, t) for p in names if p for t in [secret_shaped(p)] if t})
        if hits:
            failed(Refusal("secret_shaped_path", f"{len(hits)} path(s) match a name the gate treats as secret.",
                           predicate="no_secret_paths", to_satisfy="remove those files from the commits",
                           next_="rewrite the commits, then push", detail=[p for p, _ in hits][:20]))
        passed("no_secret_paths")
        objs = git(mirror, "rev-list", "--objects", quarantine, "--not", "--branches", check=True).stdout
        batch = subprocess.run(["git", "-C", str(mirror), "cat-file",
                                "--batch-check=%(objecttype) %(objectsize) %(rest)"],
                               input=objs, capture_output=True, text=True, env={**os.environ, **GIT_ENV},
                               check=True).stdout
        big = []
        for ln in batch.splitlines():
            kind, size, *rest = ln.split(" ", 2)
            if kind == "blob" and int(size) > self.blob_max:
                big.append(f"{rest[0] if rest else '?'} ({int(size)} bytes)")
        if big:
            failed(Refusal("file_too_large", f"{len(big)} file(s) exceed {self.blob_max} bytes.",
                           predicate="size", to_satisfy="keep large files out of the repository",
                           next_="rewrite the commits, then push", detail=big[:20]))
        passed("size")
        answer = {"ok": True, "published": False, "mode": ADVISORY,
                  "would": {"repo": name, "branch": branch, "head": head, "commits": len(new), "force": forced}}
        if note:
            answer["note"] = note
        return answer


# ── the socket ──────────────────────────────────────────────────────────────────────────────────────────────
def peer_uid(sock: socket.socket) -> int:
    _pid, uid, _gid = struct.unpack("3i", sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED,
                                                          struct.calcsize("3i")))
    return uid


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        mgr: Manager = self.server.manager
        uid = peer_uid(self.request)
        line = self.rfile.readline(HEADER_MAX + 1)
        try:
            if len(line) > HEADER_MAX or not line.endswith(b"\n"):
                raise Refusal("bad_request", "the request header is missing, unterminated, or too long.",
                              to_satisfy=f"one JSON line under {HEADER_MAX} bytes", next_="status")
            header = json.loads(line)
            if not isinstance(header, dict):
                raise Refusal("bad_request", "the request header is not a JSON object.", next_="status")
            n = int(header.get("bundle_bytes") or 0)
            if n < 0 or n > mgr.bundle_max:
                raise Refusal("bundle_too_large", f"the bundle is {n} bytes; the limit is {mgr.bundle_max}.",
                              predicate="size", to_satisfy="a smaller change, or large files kept out",
                              next_="split the change, then push")
        except Refusal as r:
            answer = r.answer()
            mgr.record({"at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "uid": uid, "answer": answer})
            self._reply(answer)
            return
        except (ValueError, TypeError) as e:
            answer = Refusal("bad_request", f"the request header is not JSON: {e}", next_="status").answer()
            mgr.record({"at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "uid": uid, "answer": answer})
            self._reply(answer)
            return
        bundle = None
        if n:
            fd, name = tempfile.mkstemp(dir=mgr.state / "incoming", suffix=".bundle")
            bundle = Path(name)
            with os.fdopen(fd, "wb") as f:
                left = n
                while left:
                    chunk = self.rfile.read(min(left, 1 << 20))
                    if not chunk:
                        break
                    f.write(chunk)
                    left -= len(chunk)
            if left:
                bundle.unlink(missing_ok=True)
                self._reply(Refusal("bad_request", f"the connection closed {left} bytes short of the bundle.",
                                    next_="push again").answer())
                return
        try:
            self._reply(mgr.handle(uid, header, bundle))
        finally:
            if bundle:
                bundle.unlink(missing_ok=True)

    def _reply(self, answer: dict):
        self.wfile.write((json.dumps(answer) + "\n").encode())


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True


def make_server(path: str, manager: Manager) -> Server:
    p = Path(path)
    if p.is_socket():
        p.unlink()
    srv = Server(path, Handler)
    os.chmod(path, 0o666)  # any local account may ASK; the kernel says who asked
    srv.manager = manager
    return srv


# ── the client ──────────────────────────────────────────────────────────────────────────────────────────────
def request(sock_path: str, header: dict, bundle: Optional[Path] = None, timeout: float = 600) -> dict:
    header = dict(header, bundle_bytes=bundle.stat().st_size if bundle else 0)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(timeout)
        try:
            s.connect(sock_path)
        except OSError as e:
            return {"ok": False, "code": "manager_unreachable",
                    "reason": f"the git manager is not answering at {sock_path}: {e.strerror or e}",
                    "next": "systemctl status git-manager (the operator); nothing was published by any route"}
        try:
            s.sendall((json.dumps(header) + "\n").encode())
            if bundle:
                with open(bundle, "rb") as f:
                    while chunk := f.read(1 << 20):
                        s.sendall(chunk)
            s.shutdown(socket.SHUT_WR)
        except (BrokenPipeError, ConnectionResetError):
            pass  # the manager answered early (a refusal before the bundle, e.g. over the cap): read it
        data = b""
        try:
            while chunk := s.recv(65536):
                data += chunk
        except ConnectionResetError:
            pass
    return json.loads(data.decode() or '{"ok": false, "code": "no_answer"}')


def client_push(args) -> dict:
    cwd = Path.cwd()
    base = args.base
    if not base:
        r = git(cwd, "rev-parse", "--abbrev-ref", "origin/HEAD")
        base = r.stdout.strip() if r.returncode == 0 else "origin/main"
    with tempfile.TemporaryDirectory() as td:
        bundle = Path(td) / "push.bundle"
        r = git(cwd, "bundle", "create", str(bundle), f"{base}..{args.ref}")
        if r.returncode != 0:
            return {"ok": False, "code": "bundle_failed", "reason": r.stderr.strip()[-400:],
                    "next": "check --base and --ref; nothing was sent"}
        header = {"verb": "push", "repo": args.repo, "branch": args.branch, "force": args.force}
        if args.as_member:
            header["asserted_member"] = args.as_member
        return request(args.socket, header, bundle)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sv = sub.add_parser("serve")
    sv.add_argument("--socket", required=True)
    sv.add_argument("--state", required=True)
    sv.add_argument("--members", required=True)
    sv.add_argument("--repo", action="append", default=[], help="NAME=SOURCE (a URL or a path)")
    sv.add_argument("--gate-core", help="hestia_gate_core.py, when not at ../plugins/_shared from this file")
    for name in ("status", "push"):
        p = sub.add_parser(name)
        p.add_argument("--socket", required=True)
        p.add_argument("--repo")
        p.add_argument("--as", dest="as_member")
        if name == "push":
            p.add_argument("--branch", required=True)
            p.add_argument("--ref", default="HEAD")
            p.add_argument("--base")
            p.add_argument("--force", action="store_true")
    args = ap.parse_args(argv)
    if args.cmd == "serve":
        global GATE_CORE
        if args.gate_core:
            GATE_CORE = Path(args.gate_core)
        gate_core()  # fail at start, not on the first push, if the list it refuses by is missing
        repos = dict(r.split("=", 1) for r in args.repo)
        mgr = Manager(Path(args.state), repos, Members.load(Path(args.members)))
        srv = make_server(args.socket, mgr)
        print(f"git-manager: {ADVISORY} Listening on {args.socket}; repos: {', '.join(sorted(repos)) or 'none'}",
              flush=True)
        srv.serve_forever()
        return 0
    if args.cmd == "status":
        header = {"verb": "status", "repo": args.repo}
        if args.as_member:
            header["asserted_member"] = args.as_member
        answer = request(args.socket, header)
    else:
        answer = client_push(args)
    print(json.dumps(answer, indent=2))
    return 0 if answer.get("ok") else 1


if __name__ == "__main__":
    sys.exit(main())
