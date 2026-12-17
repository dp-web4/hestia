#!/usr/bin/env python3
"""Contract tests for tools/git_manager.py (M1: the surface, every mechanical check, nothing published).

Each check gets a request that fails it and nothing else, through the real socket, so what is pinned is the answer
a caller reads: the code, the predicate, what would satisfy it, and a verb that exists. The load-bearing ones:

  * the caller is the KERNEL's uid, not anything in the request (`test_the_uid_decides_not_the_request`);
  * an account shared by several agents must name one, only an assertable one, never a member with an account
    of its own, cannot force, and is recorded as asserted (cbp and nomad, r2);
  * commits are read one by one against each parent, so a file added and then removed is still refused (cbp, r2);
  * the trailer AND the author/committer address must be the caller's (cbp, r2: both are caller bytes);
  * a secret-shaped path is refused by the GATE's own list (imported, so the two cannot drift);
  * a token-shaped added line is refused by file and line, never by its text (nomad, r2);
  * the law's absence is `law.unavailable`, never a deny (sprout, r2);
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
ADDR = "t@t"
ENV = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": ADDR, "GIT_COMMITTER_NAME": "t",
       "GIT_COMMITTER_EMAIL": ADDR, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}
GREEN = ["known_repo", "own_prefix", "law", "not_default_branch", "bundle", "new_commits", "fast_forward",
         "attributed", "author_identity", "no_secret_paths", "no_workflow_changes", "no_token_content", "size"]


def sh(cwd, *args, env=None):
    return subprocess.run(["git", "-C", str(cwd), *args], check=True, capture_output=True, text=True,
                          env=env or ENV)


class Fixture:
    """An origin with one commit on main, a working clone, and a manager serving it on a socket."""

    def __init__(self, member="tester", members=None, **mgr_kw):
        self.td = tempfile.TemporaryDirectory()
        root = Path(self.td.name)
        self.member = member
        self.origin, self.work = root / "origin.git", root / "work"
        subprocess.run(["git", "init", "-q", "--bare", "-b", "main", str(self.origin)], check=True, env=ENV)
        sh(self.origin, "config", "uploadpack.allowFilter", "true")
        subprocess.run(["git", "clone", "-q", str(self.origin), str(self.work)], check=True, env=ENV,
                       capture_output=True)
        sh(self.work, "checkout", "-q", "-b", "main")
        self.commit("README", "hello\n", f"start\n\nSeat: {member}")
        sh(self.work, "push", "-q", "origin", "main")
        sh(self.work, "remote", "set-head", "origin", "main")
        members = members or gm.Members({str(ME): member}, emails={member: ADDR})
        self.mgr = gm.Manager(root / "state", {"r": f"file://{self.origin}"}, members, **mgr_kw)
        self.sock = str(root / "gm.sock")
        self.srv = gm.make_server(self.sock, self.mgr)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def commit(self, path, text, message, env=None):
        p = self.work / path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)
        sh(self.work, "add", "-A")
        sh(self.work, "commit", "-q", "-m", message, env=env)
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


def asserting_members():
    """The operator's account (this test's uid) may speak for legion-claude; legion-being has its own account."""
    return gm.Members({str(ME + 1): "legion-being"}, [ME], ["legion-claude"],
                      emails={"legion-claude": ADDR, "legion-being": ADDR})


# ── who is asking ───────────────────────────────────────────────────────────────────────────────────────────
def test_the_uid_decides_not_the_request():
    f = Fixture(member="tester")
    try:
        a = gm.request(f.sock, {"verb": "status", "asserted_member": "someone-else"})
        assert a["ok"] and a["member"] == "tester" and a["proof"] == "uid", a
        assert a["publishes"] is False and a["prefix"] == "tester/" and a["law"] == "ready"
    finally:
        f.close()


def test_an_unknown_account_is_refused():
    f = Fixture()
    f.mgr.members = gm.Members({str(ME + 1): "other"})
    try:
        refused(gm.request(f.sock, {"verb": "status"}), "unknown_caller")
    finally:
        f.close()


def test_a_shared_account_must_name_its_agent_and_is_recorded_as_asserted():
    f = Fixture(member="legion-claude", members=asserting_members())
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


def test_a_member_with_its_own_account_can_never_be_asserted():
    f = Fixture(member="legion-claude", members=asserting_members())
    try:
        a = refused(gm.request(f.sock, {"verb": "status", "asserted_member": "legion-being"}), "not_assertable")
        assert "own" in a["reason"]
        refused(gm.request(f.sock, {"verb": "status", "asserted_member": "sprout-claude"}), "not_assertable")
    finally:
        f.close()


def test_a_members_file_cannot_make_an_account_holder_assertable():
    try:
        gm.Members({"3000": "legion-being"}, [1000], ["legion-being"])
    except ValueError as e:
        assert "own account" in str(e)
    else:
        raise AssertionError("a member with an account was accepted as assertable")


def test_an_asserted_caller_cannot_force():
    f = Fixture(member="legion-claude", members=asserting_members())
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: legion-claude")
        refused(f.push("legion-claude/x", force=True, as_member="legion-claude"), "force_asserted")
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
        assert [c["predicate"] for c in e["checks"]] == GREEN, e["checks"]
        assert e["checks"][2] == {"predicate": "law", "ok": True, "detail": "not consulted (M1)"}
        assert "tester/feature" not in sh(f.origin, "branch", "--list").stdout   # nothing reached the origin
    finally:
        f.close()


def test_a_partial_copy_runs_the_same_checks():
    """cbp, r2: test the smaller mirror rather than design for it. A blob-less copy still sees every new blob,
    because the new blobs arrive in the bundle."""
    f = Fixture(mirror_filter="blob:none", blob_max=50)
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        assert f.push("tester/ok")["ok"]
        f.commit("big.bin", "z" * 200, "big\n\nSeat: tester")
        refused(f.push("tester/big"), "file_too_large")
        assert sh(f.mgr.state / "mirrors" / "r.git", "config", "remote.origin.partialclonefilter").stdout.strip() \
            == "blob:none"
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


def test_a_bundle_over_the_cap_is_refused_unread_and_says_split():
    f = Fixture(bundle_max=10)
    try:
        # Larger than a socket buffer, so the manager's early answer meets a client still sending: the client must
        # still read the refusal, not die on a broken pipe.
        f.commit("a.txt", os.urandom(4 << 20).hex(), "work\n\nSeat: tester")
        a = refused(f.push("tester/x"), "bundle_too_large")
        assert a["predicate"] == "size" and a["to_satisfy"].startswith("split")
        assert not list((f.mgr.state / "incoming").iterdir()), "an over-cap bundle is never written"
    finally:
        f.close()


def test_the_default_cap_is_under_githubs_push_cutoff():
    assert gm.BUNDLE_MAX == 20 * 1024 * 1024


def test_a_bundle_on_commits_the_repository_lacks_is_refused_after_a_refresh():
    f = Fixture()
    try:
        gm.request(f.sock, {"verb": "status"})
        f.commit("a.txt", "a\n", "local only\n\nSeat: tester")
        base = sh(f.work, "rev-parse", "HEAD").stdout.strip()
        f.commit("b.txt", "b\n", "on top\n\nSeat: tester")
        a = refused(f.push("tester/x", base=base), "bundle_prerequisites_missing")
        assert "rebase" in a["to_satisfy"]
        # ...but once that base IS published (by anyone), the manager's refresh finds it before verifying.
        sh(f.work, "push", "-q", "origin", f"{base}:refs/heads/tester/base")
        assert f.push("tester/x", base=base)["ok"]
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


def test_a_commit_under_someone_elses_address_is_refused():
    """cbp, r2: the address is caller bytes too. A seat committing under the operator's address is refused."""
    f = Fixture()
    try:
        spoof = {**ENV, "GIT_AUTHOR_EMAIL": "operator@example.org"}
        sha = f.commit("a.txt", "a\n", "work\n\nSeat: tester", env=spoof)
        a = refused(f.push("tester/x"), "author_identity")
        assert a["detail"] == [sha[:12]] and ADDR in a["to_satisfy"], a
        sh(f.work, "reset", "-q", "--hard", "origin/main")
        f.commit("b.txt", "b\n", "work\n\nSeat: tester", env={**ENV, "GIT_COMMITTER_EMAIL": "x@y"})
        refused(f.push("tester/y"), "author_identity")
    finally:
        f.close()


def test_a_member_with_no_configured_address_is_refused():
    f = Fixture(members=gm.Members({str(ME): "tester"}))
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        refused(f.push("tester/x"), "identity_unconfigured")
    finally:
        f.close()


def _secret_path():
    core = gm.gate_core()
    # Built from the gate's list, not spelled here: this file names no token the gate guards.
    return next(p for p in (f"cfg/{t.strip('/')}" for t in core.FORBIDDEN_DEFAULT) if gm.secret_shaped(p))


def test_a_secret_shaped_path_is_refused_by_the_gates_own_list():
    path = _secret_path()
    f = Fixture()
    try:
        f.commit(path, "x\n", "work\n\nSeat: tester")
        a = refused(f.push("tester/x"), "secret_shaped_path")
        assert a["detail"] == [path], a
    finally:
        f.close()


def test_a_secret_added_then_removed_is_still_refused():
    """cbp, r2: the net diff is empty, but the first commit published the file."""
    path = _secret_path()
    f = Fixture()
    try:
        f.commit(path, "x\n", "add\n\nSeat: tester")
        (f.work / path).unlink()
        sh(f.work, "add", "-A")
        sh(f.work, "commit", "-q", "-m", "remove\n\nSeat: tester")
        assert sh(f.work, "diff", "--name-only", "origin/main", "HEAD").stdout.strip() == ""
        a = refused(f.push("tester/x"), "secret_shaped_path")
        assert a["detail"] == [path], a
    finally:
        f.close()


def test_a_workflow_change_is_the_supervisors():
    """cbp, r2: adding, changing or deleting a workflow is refused; CI runs what a branch's workflow says."""
    f = Fixture()
    try:
        f.commit(".github/workflows/ci.yml", "on: push\n", "ci\n\nSeat: tester")
        a = refused(f.push("tester/x"), "workflow_change")
        assert a["detail"] == [".github/workflows/ci.yml"], a
    finally:
        f.close()
    f = Fixture()
    try:
        f.commit(".github/workflows/ci.yml", "on: push\n", "ci\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "HEAD:main")               # the supervisor added it
        (f.work / ".github/workflows/ci.yml").unlink()
        sh(f.work, "add", "-A")
        sh(f.work, "commit", "-q", "-m", "drop ci\n\nSeat: tester")
        refused(f.push("tester/y"), "workflow_change")              # deleting one is a change too
    finally:
        f.close()
    f = Fixture()
    try:
        f.commit(".github/workflows/ci.yml", "on: push\n", "ci\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "HEAD:main")
        (f.work / "docs").mkdir()
        sh(f.work, "mv", ".github/workflows/ci.yml", "docs/ci.yml")   # moved out of the folder (mcnugget, #1812)
        sh(f.work, "commit", "-q", "-m", "move ci\n\nSeat: tester")
        refused(f.push("tester/z"), "workflow_change")
    finally:
        f.close()


def test_a_token_shaped_line_is_refused_by_file_and_line_never_by_text():
    token = "gh" + "p_" + "A1b2C3d4" * 5      # assembled here so this file holds no token-shaped literal
    f = Fixture()
    try:
        f.commit("notes.md", f"line one\nsee {token} here\n", "notes\n\nSeat: tester")
        a = refused(f.push("tester/x"), "token_shaped_content")
        assert a["detail"] == ["notes.md:2 (github-token)"], a
        assert token not in json.dumps(a) and token not in f.mgr.journal.read_text()
    finally:
        f.close()


def test_a_name_git_would_quote_is_checked_as_the_name_it_is():
    """Nova, HOLD on #1812: git C-quotes a non-ASCII or tab-holding name in its display output, and a check reading
    the quoted text missed a workflow named café.yml and a key block in café.txt. Names are read raw now (-z), and
    patch headers are decoded."""
    block = "-----BEGIN " + "OPENSSH PRIVATE KEY-----"
    for name in ("café.txt", "tab\there.txt"):
        f = Fixture()
        try:
            f.commit(name, f"{block}\n", "notes\n\nSeat: tester")
            a = refused(f.push("tester/x"), "token_shaped_content")
            assert a["detail"] == [f"{name}:1 (private-key-block)"], a
        finally:
            f.close()
    f = Fixture()
    try:
        f.commit(".github/workflows/café.yml", "on: push\n", "ci\n\nSeat: tester")
        a = refused(f.push("tester/x"), "workflow_change")
        assert a["detail"] == [".github/workflows/café.yml"], a
    finally:
        f.close()
    assert gm.git_unquote('"b/caf\\303\\251.txt"') == "b/café.txt"
    assert gm.git_unquote('"b/tab\\there.txt"') == "b/tab\there.txt"
    assert gm.git_unquote("b/plain.txt") == "b/plain.txt"


def test_an_added_line_that_looks_like_a_patch_header_is_still_content():
    """Nova, HOLD on #1812: an added line reading `++ /dev/null` prints as `+++ /dev/null` inside the hunk, was taken
    for a file header, and switched the scan off: the key block on the next line was accepted."""
    block = "-----BEGIN " + "OPENSSH PRIVATE KEY-----"
    for first in ("harmless", "++ /dev/null", "++ b/other.txt", "-- a/plain.txt", "@@ -1 +1 @@"):
        f = Fixture()
        try:
            f.commit("plain.txt", f"{first}\n{block}\n", "notes\n\nSeat: tester")
            a = refused(f.push("tester/x"), "token_shaped_content")
            assert a["detail"] == ["plain.txt:2 (private-key-block)"], (first, a)
        finally:
            f.close()


def test_a_carriage_return_inside_a_line_does_not_split_it():
    """Nova, HOLD on #1812: text-mode capture turned an embedded CR into a line break, so `harmless\\r+continuation`
    counted as two added lines, the hunk ran out early, and the key block on the real second line went unscanned."""
    block = "-----BEGIN " + "OPENSSH PRIVATE KEY-----"
    for first in (b"harmless\r+continuation", b"harmless\r continuation", b"plain\r"):
        f = Fixture()
        try:
            (f.work / "plain.txt").write_bytes(first + b"\n" + block.encode() + b"\n")
            sh(f.work, "add", "-A")
            sh(f.work, "commit", "-q", "-m", "notes\n\nSeat: tester")
            a = refused(f.push("tester/x"), "token_shaped_content")
            assert a["detail"] == ["plain.txt:2 (private-key-block)"], (first, a)
        finally:
            f.close()


def test_a_path_that_begins_with_a_newline_keeps_its_name():
    """Nova, P3 on #1812: stripping record separators renamed `\\n.github/workflows/x.yml` to a real workflow path."""
    f = Fixture()
    try:
        f.commit("\n.github/workflows/plain.yml", "x\n", "odd name\n\nSeat: tester")
        assert f.push("tester/x")["ok"], "a file whose name starts with a newline is not under .github/workflows/"
        names = gm.changed_paths(f.work, "AM", "HEAD~1..HEAD")
        assert names == ["\n.github/workflows/plain.yml"], names
    finally:
        f.close()


def test_content_that_only_a_merge_commit_adds_is_seen():
    """An evil merge: the key block is in neither parent, only in the merge. `git log` shows merges with no diff at
    all unless asked per parent (-m), so without it this line is published unread."""
    block = "-----BEGIN " + "OPENSSH PRIVATE KEY-----"
    f = Fixture()
    try:
        sh(f.work, "checkout", "-q", "-b", "side")
        f.commit("side.txt", "s\n", "side\n\nSeat: tester")
        sh(f.work, "checkout", "-q", "main")
        f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        sh(f.work, "merge", "-q", "--no-ff", "--no-commit", "side")
        (f.work / "merged.txt").write_text(f"{block}\n")
        sh(f.work, "add", "merged.txt")
        sh(f.work, "commit", "-q", "-m", "merge\n\nSeat: tester")
        a = refused(f.push("tester/x"), "token_shaped_content")
        assert any(d.startswith("merged.txt:1") for d in a["detail"]), a
    finally:
        f.close()


def test_new_means_unreachable_from_any_ref_the_copy_holds():
    """nomad, r2: a branch that merged main publishes its own commits and the merge, not main's."""
    f = Fixture()
    try:
        f.commit("a.txt", "a\n", "mine\n\nSeat: tester")
        mine = sh(f.work, "rev-parse", "HEAD").stdout.strip()
        sh(f.work, "checkout", "-q", "-b", "upstream", "origin/main")
        f.commit("u.txt", "u\n", "someone else's, already on main\n\nSeat: other")
        sh(f.work, "push", "-q", "origin", "upstream:main")
        sh(f.work, "fetch", "-q", "origin")
        sh(f.work, "checkout", "-q", mine)
        sh(f.work, "merge", "-q", "--no-ff", "origin/main", "-m", "merge main\n\nSeat: tester")
        a = f.push("tester/x", base=mine + "~1")
        assert a["ok"] and a["would"]["commits"] == 2, a      # mine + the merge; main's commit is published
    finally:
        f.close()


def test_a_large_file_is_refused():
    f = Fixture(blob_max=50)
    try:
        f.commit("big.bin", "z" * 200, "work\n\nSeat: tester")
        a = refused(f.push("tester/x"), "file_too_large")
        assert a["detail"] == ["big.bin (200 bytes)"], a
    finally:
        f.close()


def test_a_large_file_with_an_awkward_name_is_measured_and_named():
    """The size check reads object ids only; names come from NUL-framed --raw records, so a CR or newline in a
    name neither breaks the measurement nor garbles the answer."""
    for name in ("big\rname.bin", "big\nname.bin", "café big.bin"):
        f = Fixture(blob_max=50)
        try:
            f.commit(name, "z" * 200, "work\n\nSeat: tester")
            a = refused(f.push("tester/x"), "file_too_large")
            assert a["detail"] == [f"{name} (200 bytes)"], (name, a)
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


# ── the law interface ───────────────────────────────────────────────────────────────────────────────────────
class _Law:
    def __init__(self, ready=True, raises=None, decision=None):
        self._ready, self._raises, self._decision = ready, raises, decision

    def ready(self):
        return self._ready

    def decide(self, member, verb, target):
        if self._raises:
            raise gm.LawUnavailable(self._raises)
        return self._decision


def test_an_unavailable_law_is_law_unavailable_never_a_deny():
    for law in (_Law(ready=False), _Law(raises="gate degraded")):
        f = Fixture(law=law)
        try:
            f.commit("a.txt", "a\n", "work\n\nSeat: tester")
            a = refused(f.push("tester/x"), "law.unavailable")
            assert a["predicate"] == "law" and "retry" in a["to_satisfy"], a
        finally:
            f.close()


def test_a_law_deny_names_its_rule_and_an_allow_is_recorded():
    f = Fixture(law=_Law(decision=(False, "rule-7")))
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        a = refused(f.push("tester/x"), "law_denied")
        assert a["detail"] == {"rule": "rule-7", "target": "repo:r:branch:tester/x"}, a
        f.mgr.law = _Law(decision=(True, "rule-8"))
        assert f.push("tester/x")["ok"]
        e = [e for e in f.journal() if e.get("verb") == "push"][-1]
        assert {"predicate": "law", "ok": True, "detail": "rule-8 (repo:r:branch:tester/x)"} in e["checks"]
    finally:
        f.close()


# ── M2: the law is hestia's, asked over its unix socket ─────────────────────────────────────────────────────
class _FakeHestia:
    """hestia's MCP-over-HTTP on a unix socket, answering the wire shapes the real daemon does. `answer(args)`
    returns the evaluate tool's payload; `connect` the hestia_connect payload.

    Transport sessions are stateful like the daemon's (rmcp LocalSessionManager): `initialize` mints an
    mcp-session-id, any other request must carry a live one or is answered HTTP 404, and `expire()` forgets
    them all, as a daemon restart does. `inits` records the session header each initialize arrived with."""

    def __init__(self, answer, connect=None):
        import http.server
        import socketserver
        self.td = tempfile.TemporaryDirectory()
        self.path = str(Path(self.td.name) / "h.sock")
        self.asked, self.connects, self.inits, self.live, self.rejected = [], 0, [], set(), 0
        fake = self

        class H(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def address_string(self):
                return "unix"

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                sid = self.headers.get("mcp-session-id")
                if body.get("method") == "initialize":
                    fake.inits.append(sid)
                    sid = f"m{len(fake.inits)}"
                    fake.live.add(sid)
                elif sid not in fake.live:
                    fake.rejected += 1
                    self.send_response(404)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                if body.get("method") == "notifications/initialized":
                    self.send_response(202)
                    self.end_headers()
                    return
                if body["method"] == "initialize":
                    result = {"protocolVersion": "2025-03-26", "capabilities": {}}
                else:
                    name, args = body["params"]["name"], body["params"]["arguments"]
                    if name == "hestia_connect":
                        fake.connects += 1
                        payload = connect or {"sessionId": f"s{fake.connects}",
                                              "caller": {"basis": "peercred", "uid": ME}}
                    else:
                        fake.asked.append(args)
                        payload = answer(args)
                    result = {"content": [{"type": "text", "text": json.dumps(payload)}]}
                # the daemon streams: reply as SSE, the harder of the two shapes
                data = f"event: message\ndata: {json.dumps({'jsonrpc': '2.0', 'id': body['id'], 'result': result})}\n\n"
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("mcp-session-id", sid)
                self.end_headers()
                self.wfile.write(data.encode())

        class S(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
            daemon_threads = True

        self.srv = S(self.path, H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def expire(self):
        self.live.clear()

    def close(self):
        self.srv.shutdown()
        self.srv.server_close()
        self.td.cleanup()


def _evaluation(verdict, rule, role="role:constellation:member"):
    return {"subject": {"type": "member", "id": "tester", "role": role, "role_normalized": False},
            "context": {"verdict": verdict, "rule": rule, "reason": "r"},
            "r6": {"rules": {"rule_id": rule, "law_generation": "policy:sha256:ab"}}, "permits": False}


def test_law_resource_names_github_by_its_source_never_by_the_caller():
    for src in ("git@github.com:dp-web4/SAGE.git", "https://github.com/dp-web4/SAGE", "ssh://git@github.com/dp-web4/SAGE.git"):
        assert gm.law_resource("anything", src) == "github:dp-web4/SAGE", src
    assert gm.law_resource("r", "file:///tmp/x.git") == "repo:r"
    assert gm.law_resource("r", "https://github.com.evil/dp-web4/SAGE") == "repo:r"


def test_hestia_allows_only_with_a_rule_and_the_default_is_a_deny():
    h = _FakeHestia(lambda a: _evaluation("allow", "git-publish-tester" if a["target"].endswith("tester/x") else None))
    try:
        law = gm.HestiaLaw(h.path, "git-manager", {"tester": "role:constellation:member"})
        assert law.ready() is True
        ok, basis, ev = law.decide("tester", "push", "github:dp-web4/SAGE:branch:tester/x")
        assert ok and basis == "git-publish-tester" and ev["law_generation"] == "policy:sha256:ab", ev
        asked = h.asked[-1]
        assert asked["subject"] == "tester" and asked["tool_name"] == "git_publish", asked
        assert asked["subject_role"] == "role:constellation:member" and asked["session_id"] == "s1", asked
        ok, basis, _ = law.decide("tester", "push", "github:dp-web4/SAGE:branch:tester/y")
        assert not ok and basis == "law_default", "a default allow with no rule is not an allow"
        h2 = _FakeHestia(lambda a: _evaluation("deny", "no-beings-publish"))
        try:
            ok, basis, _ = gm.HestiaLaw(h2.path).decide("tester", "push", "t")
            assert not ok and basis == "no-beings-publish"
        finally:
            h2.close()
    finally:
        h.close()


def test_hestia_that_cannot_answer_is_unavailable_never_a_deny():
    missing = gm.HestiaLaw("/nonexistent/hestia.sock")
    for call in (missing.ready, lambda: missing.decide("tester", "push", "t")):
        try:
            call()
            raise AssertionError("an absent socket answered")
        except gm.LawUnavailable as e:
            assert "socket" in str(e), e
    unproven = _FakeHestia(lambda a: {"_hestia_error": {"code": "hestia.gate_evaluate_member_unproven", "message": "m"}})
    tcp_seen = _FakeHestia(lambda a: _evaluation("allow", "x"), connect={"sessionId": "s", "caller": {"basis": "asserted"}})
    no_verdict = _FakeHestia(lambda a: {"subject": {}})
    try:
        for h, says in ((unproven, "unproven"), (tcp_seen, "not peercred"), (no_verdict, "no verdict")):
            try:
                gm.HestiaLaw(h.path).decide("tester", "push", "t")
                raise AssertionError(f"{says}: answered")
            except gm.LawUnavailable as e:
                assert says in str(e), e
    finally:
        for h in (unproven, tcp_seen, no_verdict):
            h.close()


def test_a_daemon_that_forgot_the_session_is_asked_again_once():
    state = {"n": 0}

    def answer(a):
        state["n"] += 1
        if a["session_id"] == "s1":
            return {"_hestia_error": {"code": "hestia.gate_evaluate_unattributed", "message": "restarted"}}
        return _evaluation("allow", "rule-1")

    h = _FakeHestia(answer)
    try:
        ok, basis, _ = gm.HestiaLaw(h.path).decide("tester", "push", "t")
        assert ok and basis == "rule-1" and h.connects == 2, (h.connects, basis)
    finally:
        h.close()


def test_a_daemon_that_forgot_the_transport_session_is_initialized_afresh_once():
    """NOVA, #1837 @59cbc390: after a daemon restart the cached MCP session id is answered HTTP 404 before any
    tool runs. The manager must drop BOTH cached ids, initialize without a session header, and recover without
    restarting itself; a daemon that keeps refusing stays unavailable, never a deny."""
    h = _FakeHestia(lambda a: _evaluation("allow", "rule-1"))
    try:
        law = gm.HestiaLaw(h.path)
        assert law.decide("tester", "push", "t")[0] and h.inits == [None], h.inits
        h.expire()                                    # the daemon restarted: m1 and s1 are gone
        ok, basis, _ = law.decide("tester", "push", "t")
        assert ok and basis == "rule-1", basis
        assert h.rejected == 1 and h.inits == [None, None], (h.rejected, h.inits)  # sessionless re-initialize
        assert h.connects == 2 and h.asked[-1]["session_id"] == "s2", h.asked[-1]
        assert law.ready() is True and h.inits == [None, None], "recovered for good: no further handshakes"
    finally:
        h.close()

    class _Amnesiac(_FakeHestia):        # forgets every transport session as soon as it is minted
        def __init__(self):
            super().__init__(lambda a: _evaluation("allow", "rule-1"))
            self.live = type("Never", (set,), {"__contains__": lambda s, x: False})()

    a = _Amnesiac()
    try:
        try:
            gm.HestiaLaw(a.path).decide("tester", "push", "t")
            raise AssertionError("a daemon that never keeps a session answered")
        except gm.LawUnavailable as e:
            assert "404" in str(e) and len(a.inits) == 2, (e, a.inits)  # one recovery attempt, then unavailable
    finally:
        a.close()


def test_a_push_asks_hestia_about_the_requester_by_the_sources_name():
    h = _FakeHestia(lambda a: _evaluation("allow", None))
    f = Fixture(law=gm.HestiaLaw(h.path))
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        a = refused(f.push("tester/x"), "law_denied")
        assert a["detail"]["rule"] == "law_default" and a["detail"]["target"] == "repo:r:branch:tester/x", a
        assert "no rule names this act" in a["reason"] and a["detail"]["law_rule"] is None, a
        assert h.asked[-1]["subject"] == "tester" and h.asked[-1]["target"] == "repo:r:branch:tester/x"
    finally:
        f.close()
        h.close()


# ── M2.5: reading is a governed act (dp 12-10) ──────────────────────────────────────────────────────────────
class _ReadLaw:
    """Allows a target matching one of `allow` (fnmatch), with that pattern as its rule; else the society default,
    which the manager must read as a deny. Records every question, so a test can say what was asked, and when."""

    def __init__(self, allow=(), ready=True, raises=None):
        self.allow, self.asked, self._ready, self._raises = list(allow), [], ready, raises

    def ready(self):
        return self._ready

    def decide(self, member, verb, target):
        import fnmatch
        if self._raises:
            raise gm.LawUnavailable(self._raises)
        self.asked.append((member, verb, target))
        for pat in self.allow:
            if fnmatch.fnmatchcase(target, pat):
                return True, f"rule:{pat}", {"verdict": "allow"}
        return False, "law_default", {"verdict": "allow", "law_rule": None}


OWN = "repo:r:branch:tester/*"


def _read(f, **kw):
    return gm.request(f.sock, {"verb": "read", "repo": "r", **kw})


def _branch(f, name, path="a.txt", text="a\n"):
    """A commit on a new branch `name` from main, published to the origin directly (the fixture's forge)."""
    sh(f.work, "checkout", "-q", "-B", name, "main")
    sha = f.commit(path, text, f"work\n\nSeat: {f.member}")
    sh(f.work, "push", "-q", "origin", f"+HEAD:{name}")          # the forge's own history; may replace a branch
    sh(f.work, "checkout", "-q", "main")
    return sha


def test_a_read_asks_the_law_about_the_branch_before_the_copy_is_touched():
    law = _ReadLaw([OWN])
    f = Fixture(law=law)
    try:
        sha = _branch(f, "tester/x")
        a = refused(_read(f, kind="blob", ref="main", path="README"), "law_denied")
        assert a["detail"]["rule"] == "law_default" and a["detail"]["target"] == "repo:r:branch:main", a
        assert "git_read" in a["to_satisfy"], a
        # O: the denied read left no copy behind; the law spoke before anything was cloned or fetched
        assert not (f.mgr.state / "mirrors" / "r.git").exists()
        a = _read(f, kind="blob", ref="tester/x", path="a.txt")
        assert a["ok"] and a["payload"]["content"] == {"text": "a\n"}, a
        assert a["head"] == a["revision"] == sha, a
        assert a["law"] == [{"target": "repo:r:branch:tester/x", "rule": f"rule:{OWN}"}], a
        assert law.asked == [("tester", "read", "repo:r:branch:main"), ("tester", "read", "repo:r:branch:tester/x")]
    finally:
        f.close()


def test_without_the_law_nothing_is_read_and_an_unavailable_law_is_never_a_deny():
    f = Fixture()                                   # M1: no law configured
    try:
        _branch(f, "tester/x")
        a = refused(_read(f, kind="refs", ref="tester/x"), "law_required")
        assert a["predicate"] == "law" and "--hestia-socket" in a["to_satisfy"], a
        assert "payload" not in a
    finally:
        f.close()
    for law in (_ReadLaw(ready=False), _ReadLaw(raises="gate degraded")):
        f = Fixture(law=law)
        try:
            refused(_read(f, kind="refs", ref="tester/x"), "law.unavailable")
        finally:
            f.close()


def test_a_sha_is_read_only_from_within_an_allowed_branch():
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        first = _branch(f, "tester/x")
        sh(f.work, "checkout", "-q", "tester/x")
        second = f.commit("b.txt", "b\n", "more\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "HEAD:tester/x")
        sh(f.work, "checkout", "-q", "main")
        elsewhere = f.commit("m.txt", "main only\n", "on main\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "main")
        a = _read(f, kind="commit", ref="tester/x", revision=first[:12])
        assert a["ok"] and a["revision"] == first and a["head"] == second, a
        assert a["payload"]["parents"] and "Seat: tester" in a["payload"]["trailers"], a
        a = refused(_read(f, kind="blob", ref="tester/x", revision=elsewhere, path="m.txt"), "not_within_ref")
        assert "tester/x" in a["reason"], a
        refused(_read(f, kind="commit", ref="tester/x", revision="HEAD~1"), "bad_request")   # hex only, no rev syntax
        # a SHA in the place of the branch names a branch that does not exist, never the commit; and the law was
        # asked about that (non-)branch, which no rule covers
        refused(_read(f, kind="commit", ref=elsewhere), "law_denied")
    finally:
        f.close()


def test_a_head_that_moved_is_revision_mismatch_and_a_stale_copy_is_ambiguous():
    import shutil
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        old = _branch(f, "tester/x")
        new = _branch(f, "tester/x", "a.txt", "changed\n")
        a = refused(_read(f, kind="blob", ref="tester/x", path="a.txt", expect_head=old), "revision_mismatch")
        assert a["detail"] == {"head": new}, a
        refused(_read(f, kind="blob", ref="tester/x", path="a.txt", expect_head=old[:12]), "bad_request")
        assert _read(f, kind="blob", ref="tester/x", path="a.txt", expect_head=new)["ok"]
        shutil.move(str(f.origin), str(f.origin) + ".gone")      # the forge stops answering
        a = refused(_read(f, kind="refs", ref="tester/x"), "ambiguous")
        assert "payload" not in a and a["predicate"] == "fresh", a
    finally:
        f.close()


def test_a_diff_asks_about_a_base_branch_too_and_pins_both_ends():
    law = _ReadLaw([OWN])
    f = Fixture(law=law)
    try:
        sha = _branch(f, "tester/x", "a.txt", "one\ntwo\n")
        base = sh(f.work, "rev-parse", "main").stdout.strip()
        a = refused(_read(f, kind="diff", ref="tester/x", base="main"), "law_denied")
        assert a["detail"]["target"] == "repo:r:branch:main", a
        a = _read(f, kind="diff", ref="tester/x", base=base, patch=True)     # a SHA within the branch: one question
        assert a["ok"] and a["base"] == base and a["revision"] == sha, a
        assert law.asked[-1] == ("tester", "read", "repo:r:branch:tester/x")
        [row] = a["payload"]["files"]
        assert (row["path"], row["status"], row["added"], row["deleted"]) == ("a.txt", "A", 2, 0), row
        assert "+two" in a["payload"]["patch"]["text"], a
        law.allow.append("repo:r:branch:main")
        a = _read(f, kind="diff", ref="tester/x", base="main")
        assert a["ok"] and [r["target"] for r in a["law"]] == ["repo:r:branch:tester/x", "repo:r:branch:main"], a
        assert "patch" not in a["payload"], a
    finally:
        f.close()


def test_listing_a_namespace_is_one_recursive_question():
    law = _ReadLaw(["repo:r:branch:tester/**"])
    f = Fixture(law=law)
    try:
        x, y = _branch(f, "tester/x"), _branch(f, "tester/y", "b.txt")
        a = _read(f, kind="refs", prefix="tester/")
        assert a["ok"] and a["payload"]["refs"] == {"tester/x": x, "tester/y": y}, a
        assert law.asked == [("tester", "read", "repo:r:branch:tester/**")]
        refused(_read(f, kind="refs", prefix="tester"), "bad_branch")              # a prefix ends in '/'
        refused(_read(f, kind="refs", prefix="tester/", ref="tester/x"), "bad_request")
    finally:
        f.close()


def test_a_read_is_recorded_by_its_fact_never_its_content():
    import hashlib
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        _branch(f, "tester/x", "a.txt", "SENTINEL-CONTENT\n")
        a = _read(f, kind="blob", ref="tester/x", path="a.txt")
        body = json.dumps(a["payload"], sort_keys=True, separators=(",", ":")).encode()
        assert a["payload_sha256"] == hashlib.sha256(body).hexdigest() and a["payload_bytes"] == len(body), a
        assert "SENTINEL" not in f.mgr.journal.read_text()
        e = [e for e in f.journal() if e.get("verb") == "read"][-1]
        assert e["answer"]["payload_sha256"] == a["payload_sha256"] and e["answer"]["revision"] == a["revision"]
        assert (e["kind"], e["ref"], e["path"]) == ("blob", "tester/x", "a.txt"), e
    finally:
        f.close()


def test_content_is_bounded_exact_and_never_a_secret_shaped_name():
    law = _ReadLaw([OWN])
    f = Fixture(law=law)
    try:
        _branch(f, "tester/x", "big.txt", "x" * 4000)
        sh(f.work, "checkout", "-q", "tester/x")
        (f.work / "bin.dat").write_bytes(b"\xff\x00\xfe")
        sh(f.work, "add", "-A")
        sh(f.work, "commit", "-q", "-m", "bin\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "HEAD:tester/x")
        sh(f.work, "checkout", "-q", "main")
        f.mgr.read_max = 1000
        a = refused(_read(f, kind="blob", ref="tester/x", path="big.txt"), "too_large")
        assert a["detail"] == {"bytes": 4000}, a
        f.mgr.read_max = gm.READ_MAX
        import base64
        a = _read(f, kind="blob", ref="tester/x", path="bin.dat")
        assert base64.b64decode(a["payload"]["content"]["base64"]) == b"\xff\x00\xfe", a
        asked = len(law.asked)
        refused(_read(f, kind="blob", ref="tester/x", path=_secret_path()), "secret_path")
        for bad in ("../etc/x", "/abs", "a//b", ""):
            refused(_read(f, kind="blob", ref="tester/x", path=bad), "bad_path")
        assert len(law.asked) == asked, "a malformed or secret-shaped read is refused before the law is asked"
        refused(_read(f, kind="blob", ref="tester/x", path="nope.txt"), "no_such_path")
        refused(_read(f, kind="blob", ref="tester/x", path="README/x"), "no_such_path")
        t = _read(f, kind="tree", ref="tester/x")
        names = {e["name"]: e["type"] for e in t["payload"]["entries"]}
        assert names == {"README": "blob", "big.txt": "blob", "bin.dat": "blob"}, t
        refused(_read(f, kind="tree", ref="tester/x", path="README"), "no_such_path")    # a blob, not a tree
    finally:
        f.close()


def test_a_secret_shaped_file_is_served_by_no_kind_of_read():
    """NOVA P1 / mcnugget on #1854: a diff's patch IS the content a blob read refuses, added lines and removed."""
    secret, marker = _secret_path(), "SECRET-LINE-CONTENT"
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        sh(f.work, "checkout", "-q", "-B", "tester/x", "main")
        (f.work / "ok.txt").write_text("fine\n")
        p = f.work / secret
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(f"{marker}\n")
        sh(f.work, "add", "-A")
        sh(f.work, "commit", "-q", "-m", "adds it (pushed some other way)\n\nSeat: tester")
        added = sh(f.work, "rev-parse", "HEAD").stdout.strip()
        sh(f.work, "rm", "-q", secret)
        sh(f.work, "commit", "-q", "-m", "removes it\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "+HEAD:tester/x")
        sh(f.work, "checkout", "-q", "main")
        base = sh(f.work, "rev-parse", "main").stdout.strip()
        answers = [
            refused(_read(f, kind="blob", ref="tester/x", revision=added, path=secret), "secret_path"),
            refused(_read(f, kind="diff", ref="tester/x", base=base, revision=added, path=secret, patch=True),
                    "secret_path"),
            refused(_read(f, kind="diff", ref="tester/x", base=base, revision=added, path=secret), "secret_path"),
            refused(_read(f, kind="diff", ref="tester/x", base=base, revision=added, patch=True), "secret_path"),
            refused(_read(f, kind="diff", ref="tester/x", base=added, patch=True), "secret_path"),  # removed lines
        ]
        assert answers[3]["detail"] == {"paths": [secret]} and "without --patch" in answers[3]["next"], answers[3]
        # names and counts are not content: the rows stay readable, and so is the patch of every other path
        rows = _read(f, kind="diff", ref="tester/x", base=base, revision=added)
        assert {r["path"] for r in rows["payload"]["files"]} == {"ok.txt", secret}, rows
        other = _read(f, kind="diff", ref="tester/x", base=base, revision=added, path="ok.txt", patch=True)
        assert "+fine" in other["payload"]["patch"]["text"], other
        assert marker not in json.dumps([answers, rows, other]) and marker not in f.mgr.journal.read_text()
    finally:
        f.close()


def test_the_cap_bounds_every_answer_not_only_a_file():
    """NOVA P2 on #1854: a tree, a namespace, a commit message and a diff's rows outgrow a cap as surely as a file."""
    f = Fixture(law=_ReadLaw(["repo:r:branch:tester/**"]))
    try:
        sh(f.work, "checkout", "-q", "-B", "tester/x", "main")
        for i in range(60):
            (f.work / f"file-with-a-long-enough-name-{i:03d}.txt").write_text(f"{i}\n")
        sh(f.work, "add", "-A")
        sh(f.work, "commit", "-q", "-m", "many\n\n" + "a long message line. " * 200 + "\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "+HEAD:tester/x", *[f"HEAD:refs/heads/tester/b{i:02d}" for i in range(80)])
        sh(f.work, "checkout", "-q", "main")
        f.mgr.read_max = 3000
        cases = {"tree": dict(kind="tree", ref="tester/x"), "commit": dict(kind="commit", ref="tester/x"),
                 "diff": dict(kind="diff", ref="tester/x", base="main"), "refs": dict(kind="refs", prefix="tester/")}
        f.mgr.law.allow.append("repo:r:branch:main")
        for kind, req in cases.items():
            a = refused(_read(f, **req), "too_large")
            assert a["detail"]["bytes"] > 3000 and a["next"] == gm._Reader.NARROWER[kind], (kind, a)
        assert _read(f, kind="refs", ref="tester/x")["ok"]                    # a small answer still passes
    finally:
        f.close()


def test_a_kind_that_needs_the_forge_says_so_and_status_names_the_mode():
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        a = refused(_read(f, kind="proposal", ref="tester/x"), "kind_unavailable")
        assert "M3" in a["to_satisfy"], a
        refused(_read(f, kind="everything", ref="tester/x"), "unknown_kind")
        refused(_read(f, kind="refs", ref="no such branch"), "bad_branch")
        refused(_read(f, kind="refs", ref="tester/none"), "no_such_ref")
        s = gm.request(f.sock, {"verb": "status"})
        assert s["mode"].startswith("M2") and "read" in s["verbs"], s
    finally:
        f.close()
    f = Fixture()
    try:
        assert gm.request(f.sock, {"verb": "status"})["mode"].startswith("M1")
    finally:
        f.close()


# ── the record ──────────────────────────────────────────────────────────────────────────────────────────────
# ── checkout: a branch out, as a bundle ─────────────────────────────────────────────────────────────────────
def _caller(f):
    """The caller's own repository: a clone holding main only, never the branch it will check out."""
    dest = Path(f.td.name) / f"caller{len(list(Path(f.td.name).glob('caller*')))}"
    subprocess.run(["git", "clone", "-q", "--single-branch", "-b", "main", str(f.origin), str(dest)], check=True,
                   env=ENV, capture_output=True)
    return dest


def _checkout(f, into, ref, have=(), expect_head=None):
    import types
    return gm.client_checkout(types.SimpleNamespace(socket=f.sock, repo="r", ref=ref, into=str(into),
                                                    have=list(have), expect_head=expect_head, as_member=None))


def _co(f, ref, haves=(), **kw):
    """The bare protocol: the answer, and the bundle bytes that followed it (b"" when none did)."""
    out = Path(f.td.name) / "raw.bundle"
    out.unlink(missing_ok=True)
    a = gm.request(f.sock, {"verb": "checkout", "repo": "r", "ref": ref,
                                "haves": haves if isinstance(haves, str) else list(haves), **kw}, out=out)
    return a, (out.read_bytes() if out.exists() else b"")


def _left_behind(f):
    return sorted(p.name for p in (f.mgr.state / "incoming").iterdir())


def test_a_checkout_asks_the_law_first_and_lands_in_a_ref_never_the_tree():
    law = _ReadLaw([OWN])
    f = Fixture(law=law)
    try:
        sha = _branch(f, "tester/x")
        main = sh(f.origin, "rev-parse", "main").stdout.strip()
        caller = _caller(f)
        a = refused(_checkout(f, caller, "main"), "law_denied")
        assert "git_checkout" in a["to_satisfy"] and a["detail"]["target"] == "repo:r:branch:main", a
        assert not (f.mgr.state / "mirrors" / "r.git").exists()      # O: refused before the copy was touched
        a = _checkout(f, caller, "tester/x")
        assert a["ok"] and a["into"] == "refs/remotes/git-manager/tester/x" and a["head"] == sha, a
        assert a["commits"] == 1 and a["prerequisites"] == [main], a           # the caller held main: not resent
        assert a["law"] == [{"target": "repo:r:branch:tester/x", "rule": f"rule:{OWN}"}], a
        assert sh(caller, "rev-parse", a["into"]).stdout.strip() == sha
        # the caller's working tree and branch are its own: nothing checked out, nothing changed
        assert sh(caller, "rev-parse", "--abbrev-ref", "HEAD").stdout.strip() == "main"
        assert sh(caller, "status", "--porcelain").stdout == ""
        assert [v for _m, v, _t in law.asked] == ["checkout", "checkout"], law.asked
        assert _left_behind(f) == [], _left_behind(f)
    finally:
        f.close()


def test_without_the_law_nothing_is_checked_out_and_an_unavailable_law_is_never_a_deny():
    f = Fixture()
    try:
        _branch(f, "tester/x")
        a, data = _co(f, "tester/x")
        refused(a, "law_required")
        assert "checkout is a governed act" in a["reason"] and data == b"", a
    finally:
        f.close()
    for law in (_ReadLaw(ready=False), _ReadLaw(raises="gate degraded")):
        f = Fixture(law=law)
        try:
            refused(_co(f, "tester/x")[0], "law.unavailable")
        finally:
            f.close()


def test_a_checkout_carries_only_what_the_caller_lacks_and_is_journaled_by_its_fact():
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        first = _branch(f, "tester/x")
        caller = _caller(f)
        assert _checkout(f, caller, "tester/x")["ok"]
        sh(caller, "branch", "-q", "mine", "refs/remotes/git-manager/tester/x")      # the caller now holds it
        sh(f.work, "checkout", "-q", "tester/x")
        second = f.commit("b.txt", "b\n", "more\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "HEAD:tester/x")
        sh(f.work, "checkout", "-q", "main")
        a = refused(_checkout(f, caller, "tester/x", expect_head=first), "revision_mismatch")
        assert a["detail"] == {"head": second}, a
        a = _checkout(f, caller, "tester/x", expect_head=second)
        assert a["ok"] and a["commits"] == 1 and a["prerequisites"] == [first], a
        assert sh(caller, "rev-parse", a["into"]).stdout.strip() == second
        a = _checkout(f, caller, "tester/x")                  # it holds the head now: nothing to carry
        assert a["ok"] and a["up_to_date"] and a["bundle_bytes"] == 0 and a["commits"] == 0, a
        rows = [e for e in f.journal() if e.get("verb") == "checkout"]
        served = [r for r in rows if r["answer"].get("bundle_bytes")]
        assert len(served) == 2 and all(len(r["answer"]["bundle_sha256"]) == 64 for r in served), served
        assert not any("_bundle" in r["answer"] for r in rows) and all(r["ref"] == "tester/x" for r in rows), rows
        assert _left_behind(f) == []
    finally:
        f.close()


def test_a_have_the_copy_does_not_know_or_that_is_off_the_branch_carries_nothing_of_it():
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        head = _branch(f, "tester/x")
        start = sh(f.origin, "rev-parse", "main").stdout.strip()
        elsewhere = f.commit("m.txt", "main only\n", "on main\n\nSeat: tester")   # main moves past the branch point
        sh(f.work, "push", "-q", "origin", "main")
        a, data = _co(f, "tester/x", ["f" * 40, elsewhere])
        # the unknown SHA is dropped; the off-branch one bounds the bundle only at what it shares with the branch
        assert a["ok"] and a["commits"] == 1 and a["prerequisites"] == [start], a
        assert len(data) == a["bundle_bytes"] and data.startswith(b"# v2 git bundle"), a
        assert elsewhere not in json.dumps(a)
        for p in a["prerequisites"]:
            sh(f.origin, "merge-base", "--is-ancestor", p, head)                # every prerequisite is the branch's
        a, data = _co(f, "tester/x", ["f" * 40])                                 # knows nothing: the whole branch
        assert a["ok"] and a["commits"] == 2 and a["prerequisites"] == [] and data, a
        refused(_co(f, "tester/x", [head[:12]])[0], "bad_request")              # an abbreviation is not a have
        refused(_co(f, "tester/x", ["a" * 40] * (gm.HAVES_MAX + 1))[0], "bad_request")
        refused(_co(f, "tester/x", "notalist")[0], "bad_request")
        refused(_co(f, "tester/x", expect_head=head[:12])[0], "bad_request")
        import shutil
        shutil.move(str(f.origin), str(f.origin) + ".gone")      # the forge stops answering: no stale bundle
        a, data = _co(f, "tester/x")
        refused(a, "ambiguous")
        assert a["predicate"] == "fresh" and data == b"" and _left_behind(f) == [], a
    finally:
        f.close()


def test_a_checkout_whose_commits_write_a_secret_shaped_file_is_refused_unless_the_caller_holds_them():
    secret, marker = _secret_path(), "SECRET-LINE-CONTENT"
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        sh(f.work, "checkout", "-q", "-B", "tester/x", "main")
        p = f.work / secret
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(f"{marker}\n")
        sh(f.work, "add", "-A")
        sh(f.work, "commit", "-q", "-m", "adds it (pushed some other way)\n\nSeat: tester")
        added = sh(f.work, "rev-parse", "HEAD").stdout.strip()
        sh(f.work, "rm", "-q", secret)
        sh(f.work, "commit", "-q", "-m", "removes it\n\nSeat: tester")
        removed = sh(f.work, "rev-parse", "HEAD").stdout.strip()
        after = f.commit("ok.txt", "fine\n", "later\n\nSeat: tester")
        sh(f.work, "push", "-q", "origin", "+HEAD:tester/x")
        sh(f.work, "checkout", "-q", "main")
        main = sh(f.origin, "rev-parse", "main").stdout.strip()
        # removed at the head, it is still in the history a bundle from main would carry
        a, data = _co(f, "tester/x", [main])
        refused(a, "secret_path")
        assert a["detail"] == {"paths": [secret]} and "--have" in a["next"] and data == b"", a
        # a caller holding the commit that wrote it is sent only what came after: a deletion writes nothing
        a, data = _co(f, "tester/x", [added])
        assert a["ok"] and a["commits"] == 2 and a["prerequisites"] == [added], a
        a, data = _co(f, "tester/x", [removed])
        assert a["ok"] and a["commits"] == 1 and a["head"] == after, a
        assert marker not in f.mgr.journal.read_text() and _left_behind(f) == []
    finally:
        f.close()


def _orphan(f, name, path, text):
    """A ROOT commit on a new branch `name`, holding only `path`."""
    sh(f.work, "checkout", "-q", "--orphan", name)
    sh(f.work, "rm", "-rfq", ".")
    return f.commit(path, text, f"a root of its own\n\nSeat: {f.member}")


def test_a_root_commits_files_are_checked_whatever_log_showroot_says():
    """mcnugget, #1862: `git log` shows a root commit's files only by default. With log.showRoot=false in the
    manager's own or its copy's config, a secret or token a ROOT commit adds was in no list, so a first checkout,
    and a push of a new root, carried it unchecked. Every check that reads commits now passes --root."""
    secret, token = _secret_path(), "gh" + "p_" + "A1b2C3d4" * 5
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        mirror, _ = f.mgr.mirror("r")
        sh(mirror, "config", "log.showRoot", "false")
        _orphan(f, "tester/root", secret, "root secret\n")
        sh(f.work, "push", "-q", "origin", "+HEAD:tester/root")
        a, data = _co(f, "tester/root")
        refused(a, "secret_path")
        assert a["detail"] == {"paths": [secret]} and data == b"", a
        _orphan(f, "tester/b", secret, "another root secret\n")
        a = refused(f.push("tester/b"), "secret_shaped_path")
        assert a["detail"] == [secret], a
        _orphan(f, "tester/c", "notes.md", f"see {token} here\n")
        a = refused(f.push("tester/c"), "token_shaped_content")
        assert a["detail"] == ["notes.md:1 (github-token)"], a
        f.mgr.blob_max = 1000                              # and a root's large file is named, not left as an id
        _orphan(f, "tester/d", "big.txt", "x" * 5000)
        a = refused(f.push("tester/d"), "file_too_large")
        assert a["detail"] == ["big.txt (5000 bytes)"], a
    finally:
        f.close()


def test_a_bundle_over_the_cap_is_refused_and_nothing_is_left_behind():
    f = Fixture(law=_ReadLaw([OWN]))
    try:
        _branch(f, "tester/x", "big.txt", os.urandom(4000).hex())
        f.mgr.bundle_max = 1000
        a, data = _co(f, "tester/x")
        refused(a, "too_large")
        assert a["detail"]["bytes"] > 1000 and "--have" in a["next"] and data == b"", a
        assert _left_behind(f) == []
        f.mgr.bundle_max = gm.BUNDLE_MAX
        assert _co(f, "tester/x")[0]["ok"]
    finally:
        f.close()


def test_every_answer_is_journaled_refusals_included_and_status_shows_them():
    f = Fixture()
    try:
        f.commit("a.txt", "a\n", "work\n\nSeat: tester")
        f.push("main")
        f.push("tester/x")
        rows = [e for e in f.journal() if e.get("verb") == "push"]
        assert [r["answer"]["ok"] for r in rows] == [False, True]
        assert rows[0]["checks"][-1] == {"predicate": "not_default_branch", "ok": False, "code": "default_branch"}
        assert all(r["uid"] == ME and r["proof"] == "uid" for r in rows)
        recent = gm.request(f.sock, {"verb": "status"})["recent"]
        assert [(r["verb"], r["ok"], r["code"]) for r in recent if r["verb"] == "push"] == \
            [("push", False, "default_branch"), ("push", True, None)], recent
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


TESTS = [
    test_the_uid_decides_not_the_request,
    test_an_unknown_account_is_refused,
    test_a_shared_account_must_name_its_agent_and_is_recorded_as_asserted,
    test_a_member_with_its_own_account_can_never_be_asserted,
    test_a_members_file_cannot_make_an_account_holder_assertable,
    test_an_asserted_caller_cannot_force,
    test_the_green_path_publishes_nothing_and_says_what_it_would,
    test_a_partial_copy_runs_the_same_checks,
    test_main_is_never_published,
    test_another_members_prefix_is_refused,
    test_an_unknown_repo_and_an_unknown_verb_name_what_exists,
    test_a_push_without_a_bundle_is_refused,
    test_a_bundle_over_the_cap_is_refused_unread_and_says_split,
    test_the_default_cap_is_under_githubs_push_cutoff,
    test_a_bundle_on_commits_the_repository_lacks_is_refused_after_a_refresh,
    test_an_unattributed_commit_is_refused_and_named,
    test_a_trailer_naming_someone_else_is_not_attribution,
    test_a_commit_under_someone_elses_address_is_refused,
    test_a_member_with_no_configured_address_is_refused,
    test_a_secret_shaped_path_is_refused_by_the_gates_own_list,
    test_a_secret_added_then_removed_is_still_refused,
    test_a_workflow_change_is_the_supervisors,
    test_a_token_shaped_line_is_refused_by_file_and_line_never_by_text,
    test_a_name_git_would_quote_is_checked_as_the_name_it_is,
    test_an_added_line_that_looks_like_a_patch_header_is_still_content,
    test_a_carriage_return_inside_a_line_does_not_split_it,
    test_a_path_that_begins_with_a_newline_keeps_its_name,
    test_content_that_only_a_merge_commit_adds_is_seen,
    test_new_means_unreachable_from_any_ref_the_copy_holds,
    test_a_large_file_is_refused,
    test_a_large_file_with_an_awkward_name_is_measured_and_named,
    test_a_non_fast_forward_needs_force_on_your_own_prefix,
    test_nothing_new_is_refused,
    test_an_unavailable_law_is_law_unavailable_never_a_deny,
    test_a_law_deny_names_its_rule_and_an_allow_is_recorded,
    test_law_resource_names_github_by_its_source_never_by_the_caller,
    test_hestia_allows_only_with_a_rule_and_the_default_is_a_deny,
    test_hestia_that_cannot_answer_is_unavailable_never_a_deny,
    test_a_daemon_that_forgot_the_session_is_asked_again_once,
    test_a_daemon_that_forgot_the_transport_session_is_initialized_afresh_once,
    test_a_push_asks_hestia_about_the_requester_by_the_sources_name,
    test_a_read_asks_the_law_about_the_branch_before_the_copy_is_touched,
    test_without_the_law_nothing_is_read_and_an_unavailable_law_is_never_a_deny,
    test_a_sha_is_read_only_from_within_an_allowed_branch,
    test_a_head_that_moved_is_revision_mismatch_and_a_stale_copy_is_ambiguous,
    test_a_diff_asks_about_a_base_branch_too_and_pins_both_ends,
    test_listing_a_namespace_is_one_recursive_question,
    test_a_read_is_recorded_by_its_fact_never_its_content,
    test_content_is_bounded_exact_and_never_a_secret_shaped_name,
    test_a_secret_shaped_file_is_served_by_no_kind_of_read,
    test_the_cap_bounds_every_answer_not_only_a_file,
    test_a_kind_that_needs_the_forge_says_so_and_status_names_the_mode,
    test_a_checkout_asks_the_law_first_and_lands_in_a_ref_never_the_tree,
    test_without_the_law_nothing_is_checked_out_and_an_unavailable_law_is_never_a_deny,
    test_a_checkout_carries_only_what_the_caller_lacks_and_is_journaled_by_its_fact,
    test_a_have_the_copy_does_not_know_or_that_is_off_the_branch_carries_nothing_of_it,
    test_a_checkout_whose_commits_write_a_secret_shaped_file_is_refused_unless_the_caller_holds_them,
    test_a_root_commits_files_are_checked_whatever_log_showroot_says,
    test_a_bundle_over_the_cap_is_refused_and_nothing_is_left_behind,
    test_every_answer_is_journaled_refusals_included_and_status_shows_them,
    test_an_unreachable_manager_says_so_and_nothing_else_happens,
    test_a_malformed_header_is_a_refusal_not_a_dropped_connection,
]


def main():
    defined = {k for k in globals() if k.startswith("test_")}
    listed = {t.__name__ for t in TESTS}
    if defined != listed:
        # An explicit list can go stale; staleness is RED, not a silently smaller run (tools/claimable_test.py).
        print(f"FAIL TESTS is stale: defined-not-listed={sorted(defined - listed)} "
              f"listed-not-defined={sorted(listed - defined)}")
        return 1
    failed = []
    for t in TESTS:
        try:
            t()
            print(f"PASS {t.__name__}")
        except Exception as e:  # noqa: BLE001
            failed.append(t.__name__)
            print(f"FAIL {t.__name__}: {type(e).__name__}: {e}")
    print(f"\n{len(TESTS) - len(failed)}/{len(TESTS)} passed")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
