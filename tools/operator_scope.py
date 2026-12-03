#!/usr/bin/env python3
"""Rule scope requests as the OPERATOR from a terminal, with no browser.

The web dashboard is the operator's scope surface, and a browser is the one thing a small machine cannot
afford: on Sprout (Jetson, unified memory shared with the being's model) launching one made the machine
unusable, and `hestia dashboard` (the TUI) cannot sign in, so it shows "offline" (#1804). Peers can only
REFUSE a member-filed request (`hestia scope decide`), so a grant had no reachable surface at all.

This does exactly what the page does, on the same wire:
  1. POST /api/operator/challenge
  2. sign the challenge with the operator credential, $HESTIA_HOME/operator.key ({lct_id, secret_key_hex},
     Ed25519 seed). The key is read here and is never sent, printed or written anywhere.
  3. POST /api/operator/session  -> a bearer token
  4. GET /api/scope/requests, or POST /api/scope/decide with that token

Nothing here adds authority: it is the operator's own key on the operator's own session surface, and the
daemon applies every rule it applies to the page (allowed decisions, breadth, duration).

  python3 tools/operator_scope.py list                         pending requests (--all for every status)
  python3 tools/operator_scope.py decide <id> --grant --standing --recursive --reason "..."
                                                               shows the request; sends nothing
  python3 tools/operator_scope.py decide <id> ... --apply      sends the ruling
  python3 tools/operator_scope.py decide <id> --refuse [--reason "..."] --apply

Options: --endpoint (default http://127.0.0.1:7711), --home (default $HESTIA_HOME, else ~/.hestia).
"""
import argparse
import json
import os
import sys
import urllib.error
import urllib.request

DEFAULT_ENDPOINT = "http://127.0.0.1:7711"


def load_credential(home):
    """(lct_id, 32-byte seed) from <home>/operator.key."""
    with open(os.path.join(home, "operator.key")) as f:
        cred = json.load(f)
    seed = bytes.fromhex(str(cred["secret_key_hex"]).strip())
    if len(seed) != 32:
        raise ValueError("operator.key: secret_key_hex is not a 32-byte Ed25519 seed")
    return cred["lct_id"], seed


def ed25519_signer(seed):
    """A function bytes -> signature, from whichever Ed25519 library this machine has."""
    try:
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
        key = Ed25519PrivateKey.from_private_bytes(seed)
        return key.sign
    except ImportError:
        pass
    try:
        import nacl.signing
        key = nacl.signing.SigningKey(seed)
        return lambda msg: key.sign(msg).signature
    except ImportError:
        raise SystemExit("no Ed25519 library: needs python3-cryptography or python3-nacl")


class Session:
    def __init__(self, endpoint):
        self.endpoint = endpoint.rstrip("/")
        self.token = None

    def call(self, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.endpoint + path, data=data, method="POST" if data is not None else "GET")
        req.add_header("content-type", "application/json")
        if self.token:
            req.add_header("authorization", "Bearer " + self.token)
        try:
            with urllib.request.urlopen(req, timeout=30) as r:
                return r.status, json.loads(r.read() or b"{}")
        except urllib.error.HTTPError as e:
            raw = e.read() or b"{}"
            try:
                return e.code, json.loads(raw)
            except ValueError:
                return e.code, {"error": raw.decode("utf-8", "replace")[:300]}

    def sign_in(self, lct_id, sign):
        st, ch = self.call("/api/operator/challenge", {})
        if st != 200 or "challenge" not in ch:
            raise SystemExit(f"challenge refused: HTTP {st} {ch.get('error', ch)}")
        sig = sign(ch["challenge"].encode()).hex()
        st, s = self.call("/api/operator/session", {"lct_id": lct_id, "challenge": ch["challenge"], "signature": sig})
        if st != 200 or "token" not in s:
            raise SystemExit(f"operator sign-in refused: HTTP {st} {s.get('error', s)}")
        self.token = s["token"]


def decide_body(request_id, grant, reason, standing=False, once=False, recursive=False, grant_path=None):
    """The page's scopeDecideBody: a refusal carries no duration and no breadth."""
    body = {"request_id": request_id, "granted": bool(grant), "reason": reason or None}
    if not grant:
        return body
    if once:
        body["once"] = True
        return body
    body["standing"] = bool(standing)
    body["recursive"] = bool(recursive)
    if grant_path:
        body["grant_path"] = grant_path
    return body


def describe(r):
    who = r.get("plugin_id")
    line = f"{r.get('request_id')}  {r.get('status')}  {who}  {r.get('path')}"
    why = (r.get("reason") or "").strip().replace("\n", " ")
    allowed = r.get("allowed_decisions")
    return line + (f"\n    why: {why[:300]}" if why else "") + (f"\n    allowed: {allowed}" if allowed else "")


def main(argv=None, signer_factory=ed25519_signer, out=sys.stdout):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--endpoint", default=DEFAULT_ENDPOINT)
    ap.add_argument("--home", default=os.environ.get("HESTIA_HOME") or os.path.expanduser("~/.hestia"))
    sub = ap.add_subparsers(dest="cmd", required=True)
    ls = sub.add_parser("list")
    ls.add_argument("--all", action="store_true", help="every status, not only pending")
    d = sub.add_parser("decide")
    d.add_argument("request_id")
    g = d.add_mutually_exclusive_group(required=True)
    g.add_argument("--grant", action="store_true")
    g.add_argument("--refuse", action="store_true")
    dur = d.add_mutually_exclusive_group()
    dur.add_argument("--standing", action="store_true", help="durable until revoked (vault)")
    dur.add_argument("--once", action="store_true", help="this act once")
    d.add_argument("--recursive", action="store_true", help="everything below the granted path")
    d.add_argument("--grant-path", default=None, help="grant at a directory above the asked path")
    d.add_argument("--reason", default="")
    d.add_argument("--apply", action="store_true", help="send the ruling (without it nothing is sent)")
    a = ap.parse_args(argv)

    if a.cmd == "decide":
        if a.grant and not a.reason.strip():
            raise SystemExit("--reason is required to grant: it is recorded as the ruling's reason")
        if a.refuse and (a.standing or a.once or a.recursive or a.grant_path):
            raise SystemExit("a refusal carries no duration or breadth")
        if a.grant_path and not a.recursive:
            raise SystemExit("--grant-path needs --recursive (a grant above the asked path reaches it only recursively)")

    lct_id, seed = load_credential(a.home)
    s = Session(a.endpoint)
    s.sign_in(lct_id, signer_factory(seed))
    st, listing = s.call("/api/scope/requests")
    if st != 200:
        raise SystemExit(f"listing scope requests failed: HTTP {st} {listing.get('error', listing)}")
    reqs = listing.get("requests") or []

    if a.cmd == "list":
        shown = [r for r in reqs if a.all or r.get("status") == "pending"]
        for r in shown:
            print(describe(r), file=out)
        print(f"{len(shown)} request(s){'' if a.all else ' pending'}", file=out)
        return 0

    r = next((x for x in reqs if x.get("request_id") == a.request_id), None)
    if r is None:
        raise SystemExit(f"{a.request_id}: no such request (decided and reaped, expired, or mistyped)")
    print(describe(r), file=out)
    if r.get("status") != "pending":
        raise SystemExit(f"{a.request_id} is {r.get('status')}, not pending: nothing to rule")
    body = decide_body(a.request_id, a.grant, a.reason.strip(), a.standing, a.once, a.recursive, a.grant_path)
    if not a.apply:
        print("dry run, nothing sent. Would POST /api/scope/decide " + json.dumps(body), file=out)
        return 0
    st, res = s.call("/api/scope/decide", body)
    print(f"decide: HTTP {st} {json.dumps(res)[:800]}", file=out)
    return 0 if st == 200 else 1


if __name__ == "__main__":
    sys.exit(main())
