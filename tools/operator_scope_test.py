#!/usr/bin/env python3
"""Contract tests for tools/operator_scope.py: the operator's scope rulings from a terminal.

A fake daemon on loopback plays the four routes the tool uses, with the daemon's shapes:
`POST /api/operator/challenge` -> {challenge}; `POST /api/operator/session` {lct_id, challenge, signature(hex)}
-> {token}; `GET /api/scope/requests` and `POST /api/scope/decide` refuse without that bearer token.

What is pinned:
  - the session is opened with a signature over the CHALLENGE BYTES, by the key in <home>/operator.key, and
    when an Ed25519 library is present the fake verifies it against the public key (not merely "some hex");
  - no route past sign-in is reached without the token, and the key never appears in any request;
  - `decide` without --apply sends NOTHING to /api/scope/decide;
  - the body is the page's scopeDecideBody: a refusal carries no duration/breadth, `--once` no breadth;
  - a durable grant states its modes (the daemon reads an omitted `modes` as all four);
  - a grant needs a reason, a non-pending request is not ruled, `--grant-path` needs `--recursive`;
  - the key signs only a challenge in the daemon's 64-hex shape: a mis-pointed endpoint offering other
    bytes gets no signature (the signer is never called), and a non-loopback endpoint is refused unasked.

Run: python3 tools/operator_scope_test.py   (or via pytest)
"""
import importlib.util
import io
import json
import os
import secrets
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

_HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("operator_scope", os.path.join(_HERE, "operator_scope.py"))
ops = importlib.util.module_from_spec(_spec)
sys.modules["operator_scope"] = ops
_spec.loader.exec_module(ops)

try:
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    HAVE_ED25519 = True
except ImportError:
    HAVE_ED25519 = False

LCT = "lct:web4:test-operator"
SEED = bytes(range(32))
TOKEN = "tok-" + secrets.token_hex(8)
REQUESTS = [
    {"request_id": "scope-aaa", "plugin_id": "being", "path": "/home/member/instance", "status": "pending",
     "reason": "its own home", "allowed_decisions": ["once", "session", "standing"]},
    {"request_id": "scope-bbb", "plugin_id": "being", "path": "/etc", "status": "refused", "reason": "x"},
]


def fake_signer(seed):
    # Deterministic stand-in when no Ed25519 library is installed: the fake then checks the bytes signed.
    return lambda msg: b"SIG:" + msg


class Fake:
    def __init__(self, challenge=None):
        self.seen = []          # (method, path, headers, body)
        self.forced_challenge = challenge   # serve this instead of a real nonce (a mis-pointed endpoint)
        self.challenges = set()
        self.pub = Ed25519PrivateKey.from_private_bytes(SEED).public_key() if HAVE_ED25519 else None
        fake = self

        class H(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def _send(self, code, obj):
                raw = json.dumps(obj).encode()
                self.send_response(code)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def _authed(self):
                return self.headers.get("authorization") == "Bearer " + TOKEN

            def do_GET(self):
                fake.seen.append(("GET", self.path, dict(self.headers), None))
                if self.path == "/api/scope/requests":
                    if not self._authed():
                        return self._send(401, {"error": "no operator session"})
                    return self._send(200, {"requests": REQUESTS, "pending": 1})
                self._send(404, {"error": "no route"})

            def do_POST(self):
                n = int(self.headers.get("content-length") or 0)
                body = json.loads(self.rfile.read(n) or b"{}")
                fake.seen.append(("POST", self.path, dict(self.headers), body))
                if self.path == "/api/operator/challenge":
                    c = fake.forced_challenge if fake.forced_challenge is not None else secrets.token_hex(32)
                    fake.challenges.add(c)
                    return self._send(200, {"challenge": c})
                if self.path == "/api/operator/session":
                    c = body.get("challenge")
                    if body.get("lct_id") != LCT or c not in fake.challenges:
                        return self._send(401, {"error": "bad session request"})
                    fake.challenges.discard(c)
                    sig = bytes.fromhex(body.get("signature", ""))
                    if fake.pub is not None:
                        try:
                            fake.pub.verify(sig, c.encode())
                        except Exception:
                            return self._send(401, {"error": "signature does not verify"})
                    elif sig != b"SIG:" + c.encode():
                        return self._send(401, {"error": "signed the wrong bytes"})
                    return self._send(200, {"token": TOKEN})
                if self.path == "/api/scope/decide":
                    if not self._authed():
                        return self._send(401, {"error": "no operator session"})
                    return self._send(200, {"ok": True, "request_id": body.get("request_id")})
                if self.path == "/api/scope/reroot":
                    if not self._authed():
                        return self._send(401, {"error": "no operator session"})
                    moved = [{"plugin_id": "being", "from": body["from"] + "/notes", "to": body["to"] + "/notes"}]
                    if body.get("from") == "/nothing/here":
                        return self._send(200, {"ok": True, "matched": 0, "moved": [], "note": "no standing grant"})
                    return self._send(200, {"ok": True, "matched": 1, "moved": moved,
                                            **({"dry_run": True} if body.get("dry_run") else {})})
                self._send(404, {"error": "no route"})

        self.srv = HTTPServer(("127.0.0.1", 0), H)
        self.url = f"http://127.0.0.1:{self.srv.server_address[1]}"
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def posts(self, path):
        return [b for m, p, _, b in self.seen if m == "POST" and p == path]


def _home():
    d = tempfile.mkdtemp()
    with open(os.path.join(d, "operator.key"), "w") as f:
        json.dump({"lct_id": LCT, "secret_key_hex": SEED.hex()}, f)
    return d


def run(fake, *args, signer=None, endpoint=None):
    out = io.StringIO()
    signer = signer or (ops.ed25519_signer if HAVE_ED25519 else fake_signer)
    try:
        rc = ops.main(["--endpoint", endpoint or fake.url, "--home", _home(), *args], signer_factory=signer, out=out)
    except SystemExit as e:
        return ("exit", str(e.code)), out.getvalue()
    return rc, out.getvalue()


def test_list_signs_in_and_shows_only_pending():
    f = Fake()
    rc, out = run(f, "list")
    assert rc == 0, out
    assert "scope-aaa" in out and "scope-bbb" not in out and "1 request(s) pending" in out
    assert len(f.posts("/api/operator/session")) == 1


def test_the_key_is_never_sent():
    f = Fake()
    run(f, "decide", "scope-aaa", "--grant", "--standing", "--recursive", "--modes", "rwed", "--reason", "own home", "--apply")
    wire = json.dumps([(m, p, h, b) for m, p, h, b in f.seen])
    assert SEED.hex() not in wire


def test_decide_without_apply_sends_nothing():
    f = Fake()
    rc, out = run(f, "decide", "scope-aaa", "--grant", "--standing", "--recursive", "--modes", "rwed", "--reason", "own home")
    assert rc == 0 and "dry run, nothing sent" in out, out
    assert f.posts("/api/scope/decide") == []


def test_standing_recursive_grant_body():
    f = Fake()
    rc, out = run(f, "decide", "scope-aaa", "--grant", "--standing", "--recursive", "--modes", "rwed", "--reason", "own home", "--apply")
    assert rc == 0, out
    assert f.posts("/api/scope/decide") == [
        {"request_id": "scope-aaa", "granted": True, "reason": "own home", "standing": True, "recursive": True,
         "modes": "rwed"}]
    assert all(h.get("Authorization") == "Bearer " + TOKEN or h.get("authorization") == "Bearer " + TOKEN
               for m, p, h, b in f.seen if p == "/api/scope/decide")


def test_refusal_and_once_bodies_carry_no_breadth():
    assert ops.decide_body("r", False, "", standing=True, recursive=True) == \
        {"request_id": "r", "granted": False, "reason": None}
    assert ops.decide_body("r", True, "why", once=True, recursive=True) == \
        {"request_id": "r", "granted": True, "reason": "why", "once": True}


def test_guards_before_anything_is_sent():
    for args, why in ((["decide", "scope-aaa", "--grant", "--standing"], "--reason is required"),
                      (["decide", "scope-aaa", "--refuse", "--standing"], "no duration or breadth"),
                      (["decide", "scope-aaa", "--refuse", "--modes", "r"], "no duration or breadth"),
                      (["decide", "scope-aaa", "--grant", "--grant-path", "/home", "--reason", "x"], "needs --recursive"),
                      (["decide", "scope-aaa", "--grant", "--standing", "--reason", "x"], "--modes is required"),
                      (["decide", "scope-aaa", "--grant", "--once", "--modes", "r", "--reason", "x"], "--once takes no"),
                      (["decide", "scope-aaa", "--grant", "--modes", "rr", "--reason", "x"], "at most once"),
                      (["decide", "scope-aaa", "--grant", "--modes", "rx", "--reason", "x"], "at most once")):
        f = Fake()
        rc, _ = run(f, *args)
        assert rc[0] == "exit" and why in rc[1], (args, rc)
        assert f.seen == [], args          # refused before signing in


def test_a_request_that_is_not_pending_is_not_ruled():
    f = Fake()
    rc, _ = run(f, "decide", "scope-bbb", "--refuse", "--apply")
    assert rc[0] == "exit" and "not pending" in rc[1]
    assert f.posts("/api/scope/decide") == []
    rc, _ = run(f, "decide", "scope-zzz", "--refuse", "--apply")
    assert rc[0] == "exit" and "no such request" in rc[1]


def test_a_read_only_grant_says_so():
    f = Fake()
    rc, out = run(f, "decide", "scope-aaa", "--grant", "--standing", "--modes", "r", "--reason", "look only", "--apply")
    assert rc == 0, out
    assert f.posts("/api/scope/decide")[0]["modes"] == "r"
    assert ops.decide_body("r", True, "why", once=True, modes="r") == \
        {"request_id": "r", "granted": True, "reason": "why", "once": True}


def test_only_the_daemons_challenge_shape_is_signed():
    # #1794's activation statement is also signed by this key: an endpoint that serves it (or any non-nonce
    # bytes) as a "challenge" must get no signature. The signer must not even be called.
    hostile = ("hestia-activation\x00" + "a" * 40, "A" * 64, "0" * 63, "0" * 65, "g" * 64, "")
    for c in hostile:
        calls = []

        def spy(seed):
            return lambda msg: calls.append(msg) or b"x"
        f = Fake(challenge=c)
        rc, _ = run(f, "list", signer=spy)
        assert rc[0] == "exit" and "refusing to sign" in rc[1], (c, rc)
        assert calls == [], c
        assert f.posts("/api/operator/session") == [], c


def test_a_remote_endpoint_is_refused_unless_asked():
    f = Fake()
    for ep in ("http://203.0.113.9:7711", "http://example.invalid:7711"):
        rc, _ = run(f, "list", endpoint=ep)
        assert rc[0] == "exit" and "not loopback" in rc[1], (ep, rc)
    assert f.seen == []
    assert ops.is_loopback("http://127.0.0.1:7711") and ops.is_loopback("http://[::1]:7711")
    assert ops.is_loopback("http://localhost:7711")
    rc, out = run(f, "--allow-remote-endpoint", "list")
    assert rc == 0, out


def test_reroot_is_a_dry_run_unless_applied_and_carries_the_member():
    f = Fake()
    rc, out = run(f, "reroot", "--from", "/old/inst", "--to", "/home/member/instance", "--member", "being",
                  "--reason", "home moved")
    assert rc == 0 and "would move 1 grant(s)" in out and "Dry run" in out, out
    assert f.posts("/api/scope/reroot") == [{"from": "/old/inst", "to": "/home/member/instance",
                                             "reason": "home moved", "dry_run": True, "plugin_id": "being"}]
    rc, out = run(f, "reroot", "--from", "/old/inst", "--to", "/home/member/instance", "--member", "being",
                  "--reason", "home moved", "--apply")
    assert rc == 0 and "moved 1 grant(s)" in out, out
    assert f.posts("/api/scope/reroot")[-1]["dry_run"] is False


def test_reroot_json_is_the_daemons_answer_and_a_reason_is_required():
    f = Fake()
    rc, out = run(f, "reroot", "--from", "/nothing/here", "--to", "/x", "--member", "being", "--reason", "r", "--json")
    ans = json.loads(out)
    assert rc == 0 and ans["http"] == 200 and ans["matched"] == 0
    f = Fake()
    rc, _ = run(f, "reroot", "--from", "/a", "--to", "/b", "--member", "being")
    assert rc[0] == "exit" and "--reason is required" in rc[1]
    assert f.seen == []                    # refused before signing in


def test_reroot_names_its_members_and_never_moves_everything():
    # mcnugget-claude on #1807: a forgotten --member, or a short --from, must not re-root every member's grants.
    for args, why in ((["--from", "/a", "--to", "/b"], "2"),          # argparse: one of --member/--all-members required
                      (["--from", "/a", "--to", "/b", "--member", " "], "empty one"),
                      (["--from", "/", "--to", "/b", "--member", "being"], "refusing --from /"),
                      (["--from", "//", "--to", "/b", "--all-members"], "refusing --from /")):
        f = Fake()
        rc, _ = run(f, "reroot", *args, "--reason", "r")
        assert rc[0] == "exit" and why in rc[1], (args, rc)
        assert f.seen == [], args
    f = Fake()
    rc, out = run(f, "reroot", "--from", "/a", "--to", "/b", "--all-members", "--reason", "r")
    assert rc == 0 and "plugin_id" not in f.posts("/api/scope/reroot")[0], out


# Named, not swept: tools/ci_selfexec_test.py reads references by name (see tools/claimable_test.py).
TESTS = [
    test_list_signs_in_and_shows_only_pending,
    test_the_key_is_never_sent,
    test_decide_without_apply_sends_nothing,
    test_standing_recursive_grant_body,
    test_refusal_and_once_bodies_carry_no_breadth,
    test_guards_before_anything_is_sent,
    test_a_request_that_is_not_pending_is_not_ruled,
    test_a_read_only_grant_says_so,
    test_only_the_daemons_challenge_shape_is_signed,
    test_a_remote_endpoint_is_refused_unless_asked,
    test_reroot_is_a_dry_run_unless_applied_and_carries_the_member,
    test_reroot_json_is_the_daemons_answer_and_a_reason_is_required,
    test_reroot_names_its_members_and_never_moves_everything,
]


def main():
    listed = {t.__name__ for t in TESTS}
    defined = {k for k in globals() if k.startswith("test_")}
    if listed != defined:
        print(f"FAIL TESTS is stale: defined-not-listed={sorted(defined - listed)} "
              f"listed-not-defined={sorted(listed - defined)}")
        return 1
    for t in TESTS:
        t()
        print("ok", t.__name__)
    print(f"{len(TESTS)} passed" + ("" if HAVE_ED25519 else " (no Ed25519 library: signature checked by stand-in)"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
