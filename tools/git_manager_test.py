#!/usr/bin/env python3
"""Contract tests for tools/git_manager.py (M1: the surface, every mechanical check, nothing published).

Each check gets a request that fails it and nothing else, through the real socket, so what is pinned is the answer
a caller reads: the code, the predicate, what would satisfy it, and a verb that exists. The load-bearing ones:

  * the caller is the KERNEL's uid, not anything in the request (`test_the_uid_decides_not_the_request`);
  * an account shared by several agents must name one, and is recorded as asserted, never as proven;
  * a secret-shaped path is refused by the GATE's own list (imported, so the two cannot drift);
  * nothing is ever published in M1 (`published: false` on the green path).

Run: python3 tools/git_manager_test.py   (or via pytest)
"""
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

_HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("git_manager", os.path.join(_HERE, "git_manager.py"))
gm = importlib.util.module_from_spec(_spec)
sys.modules["git_manager"] = gm
_spec.loader.exec_module(gm)

ME = os.getuid()
ENV = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t",
       "GIT_COMMITTER_EMAIL": "t@t", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}


def sh(cwd, *args, **kw):
    return subprocess.run(["git", "-C", str(cwd), *args], check=True, capture_output=True, text=True, env=ENV, **kw)


class Fixture:
    """An origin with one commit on main, a working clone, and a manager serving it on a socket."""

    def __init__(self, member="tester", asserting=False, **mgr_kw):
        self.td = tempfile.TemporaryDirectory()
        root = Path(self.td.name)
        self.origin, self.work = root / "origin.git", root / "work"
        subprocess.run(["git", "init", "-q", "--bare", "-b", "main", str(self.origin)], check=True, env=ENV)
        subprocess.run(["git", "clone", "-q", str(self.origin), str(self.work)], check=True, env=ENV,
                       capture_output=True)
        sh(self.work, "checkout", "-q", "-b", "main")
        self.commit("README", "hello\n", f"start\n\nSeat: {member}")
        sh(self.work, "push", "-q", "origin", "main")
        sh(self.work, "remote", "set-head", "origin", "main")
        members = gm.Members({} if asserting else {str(ME): member}, [ME] if asserting else [])
        self.mgr = gm.Manager(root / "state", {"r": str(self.origin)}, members, **mgr_kw)
        self.sock = str(root / "gm.sock")
        self.srv = gm.make_server(self.sock, self.mgr)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def commit(self, path, text, message):
        p = self.work / path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)
        sh(self.work, "add", "-A")
        sh(self.work, "commit", "-q", "-m", message)
        return sh(self.work, "rev-parse", "HEAD").stdout.strip()

    def push(self, branch, base="origin/main", ref="HEAD", force=False, as_member=None):
        cwd = os.getcwd()
        os.chdir(self.work)
        try:
            args = ["push", "--socket", self.sock, "--repo", "r", "--branch", branch, "--base", base, "--ref", ref]
            if force:
                args.append("--force")
            if as_member:
                args += ["--as", as_member]
            return gm.client_push(_parse(args))
        finally:
            os.chdir(cwd)

    def journal(self):
        return [json.loads(ln) for ln in self.mgr.journal.read_text().splitlines()]

    def close(self):
        self.srv.shutdown()
        self.srv.server_close()
        self.td.cleanup()


def _parse(args):
    import argparse
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd")
    ap.add_argument("--socket")
    ap.add_argument("--repo")
    ap.add_argument("--branch")
    ap.add_argument("--ref", default="HEAD")
    ap.add_argument("--base")
    ap.add_argument("--force", action="store_true")
    ap.add_argument("--as", dest="as_member")
    return ap.parse_args(args)


def refused(answer, code):
    assert answer["ok"] is False, answer
    assert answer["code"] == code, answer
    assert answer["reason"] and answer["next"], answer  # a refusal always says why, and what to call next
    return answer


# ── who is asking ───────────────────────────────────────────────────────────────────────────────────────────
def test_the_uid_decides_not_the_request():
    f = Fixture(member="tester")
    try:
        a = gm.request(f.sock, {"verb": "status", "asserted_member": "someone-else"})
        assert a["ok"] and a["member"] == "tester" and a["proof"] == "uid", a
        assert a["publishes"] is False and a["prefix"] == "tester/"
    finally:
        f.close()


def test_an_unknown_account_is_refused():
    f = Fixture()
    f.mgr.members = gm.Members({str(ME + 1): "other"}, [])
    try:
        refused(gm.request(f.sock, {"verb": "status"}), "unknown_caller")
    finally:
        f.close()


def test_a_shared_account_must_name_its_agent_and_is_recorded_as_asserted():
    f = Fixture(member="legion-claude", asserting=True)
    try:
        refused(gm.request(f.sock, {"verb": "status"}), "member_not_named")
        a = gm.request(f.sock, {"verb": "status", "asserted_member": "legion-claude"})
        assert a["ok"] and a["proof"] == "asserted" and a["member"] == "legion-claude", a
        f.commit("a.txt", "a\n", "work\n\nSeat: legion-claude")
        a = f.push("legion-claude/x", as_member="legion-claude")
        assert a["ok"], a
        assert [e["proof"] for e in f.journal() if e.get("verb") == "push"] == ["asserted"]
    finally:
        f.close()


# ── the checks, one refusal each ────────────────────────────────────────────────────────────────────────────
def test_the_green_path_publishes_nothing_and_says_what_it_would():
    f = Fixture()
    try:
        head = f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        a = f.push("tester/feature")
        assert a["ok"] and a["published"] is False, a
        assert a["would"] == {"repo": "r", "branch": "tester/feature", "head": head, "commits": 1, "force": False}
        e = [e for e in f.journal() if e.get("verb") == "push"][-1]
        assert [c["predicate"] for c in e["checks"]] == ["known_repo", "own_prefix", "not_default_branch", "bundle",
                                                          "new_commits", "fast_forward", "attributed",
                                                          "no_secret_paths", "size"], e["checks"]
        # nothing reached the origin
        assert "tester/feature" not in sh(f.origin, "branch", "--list").stdout
    finally:
        f.close()


def test_main_is_never_published():
    f = Fixture()
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        a = refused(f.push("main"), "default_branch")
        assert a["predicate"] == "not_default_branch" and "tester/" in a["to_satisfy"]
    finally:
        f.close()


def test_another_members_prefix_is_refused():
    f = Fixture()
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        a = refused(f.push("legion-being/x"), "not_your_prefix")
        assert a["next"] == "push --branch tester/x", a
    finally:
        f.close()


def test_an_unknown_repo_and_an_unknown_verb_name_what_exists():
    f = Fixture()
    try:
        a = refused(gm.request(f.sock, {"verb": "push", "repo": "nope", "branch": "tester/x"}), "unknown_repo")
        assert a["to_satisfy"] == "one of: r"
        a = refused(gm.request(f.sock, {"verb": "land"}), "unknown_verb")
        assert a["next"] == "status" and "push" in a["to_satisfy"]
    finally:
        f.close()


def test_a_push_without_a_bundle_is_refused():
    f = Fixture()
    try:
        refused(gm.request(f.sock, {"verb": "push", "repo": "r", "branch": "tester/x"}), "bundle_missing")
    finally:
        f.close()


def test_a_bundle_over_the_cap_is_refused_unread():
    f = Fixture(bundle_max=10)
    try:
        # Larger than a socket buffer, so the manager's early answer meets a client still sending: the client must
        # still read the refusal, not die on a broken pipe.
        f.commit("a.txt", os.urandom(4 << 20).hex(), "work\n\nSeat: tester")
        a = refused(f.push("tester/x"), "bundle_too_large")
        assert a["predicate"] == "size"
        assert not list((f.mgr.state / "incoming").iterdir()), "an over-cap bundle is never written"
    finally:
        f.close()


def test_a_bundle_on_commits_the_manager_lacks_is_refused():
    f = Fixture()
    try:
        f.commit("a.txt", "a\n", "local only\n\nSeat: tester")
        base = sh(f.work, "rev-parse", "HEAD").stdout.strip()
        f.commit("b.txt", "b\n", "on top\n\nSeat: tester")
        a = refused(f.push("tester/x", base=base), "bundle_prerequisites_missing")
        assert "rebase" in a["to_satisfy"]
    finally:
        f.close()


def test_an_unattributed_commit_is_refused_and_named():
    f = Fixture()
    try:
        sha = f.commit("a.txt", "a\n", "no trailer here")
        a = refused(f.push("tester/x"), "unattributed")
        assert a["detail"] == [sha[:12]], a
        sh(f.work, "commit", "-q", "--amend", "-m", "now attributed\n\nBeing: tester")
        assert f.push("tester/x")["ok"]
    finally:
        f.close()


def test_a_trailer_naming_someone_else_is_not_attribution():
    f = Fixture()
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: legion-claude")
        refused(f.push("tester/x"), "unattributed")
    finally:
        f.close()


def test_a_secret_shaped_path_is_refused_by_the_gates_own_list():
    core = gm.gate_core()
    # Built from the gate's list, not spelled here: this file names no token the gate guards.
    path = next(p for p in (f"cfg/{t.strip('/')}" for t in core.FORBIDDEN_DEFAULT) if gm.secret_shaped(p))
    f = Fixture()
    try:
        f.commit(path, "x\n", "work\n\nSeat: tester")
        a = refused(f.push("tester/x"), "secret_shaped_path")
        assert a["detail"] == [path], a
    finally:
        f.close()


def test_a_large_file_is_refused():
    f = Fixture(blob_max=50)
    try:
        f.commit("big.bin", "z" * 200, "work\n\nSeat: tester")
        a = refused(f.push("tester/x"), "file_too_large")
        assert "big.bin" in a["detail"][0], a
    finally:
        f.close()


def test_a_non_fast_forward_needs_force_on_your_own_prefix():
    f = Fixture()
    try:
        f.commit("a.txt", "a\n", "one\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "HEAD:refs/heads/tester/x")   # as if published earlier
        sh(f.work, "reset", "-q", "--hard", "origin/main")
        f.commit("b.txt", "b\n", "rewritten\n\nSeat: tester")
        refused(f.push("tester/x"), "non_fast_forward")
        a = f.push("tester/x", force=True)
        assert a["ok"] and a["would"]["force"] is True, a
    finally:
        f.close()


def test_nothing_new_is_refused():
    f = Fixture()
    try:
        f.commit("a.txt", "a\n", "one\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "HEAD:refs/heads/tester/x")
        refused(f.push("tester/x"), "nothing_to_publish")
    finally:
        f.close()


def test_every_answer_is_journaled_refusals_included():
    f = Fixture()
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        f.push("main")
        f.push("tester/x")
        rows = [e for e in f.journal() if e.get("verb") == "push"]
        assert [r["answer"]["ok"] for r in rows] == [False, True]
        assert rows[0]["checks"][-1] == {"predicate": "not_default_branch", "ok": False, "code": "default_branch"}
        assert all(r["uid"] == ME and r["proof"] == "uid" for r in rows)
    finally:
        f.close()


def test_an_unreachable_manager_says_so_and_nothing_else_happens():
    a = gm.request("/nonexistent/git-manager.sock", {"verb": "status"})
    assert a["ok"] is False and a["code"] == "manager_unreachable", a
    assert "nothing was published" in a["next"]


def test_a_malformed_header_is_a_refusal_not_a_dropped_connection():
    import socket
    f = Fixture()
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.connect(f.sock)
            s.sendall(b"not json\n")
            s.shutdown(socket.SHUT_WR)
            a = json.loads(s.makefile().readline())
        refused(a, "bad_request")
    finally:
        f.close()


if __name__ == "__main__":
    failures = 0
    for name, fn in sorted((n, f) for n, f in globals().items() if n.startswith("test_") and callable(f)):
        try:
            fn()
            print(f"PASS {name}")
        except Exception as e:  # noqa: BLE001
            failures += 1
            print(f"FAIL {name}: {type(e).__name__}: {e}")
    print(f"{failures} failed")
    sys.exit(1 if failures else 0)
