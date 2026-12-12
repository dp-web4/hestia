#!/usr/bin/env python3
"""git manager — one account publishes to GitHub; every other account asks it (M1: the skeleton).

dp, 2026-12-05: "everyone - seats, beings, human user accounts - would submit git requests to the manager that
checks the authorization and only pushes if gate is met, otherwise returns a reasoned refusal. no credential
access at user account level, the role runs as account with the access". This revives the July git-manager
role (shared-context forum, cbp, 2026-07-28; dp ruled for it 2026-08-01). The design is a private PRD; its r2
reviews (cbp, nomad, sprout) set what M1 checks.

WHAT M1 IS. The service and its surface, with NOTHING published: the manager holds no GitHub credential yet,
so `push` runs every mechanical check and answers what it WOULD publish (`published: false`). The law is an
interface; its refusal shape, `law.unavailable`, is fixed.

M2 PUTS HESTIA BEHIND IT (`serve --hestia-socket`, class HestiaLaw). The manager connects to hestia's unix socket
as its own member and asks `hestia_gate_evaluate_member`: may this member do `git_publish` on
`github:OWNER/REPO:branch:BRANCH`? hestia answers only an asker the kernel attributed (the operator maps the
manager's uid in hestia's caller-uids.json). Allow needs a RULE: a default allow, with no rule naming the act, is
a deny (`law_default`), because a society's default answers for acts nobody legislated. Anything that is not the
law speaking about the requester (no socket, a daemon starting, the asker refused) is `law.unavailable`, never a
deny. Still advisory: nothing is published. Without `--hestia-socket` it is M1, `law: not consulted`.

THE SURFACE. A unix socket any local account may connect to. The caller is known by the kernel
(SO_PEERCRED), never by what it says. The exception is an account the members file marks ASSERTING (today:
the operator's, which every seat shares until each harness has an account of its own). There the request
must name `asserted_member`, the name must be on the members file's ASSERTABLE list, a member that has its own
account can never be asserted, an asserted caller cannot force-push, and every record says `proof: asserted`.
FOR SEATS, UNTIL THEY HAVE ACCOUNTS, THE MANAGER IS A RECORD, NOT A BOUNDARY: the shared account still holds
the operator's own credential.

The peer uid is only true when the manager runs as a SYSTEM unit with no user namespace: under `--user`, or
with `PrivateUsers=`, other accounts read as the overflow uid 65534 (hestia #1784).

One request per connection: a JSON header line, then `bundle_bytes` bytes of git bundle (for `push`), then one
JSON answer line. Commits travel as a bundle so the manager never reads a caller's tree and no caller writes
the manager's: no shared directory, no new ACL. The manager refreshes its copy BEFORE verifying a bundle, so a
missing prerequisite is real, not stale.

THE CHECKS read every new commit on its own, against each of its parents, merges included: a file added in
one commit and deleted in the next was still published in the first. "New" means reachable from the bundle's
head and from no ref the manager's copy holds.

A REFUSAL NAMES ITS PREDICATE, WHAT WOULD SATISFY IT, AND A VERB THAT EXISTS (cbp, July: a deny that points
at a tool that exists nowhere is a wall with a sign on it). A content hit names the file and line, never the
matched text. Every answer, refusals included, is a line in the journal under the state directory; hestia
receipts replace it when the manager has a member identity.

Usage:
    git_manager.py serve  --socket PATH --state DIR --members FILE --repo NAME=SOURCE [--repo ...]
    git_manager.py status --socket PATH [--repo NAME] [--as MEMBER]
    git_manager.py push   --socket PATH --repo NAME --branch BRANCH [--ref REF] [--base REF] [--as MEMBER] [--force]

The members file:
    {"uids": {"3000": "legion-being"}, "asserting_uids": [1000], "assertable": ["legion-claude"],
     "emails": {"legion-being": "<its noreply address>", "legion-claude": "<its noreply address>"}}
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
BUNDLE_MAX = 20 * 1024 * 1024     # under GitHub's ~25 MiB push cutoff (sprout, r2)
BLOB_MAX = 10 * 1024 * 1024
VERBS = ("status", "push")
PROTECTED = ("main", "master")
MEMBER_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
TRAILER_RE = re.compile(r"^(Seat|Being):\s*(\S+)\s*$", re.M)
# Reachable from no ref the copy holds, the bundle's own quarantine ref excepted.
UNPUBLISHED = ("--not", "--exclude=refs/quarantine/*", "--all")
ADVISORY = ("M1: nothing is published. The manager holds no GitHub credential yet; this is what it would "
            "publish once it does.")

# Token-shaped strings in ADDED lines (nomad, r2). Patterns, not a model; a hit is named by file and line only.
TOKEN_SHAPES = (
    ("github-token", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{36,}")),
    ("github-pat", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{50,}")),
    ("aws-access-key", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("private-key-block", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
    ("slack-token", re.compile(r"\bxox[abprs]-[A-Za-z0-9-]{10,}")),
    ("anthropic-key", re.compile(r"\bsk-ant-[A-Za-z0-9_-]{20,}")),
)
HUNK_RE = re.compile(r"^@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")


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
        spec = importlib.util.spec_from_file_location("hestia_gate_core", GATE_CORE)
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


_C_ESCAPES = {"n": b"\n", "t": b"\t", '"': b'"', "\\": b"\\", "a": b"\a", "b": b"\b", "f": b"\f", "r": b"\r",
              "v": b"\v"}


def git_unquote(s: str) -> str:
    """A path as git prints it in a patch header, decoded. Git C-quotes a path holding non-ASCII bytes, a tab, a
    quote or a backslash (`"b/caf\\303\\251.txt"`), and a check reading the quoted text sees a different name
    (Nova, HOLD on #1812). Unquoted input is returned as it is."""
    if len(s) < 2 or not (s.startswith('"') and s.endswith('"')):
        return s
    body, out, i = s[1:-1], bytearray(), 0
    while i < len(body):
        c = body[i]
        if c == "\\" and i + 1 < len(body):
            n = body[i + 1]
            if n in "01234567":
                out.append(int(body[i + 1:i + 4], 8) & 0xFF)
                i += 4
                continue
            out += _C_ESCAPES.get(n, n.encode())
            i += 2
            continue
        out += c.encode()
        i += 1
    return out.decode("utf-8", "surrogateescape")


def changed_paths(mirror: Path, diff_filter: str, *rev: str) -> list:
    """Every path a new commit changes against each of its parents, as git stores it: NUL-separated (`-z`), so no
    name is ever quoted, and `--no-renames`, so a rename is a delete plus an add."""
    # Each commit's record is a lone \x01 header, then exactly ONE \n before its first path. Strip that one byte and
    # nothing else: a path may itself begin with a newline (Nova, #1812 P3), and lstrip would rename it.
    out = git(mirror, "log", "-m", "-z", "--no-renames", "--format=%x01", "--name-only",
              f"--diff-filter={diff_filter}", *rev, check=True).stdout
    paths, after_header = [], False
    for tok in out.split("\0"):
        if tok == "\x01":
            after_header = True
            continue
        if after_header and tok.startswith("\n"):
            tok = tok[1:]
        after_header = False
        if tok:
            paths.append(tok)
    return paths


def blob_paths(mirror: Path, *rev: str) -> dict:
    """{blob id: a path it was written at} for the new commits, from NUL-framed `--raw` records
    (`:<mode> <mode> <old> <new> <status>` NUL `<path>` NUL), so no name is quoted or split."""
    out = git(mirror, "log", "-m", "-z", "--no-renames", "--format=%x01", "--raw", "--no-abbrev", *rev,
              check=True).stdout
    where, meta = {}, None
    for tok in out.split("\0"):
        if meta is not None:                       # the token after a record's metadata is its path, byte for byte
            if len(meta) >= 4:
                where.setdefault(meta[3], tok)
            meta = None
        elif tok.startswith(":") or tok.startswith("\n:"):
            meta = tok[1:].split(" ") if tok.startswith("\n") else tok.split(" ")   # one separator after a header
    return where


def git(repo: Path, *args: str, timeout: float = 120, check: bool = False) -> subprocess.CompletedProcess:
    """git's output as git framed it. Captured as BYTES and decoded explicitly: `text=True` applies Python's
    universal newlines, which turn a carriage return inside a line into a line break, so a hunk counted from its
    header ran out early and skipped real added lines (Nova, HOLD on #1812)."""
    r = subprocess.run(["git", "-C", str(repo), *args], capture_output=True, timeout=timeout,
                       env={**os.environ, **GIT_ENV})
    r.stdout = r.stdout.decode("utf-8", "surrogateescape")
    r.stderr = r.stderr.decode("utf-8", "surrogateescape")
    if check and r.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)}: {r.stderr.strip()}")
    return r


# ── who is asking ───────────────────────────────────────────────────────────────────────────────────────────
class Members:
    def __init__(self, uids: dict, asserting_uids=(), assertable=(), emails: Optional[dict] = None,
                 roles: Optional[dict] = None):
        self.uids = {int(k): v for k, v in uids.items()}
        self.asserting = {int(u) for u in asserting_uids}
        self.assertable = set(assertable)
        self.emails = dict(emails or {})
        # The hestia constellation role each member is asked about in (M2). Operator-written, like the rest of
        # this file: hestia keeps no record of the role a member that is not connected would declare.
        self.roles = dict(roles or {})
        for name in [*self.uids.values(), *self.assertable]:
            if not MEMBER_RE.match(name):
                raise ValueError(f"members file: {name!r} is not a member name")
        both = self.assertable & set(self.uids.values())
        if both:
            raise ValueError(f"members file: {sorted(both)} have their own account and cannot also be assertable")

    @classmethod
    def load(cls, path: Path) -> "Members":
        d = json.loads(path.read_text())
        return cls(d.get("uids") or {}, d.get("asserting_uids") or [], d.get("assertable") or [],
                   d.get("emails") or {}, d.get("roles") or {})

    def resolve(self, uid: int, asserted) -> tuple:
        """(member, proof). The uid decides. An asserting account must name an ASSERTABLE member, and is recorded
        as asserted; a member with an account of its own is never assertable (cbp, r2)."""
        if uid in self.uids:
            return self.uids[uid], "uid"
        if uid in self.asserting:
            if not asserted or not isinstance(asserted, str) or not MEMBER_RE.match(asserted):
                raise Refusal("member_not_named",
                              f"uid {uid} is shared by several agents, so the request must name which one asks.",
                              to_satisfy="send asserted_member (your seat name, e.g. legion-claude)",
                              next_="the same request with --as MEMBER")
            if asserted in self.uids.values():
                raise Refusal("not_assertable", f"{asserted} has an account of its own; only that account can "
                              f"act as {asserted}.", to_satisfy=f"ask from {asserted}'s own account",
                              next_="none exists from this account")
            if asserted not in self.assertable:
                raise Refusal("not_assertable", f"{asserted} is not a member this account may speak for.",
                              to_satisfy="the operator lists it as assertable, or gives it an account",
                              next_="none exists for the caller; ask the operator")
            return asserted, "asserted"
        raise Refusal("unknown_caller", f"uid {uid} is not a member this manager knows.",
                      to_satisfy="the operator adds the account to the manager's members file",
                      next_="none exists for the caller; ask the operator")


# ── the law ─────────────────────────────────────────────────────────────────────────────────────────────────
class LawUnavailable(Exception):
    pass


class _TransportExpired(LawUnavailable):
    """The daemon answered 404 to the cached MCP session id: one fresh initialize may recover."""


class NoLaw:
    """M1: no law is consulted yet. M2 puts hestia behind this interface: `ready()` answers only when a policy
    query does (a socket connect is not readiness), and `decide()` returns (allowed, rule_id) or raises
    LawUnavailable. A degraded gate is unavailable, never a deny (sprout, r2)."""

    def ready(self) -> bool:
        return True

    def decide(self, member: str, verb: str, target: str):
        return None


LAW_VERB = {"push": "git_publish"}  # the PRD's category; a law rule names it in `tools`


def law_resource(name: str, source: str) -> str:
    """The law's name for a repository: `github:OWNER/REPO` when the source is GitHub, else `repo:NAME`. A rule
    targets `github:dp-web4/SAGE:branch:legion-being/**`; the source URL, not the caller, decides the name."""
    m = re.match(r"^(?:git@github\.com:|ssh://git@github\.com/|https://github\.com/)([\w.-]+/[\w.-]+?)(?:\.git)?/?$",
                 source or "")
    return f"github:{m.group(1)}" if m else f"repo:{name}"


class HestiaLaw:
    """M2: the law behind the interface. Asks hestia over its unix socket, as the manager's own member, with
    `hestia_gate_evaluate_member`, which answers only an asker the kernel attributed (SO_PEERCRED and the
    operator's caller-uids.json).

    - **Allow needs a rule** (R6 default deny): the answer allows only when the verdict is `allow` AND a rule id
      decided it. A default-allow society with nothing naming `git_publish` is a deny, `law_default`.
    - **Unavailable is never a deny** (R6): a socket that will not connect, a daemon that does not answer, an
      answer that is not a readable evaluation, or a refusal of the ASKER (unproven, unattributed) all raise
      LawUnavailable. None of those is the law speaking about the requester.
    - **Ready** means a policy query answered, not that a socket connected (sprout, r2): `ready()` asks one.
    """

    TOOL = "hestia_gate_evaluate_member"

    def __init__(self, socket_path: str, member: str = "git-manager", roles: Optional[dict] = None,
                 timeout: float = 10.0):
        self.socket_path, self.member, self.roles, self.timeout = socket_path, member, dict(roles or {}), timeout
        self._session: Optional[str] = None
        self._mcp: Optional[str] = None
        self._id = 0
        self._guard = threading.Lock()

    # -- transport: JSON-RPC over HTTP over the unix socket, stdlib only ------------------------------------------
    def _post(self, body: dict, notify: bool = False) -> dict:
        import http.client

        class _Conn(http.client.HTTPConnection):
            def connect(conn):  # noqa: N805
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                s.settimeout(self.timeout)
                s.connect(self.socket_path)
                conn.sock = s

        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        if self._mcp:
            headers["mcp-session-id"] = self._mcp
        c = _Conn("localhost", timeout=self.timeout)
        try:
            c.request("POST", "/mcp", body=json.dumps(body).encode(), headers=headers)
            r = c.getresponse()
            text = r.read().decode("utf-8", "replace").strip()
            if r.status == 404 and self._mcp:
                # the daemon no longer knows the transport session (it restarted, or the session expired):
                # both cached ids are dead. Forget them so the caller can initialize afresh.
                self._mcp, self._session = None, None
                raise _TransportExpired("hestia forgot the manager's MCP session (HTTP 404)")
            if r.status >= 400:
                raise LawUnavailable(f"hestia answered HTTP {r.status}")
            self._mcp = self._mcp or r.getheader("mcp-session-id")
        except (OSError, http.client.HTTPException) as e:
            raise LawUnavailable(f"hestia's socket {self.socket_path}: {e}") from None
        finally:
            c.close()
        if notify:
            return {}
        if not text.startswith("{"):  # an SSE stream: the last data line carries the reply
            text = next((ln[5:].strip() for ln in reversed(text.splitlines()) if ln.startswith("data:")), "")
        try:
            return json.loads(text) if text else {}
        except json.JSONDecodeError:
            raise LawUnavailable("hestia's reply was not JSON") from None

    def _call(self, name: str, arguments: dict) -> dict:
        self._id += 1
        rpc = self._post({"jsonrpc": "2.0", "id": self._id, "method": "tools/call",
                          "params": {"name": name, "arguments": arguments}})
        result = rpc.get("result") or {}
        if rpc.get("error") or result.get("isError"):
            raise LawUnavailable(f"{name} failed: {json.dumps(rpc.get('error') or result)[:300]}")
        if isinstance(result.get("structuredContent"), dict):
            return result["structuredContent"]
        for block in result.get("content") or []:
            if isinstance(block, dict) and block.get("type") == "text":
                try:
                    return json.loads(block.get("text", ""))
                except json.JSONDecodeError:
                    pass
        raise LawUnavailable(f"{name} gave no readable answer")

    def _connect(self) -> str:
        self._mcp, self._session = None, None
        self._id += 1
        init = self._post({"jsonrpc": "2.0", "id": self._id, "method": "initialize",
                           "params": {"protocolVersion": "2025-03-26", "capabilities": {},
                                      "clientInfo": {"name": "git-manager", "version": "m2"}}})
        if "result" not in init:
            raise LawUnavailable("hestia did not complete the MCP handshake (starting, or replaying its chain)")
        self._post({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}, notify=True)
        out = self._call("hestia_connect", {"plugin_id": self.member, "host_agent": "git-manager"})
        if not out.get("sessionId"):
            err = (out.get("_hestia_error") or {}).get("code") or "no session"
            raise LawUnavailable(f"hestia would not connect {self.member}: {err}")
        if (out.get("caller") or {}).get("basis") not in (None, "peercred"):
            raise LawUnavailable(f"hestia saw {self.member} as {out['caller'].get('basis')}, not peercred: the "
                                 f"operator maps the manager's uid in caller-uids.json")
        self._session = out["sessionId"]
        return self._session

    def _evaluate(self, subject: str, target: str, tool: str) -> dict:
        args = {"subject": subject, "subject_role": self.roles.get(subject, ""), "tool_name": tool,
                "target": target}
        # One reconnect, for either way a daemon forgets the manager: the MCP transport session (HTTP 404, after a
        # restart or expiry) or the hestia session (gate_evaluate_unattributed). A second failure is unavailable.
        for attempt in (0, 1):
            try:
                session = self._session or self._connect()
                out = self._call(self.TOOL, {**args, "session_id": session})
            except _TransportExpired:
                if attempt == 0:
                    continue
                raise
            code = (out.get("_hestia_error") or {}).get("code")
            if code == "hestia.gate_evaluate_unattributed" and attempt == 0:
                self._session = None
                continue
            if code:
                raise LawUnavailable(f"hestia refused the manager's question ({code}): "
                                     f"{(out['_hestia_error'].get('message') or '')[:200]}")
            if "context" not in out or "verdict" not in out["context"]:
                raise LawUnavailable("hestia's answer carried no verdict")
            return out
        raise LawUnavailable("hestia did not keep the manager's session")

    # -- the interface Manager uses --------------------------------------------------------------------------------
    def ready(self) -> bool:
        with self._guard:
            # about ANOTHER subject, not itself: asking about others is what the operator must have granted
            # (law_askers), and ready means the question a push needs would be answered
            self._evaluate(f"{self.member}:readiness-probe", "readiness:probe", "git_manager_ready")
            return True

    def decide(self, member: str, verb: str, target: str):
        """(allowed, basis, answer). `basis` is the deciding rule id, or `law_default` when no rule decided."""
        with self._guard:
            out = self._evaluate(member, target, LAW_VERB.get(verb, f"git_{verb}"))
        ctx = out["context"]
        rule = ctx.get("rule")
        allowed = ctx.get("verdict") == "allow" and bool(rule)
        evidence = {"verdict": ctx.get("verdict"), "law_rule": rule, "law_reason": ctx.get("reason"),
                    "role": out.get("subject", {}).get("role"),
                    "role_normalized": out.get("subject", {}).get("role_normalized"),
                    "law_generation": (out.get("r6") or {}).get("rules", {}).get("law_generation")}
        return allowed, (rule or "law_default"), evidence


def law_unavailable(why: str) -> Refusal:
    return Refusal("law.unavailable", f"the law could not be asked: {why}", predicate="law",
                   to_satisfy="hestia is starting (replaying its chain) or down; retry in minutes",
                   next_="status, then the same request")


# ── the manager ─────────────────────────────────────────────────────────────────────────────────────────────
class Manager:
    def __init__(self, state: Path, repos: dict, members: Members, bundle_max: int = BUNDLE_MAX,
                 blob_max: int = BLOB_MAX, fetch: bool = True, mirror_filter: Optional[str] = None, law=None):
        self.state, self.repos, self.members = Path(state), dict(repos), members
        self.bundle_max, self.blob_max, self.fetch = bundle_max, blob_max, fetch
        self.mirror_filter, self.law = mirror_filter, law or NoLaw()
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
        """(path, note): a bare copy of the repository's BRANCHES and tags, refreshed BEFORE a bundle is verified.
        A failed refresh is a note, not a refusal. Branches only: a `--mirror` of a GitHub repository would also
        take every refs/pull/*. Objects arriving by fetch are fsck'd."""
        path = self.state / "mirrors" / f"{name}.git"
        if not path.exists():
            cmd = ["git", "clone", "-q", "--bare"]
            if self.mirror_filter:
                cmd.append(f"--filter={self.mirror_filter}")
            r = subprocess.run([*cmd, self.repos[name], str(path)], capture_output=True, text=True, timeout=600,
                               env={**os.environ, **GIT_ENV})
            if r.returncode != 0:
                raise Refusal("mirror_unavailable", f"the manager could not clone {name}: {r.stderr.strip()[-300:]}",
                              to_satisfy="the repository source is reachable from the manager's account",
                              next_="status, later; tell the operator if it persists")
            git(path, "config", "remote.origin.fetch", "+refs/heads/*:refs/heads/*", check=True)
            git(path, "config", "fetch.fsckObjects", "true", check=True)
            git(path, "config", "transfer.fsckObjects", "true", check=True)
            return path, None
        if self.fetch:
            r = git(path, "fetch", "-q", "--prune", "origin", timeout=300)
            if r.returncode != 0:
                return path, f"refresh failed, checks ran on the last copy: {r.stderr.strip()[-200:]}"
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
                answer = self.push(member, proof, header, bundle, checks)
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
        """What the manager knows. `recent` carries the caller's last answers, refusals included, so a producer
        that keeps being refused is visible from any seat (sprout, r2: a 34 h silent failure)."""
        mine = []
        if self.journal.exists():
            for line in self.journal.read_text().splitlines()[-500:]:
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
        try:
            law = "ready" if self.law.ready() else "unavailable"
        except LawUnavailable as e:
            law = f"unavailable: {e}"
        return {"ok": True, "member": member, "proof": proof, "prefix": f"{member}/", "publishes": False,
                "mode": ADVISORY, "law": law, "verbs": list(VERBS), "repos": repos, "recent": mine[-10:]}

    def push(self, member: str, proof: str, header: dict, bundle: Optional[Path], checks: list) -> dict:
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
        if force and proof == "asserted":
            failed(Refusal("force_asserted", "an asserted identity cannot force-push: nothing proves the branch is "
                           "the asker's.", predicate="fast_forward",
                           to_satisfy="a fast-forward push, or an account of your own", next_="push without --force"))
        try:
            if not self.law.ready():
                failed(law_unavailable("not ready"))
            resource = f"{law_resource(name, self.repos.get(name, ''))}:branch:{branch}"
            decision = self.law.decide(member, "push", resource)
        except LawUnavailable as e:
            failed(law_unavailable(str(e)))
        if decision is None:
            passed("law", "not consulted (M1)")
        elif not decision[0]:
            evidence = decision[2] if len(decision) > 2 else {}
            why = ("no rule names this act, and allowing needs one" if decision[1] == "law_default"
                   else f"rule {decision[1]} decides it")
            failed(Refusal("law_denied", f"the law does not let {member} push {resource}: {why}.", predicate="law",
                           to_satisfy=f"a law rule allowing git_publish on {resource}",
                           next_="none exists for the caller; ask the operator",
                           detail={**evidence, "rule": decision[1], "target": resource}))
        else:
            passed("law", f"{decision[1]} ({resource})")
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
                               "the bundle builds on commits the repository does not have.",
                               predicate="bundle", to_satisfy=f"rebase onto origin/{default}, then bundle again",
                               next_="push --base origin/" + default, detail=v.stderr.strip()[-400:]))
            heads = [ln.split()[0] for ln in git(mirror, "bundle", "list-heads", str(bundle)).stdout.splitlines()
                     if ln.strip()]
            if len(set(heads)) != 1:
                failed(Refusal("bundle_heads", f"the bundle carries {len(set(heads))} heads; a push publishes one.",
                               predicate="bundle", to_satisfy="bundle exactly one ref", next_="push --ref REF"))
            head = heads[0]
            quarantine = f"refs/quarantine/{uuid.uuid4().hex[:12]}"
            try:
                f = git(mirror, "fetch", "-q", str(bundle), f"{head}:{quarantine}")
                if f.returncode != 0:
                    failed(Refusal("bundle_objects", "the bundle's objects failed git's integrity check.",
                                   predicate="bundle", to_satisfy="a bundle made by git from a sound repository",
                                   next_="push (the client makes the bundle)", detail=f.stderr.strip()[-400:]))
                passed("bundle", head)
                return self._check_range(mirror, member, name, branch, head, quarantine, force, note, passed,
                                         failed)
            finally:
                git(mirror, "update-ref", "-d", quarantine)

    def _check_range(self, mirror, member, name, branch, head, quarantine, force, note, passed, failed) -> dict:
        new = git(mirror, "rev-list", quarantine, *UNPUBLISHED, check=True).stdout.split()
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

        # Attribution: a trailer naming the caller, and the caller's own address as author AND committer (cbp, r2:
        # both are bytes the caller wrote, so each is checked against the caller the kernel or the record names).
        log = git(mirror, "log", "--format=%H%x00%ae%x00%ce%x00%B%x1e", quarantine, *UNPUBLISHED, check=True).stdout
        email = self.members.emails.get(member)
        if not email:
            failed(Refusal("identity_unconfigured", f"no commit address is configured for {member}.",
                           predicate="author_identity", to_satisfy=f"the operator sets {member}'s address in the "
                           "members file", next_="none exists for the caller; ask the operator"))
        unattributed, wrong_identity = [], []
        for rec in filter(None, (r.strip("\n") for r in log.split("\x1e"))):
            sha, author, committer, body = (rec.split("\x00", 3) + ["", "", ""])[:4]
            if member not in {m.group(2) for m in TRAILER_RE.finditer(body)}:
                unattributed.append(sha[:12])
            if author != email or committer != email:
                wrong_identity.append(sha[:12])
        if unattributed:
            failed(Refusal("unattributed", f"{len(unattributed)} commit(s) carry no Seat: or Being: trailer "
                           f"naming {member}.", predicate="attributed",
                           to_satisfy=f"a trailer line 'Seat: {member}' or 'Being: {member}' on each commit",
                           next_="amend the commits, then push", detail=unattributed[:20]))
        passed("attributed")
        if wrong_identity:
            failed(Refusal("author_identity", f"{len(wrong_identity)} commit(s) are authored or committed under an "
                           f"address that is not {member}'s.", predicate="author_identity",
                           to_satisfy=f"author and committer {email} on each commit",
                           next_="rewrite the commits with that address, then push", detail=wrong_identity[:20]))
        passed("author_identity")

        # Paths and content: every new commit against each of its parents (-m), so add-then-remove is still seen.
        # --no-renames: a rename lists only its destination, so moving a workflow OUT of the folder would read as a
        # plain add elsewhere (mcnugget, #1812). As a delete plus an add, the delete is seen. -z: a quoted name is a
        # different string (`"caf\303\251.yml"`), so names are read raw (Nova, #1812).
        names = changed_paths(mirror, "AMRD", quarantine, *UNPUBLISHED)
        added = changed_paths(mirror, "AM", quarantine, *UNPUBLISHED)
        hits = sorted({p for p in added if p and secret_shaped(p)})
        if hits:
            failed(Refusal("secret_shaped_path", f"{len(hits)} path(s) match a name the gate treats as secret.",
                           predicate="no_secret_paths", to_satisfy="remove those files from every commit",
                           next_="rewrite the commits, then push", detail=hits[:20]))
        passed("no_secret_paths")
        # A workflow change is the supervisor's: CI runs what a branch's workflow says, with the repository's
        # credentials, and the App deliberately has no `workflows` permission either (cbp, r2).
        wf = sorted({p for p in names if p.startswith(".github/workflows/")})
        if wf:
            failed(Refusal("workflow_change", f"{len(wf)} change(s) under .github/workflows/; workflow changes are "
                           "the supervisor's.", predicate="no_workflow_changes",
                           to_satisfy="leave .github/workflows/ out of the commits; propose the change to the "
                           "supervisor", next_="rewrite the commits, then push", detail=wf[:20]))
        passed("no_workflow_changes")
        found = self._token_shapes(mirror, quarantine)
        if found:
            failed(Refusal("token_shaped_content", f"{len(found)} added line(s) look like a credential.",
                           predicate="no_token_content", to_satisfy="remove them from every commit",
                           next_="rewrite the commits, then push", detail=found[:20]))
        passed("no_token_content")

        # Object ids only, never names: `rev-list --objects` prints a path raw after its id, so a name holding a
        # newline or CR broke the batch's line framing (a manager fault). Paths for the answer come from NUL-framed
        # --raw records.
        oids = git(mirror, "rev-list", "--objects", "--no-object-names", quarantine, *UNPUBLISHED,
                   check=True).stdout
        batch = subprocess.run(["git", "-C", str(mirror), "cat-file",
                                "--batch-check=%(objectname) %(objecttype) %(objectsize)"],
                               input=oids.encode(), capture_output=True, env={**os.environ, **GIT_ENV},
                               check=True).stdout.decode("utf-8", "surrogateescape")
        sizes = {}
        for ln in batch.split("\n"):
            parts = ln.split(" ")
            if len(parts) == 3 and parts[1] == "blob" and int(parts[2]) > self.blob_max:
                sizes[parts[0]] = int(parts[2])
        big = []
        if sizes:
            where = blob_paths(mirror, quarantine, *UNPUBLISHED)
            big = [f"{where.get(oid, oid[:12])} ({size} bytes)" for oid, size in sorted(sizes.items())]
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

    @staticmethod
    def _token_shapes(mirror: Path, quarantine: str) -> list:
        """`path:line (shape)` for each added line that matches a token shape. Never the text itself."""
        diff = git(mirror, "log", "-m", "-p", "--unified=0", "--no-color", "--format=", quarantine, *UNPUBLISHED,
                   check=True).stdout
        # A hunk header says how many old and new lines follow; until they are used up, EVERY line is content. An
        # added line reading `++ /dev/null` prints as `+++ /dev/null` and was taken for a file header, which switched
        # the scan off for the rest of the file (Nova, #1812). Headers are only read between hunks.
        found, path, line, old_left, new_left = [], None, 0, 0, 0
        for ln in diff.split("\n"):
            if old_left > 0 or new_left > 0:
                if ln.startswith("+"):
                    if path:
                        for shape, rx in TOKEN_SHAPES:
                            if rx.search(ln):
                                found.append(f"{path}:{line} ({shape})")
                                break
                    line += 1
                    new_left -= 1
                elif ln.startswith("-"):
                    old_left -= 1
                elif ln.startswith(" "):
                    line += 1
                    old_left -= 1
                    new_left -= 1
                continue                            # (`\ No newline at end of file` counts as neither)
            if ln.startswith("diff --git "):
                path = None
            elif ln.startswith("+++ "):
                target = git_unquote(ln[4:])       # `+++ "b/caf\303\251.txt"` is b/café.txt (Nova, #1812)
                path = target[2:] if target.startswith("b/") else None
            elif ln.startswith("@@"):
                m = HUNK_RE.match(ln)
                if m:
                    old_left = int(m.group(1)) if m.group(1) is not None else 1
                    line = int(m.group(2))
                    new_left = int(m.group(3)) if m.group(3) is not None else 1
        return sorted(set(found))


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
                              predicate="size", to_satisfy=f"split into commits under {mgr.bundle_max} bytes, then "
                              "push each in turn", next_="push one part at a time (--ref an earlier commit)")
        except Refusal as r:
            self._early(mgr, uid, r.answer())
            return
        except (ValueError, TypeError) as e:
            self._early(mgr, uid, Refusal("bad_request", f"the request header is not JSON: {e}",
                                          next_="status").answer())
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
                self._early(mgr, uid, Refusal("bad_request", f"the connection closed {left} bytes short of the "
                                              "bundle.", next_="push again").answer())
                return
        try:
            self._reply(mgr.handle(uid, header, bundle))
        finally:
            if bundle:
                bundle.unlink(missing_ok=True)

    def _early(self, mgr: Manager, uid: int, answer: dict):
        mgr.record({"at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "uid": uid, "answer": answer})
        self._reply(answer)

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
    sv.add_argument("--mirror-filter", help="a partial-clone filter for the manager's copies, e.g. blob:none")
    sv.add_argument("--hestia-socket", help="M2: ask hestia's law through this unix socket (else no law, M1)")
    sv.add_argument("--hestia-member", default="git-manager", help="the member the manager connects to hestia as")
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
        members = Members.load(Path(args.members))
        law = HestiaLaw(args.hestia_socket, args.hestia_member, members.roles) if args.hestia_socket else None
        mgr = Manager(Path(args.state), repos, members, mirror_filter=args.mirror_filter, law=law)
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
