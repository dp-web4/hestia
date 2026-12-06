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

The key signs ONE thing: a challenge in the daemon's issued shape (32 random bytes, lowercase hex, 64
characters; operator_auth.rs `issue`). Anything else the endpoint offers is refused before the signer is
called, because the same key's signature authorises other operator acts (#1794's activation statement):
a mis-pointed endpoint must not obtain the key's signature over bytes of its choosing. The endpoint must
also be loopback unless --allow-remote-endpoint is given.

A durable grant states its modes (--modes, letters of r w e d). The daemon reads an omitted `modes` as all
four, and so does the page; this tool makes the ruling say which, so a grant is never wider than stated.

  python3 tools/operator_scope.py list                         pending requests (--all for every status)
  python3 tools/operator_scope.py decide <id> --grant --standing --recursive --modes rwed --reason "..."
                                                               shows the request; sends nothing
  python3 tools/operator_scope.py decide <id> ... --apply      sends the ruling
  python3 tools/operator_scope.py decide <id> --refuse [--reason "..."] --apply
  python3 tools/operator_scope.py reroot --from <old root> --to <new root> --member <id> --reason "..."
                                                               the daemon's plan (dry_run); changes nothing
  python3 tools/operator_scope.py reroot ... --apply           moves every matching standing grant, one act

`reroot` is POST /api/scope/reroot: every standing grant at or under --from moves to --to in ONE witnessed act
(intent, commit, terminal). It names one member (--member) or says --all-members, never neither, and never
re-roots from / (every grant of every member). It is how a being's grants follow its home when the
home moves (SAGE #834/#924: an OS-account cutover moved sprout-being's instance and its grants still named the
old place, so the gate refused it its own files). --json prints the daemon's answer alone, for a caller to read.

Options: --endpoint (default http://127.0.0.1:7711), --home (default $HESTIA_HOME, else ~/.hestia).
"""
import argparse
import ipaddress
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

DEFAULT_ENDPOINT = "http://127.0.0.1:7711"
CHALLENGE_SHAPE = re.compile(r"[0-9a-f]{64}")   # operator_auth.rs: hex::encode of 32 random bytes
MODES_SHAPE = re.compile(r"(?!.*(.).*\1)[rwed]{1,4}")   # each of r w e d at most once


def is_loopback(endpoint):
    host = urllib.parse.urlsplit(endpoint).hostname or ""
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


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
        c = ch["challenge"]
        if not (isinstance(c, str) and CHALLENGE_SHAPE.fullmatch(c)):
            raise SystemExit("refusing to sign: the endpoint's challenge is not the daemon's 64-hex nonce, so it "
                             "is not hestia's operator challenge (wrong --endpoint?). Nothing was signed.")
        sig = sign(c.encode()).hex()
        st, s = self.call("/api/operator/session", {"lct_id": lct_id, "challenge": ch["challenge"], "signature": sig})
        if st != 200 or "token" not in s:
            raise SystemExit(f"operator sign-in refused: HTTP {st} {s.get('error', s)}")
        self.token = s["token"]


def decide_body(request_id, grant, reason, standing=False, once=False, recursive=False, grant_path=None,
                modes=None):
    """The page's scopeDecideBody, plus explicit `modes` on a durable grant: a refusal carries no duration and
    no breadth, and a once-grant no breadth and no modes (the daemon refuses modes on `once`)."""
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
    if modes:
        body["modes"] = modes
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
    ap.add_argument("--allow-remote-endpoint", action="store_true",
                    help="permit a non-loopback --endpoint (the operator key signs its challenge)")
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
    d.add_argument("--modes", default=None,
                   help="what the grant allows, letters of r w e d (read, write, execute, delete); "
                        "required for a grant that is not --once")
    d.add_argument("--reason", default="")
    d.add_argument("--apply", action="store_true", help="send the ruling (without it nothing is sent)")
    rr = sub.add_parser("reroot")
    rr.add_argument("--from", dest="from_root", required=True, help="the root the grants name today")
    rr.add_argument("--to", dest="to_root", required=True, help="the root they should name")
    who = rr.add_mutually_exclusive_group(required=True)
    who.add_argument("--member", default="", help="only this member's grants")
    who.add_argument("--all-members", action="store_true",
                     help="every member's grants at or under --from (said out loud: a forgotten --member must not mean this)")
    rr.add_argument("--reason", default="")
    rr.add_argument("--allow-missing-target", action="store_true",
                    help="re-root onto a directory that does not exist yet (the daemon refuses that otherwise)")
    rr.add_argument("--apply", action="store_true", help="move the grants (without it, the daemon's dry run)")
    rr.add_argument("--json", action="store_true", help="print only the daemon's JSON answer")
    a = ap.parse_args(argv)
    if a.cmd == "reroot" and not a.reason.strip():
        raise SystemExit("--reason is required: a re-root rewrites every matching grant at once, and its reason "
                         "is the record of why")
    if a.cmd == "reroot" and a.from_root.strip().rstrip("/") == "":
        raise SystemExit("refusing --from /: every grant is under it, so this would move all of them")
    if a.cmd == "reroot" and a.member is not None and not a.all_members and not a.member.strip():
        raise SystemExit("--member names a member: an empty one would re-root every member's grants")

    if a.cmd == "decide":
        if a.grant and not a.reason.strip():
            raise SystemExit("--reason is required to grant: it is recorded as the ruling's reason")
        if a.refuse and (a.standing or a.once or a.recursive or a.grant_path):
            raise SystemExit("a refusal carries no duration or breadth")
        if a.grant_path and not a.recursive:
            raise SystemExit("--grant-path needs --recursive (a grant above the asked path reaches it only recursively)")
        if a.refuse and a.modes:
            raise SystemExit("a refusal carries no duration or breadth")
        if a.grant and a.once and a.modes:
            raise SystemExit("--once takes no --modes: a once-grant is the asked act, which the daemon fixes")
        if a.grant and not a.once and not a.modes:
            raise SystemExit("--modes is required for a grant (r, w, e, d; e.g. r or rwed): the daemon reads an "
                             "omitted modes as all four, so this tool makes the ruling say which")
        if a.modes and not MODES_SHAPE.fullmatch(a.modes):
            raise SystemExit("--modes takes each of r, w, e, d at most once (e.g. r, rw, rwed)")
    if not a.allow_remote_endpoint and not is_loopback(a.endpoint):
        raise SystemExit(f"{a.endpoint} is not loopback: the operator key would sign its challenge. "
                         "Pass --allow-remote-endpoint if you mean it.")

    lct_id, seed = load_credential(a.home)
    s = Session(a.endpoint)
    s.sign_in(lct_id, signer_factory(seed))

    if a.cmd == "reroot":
        body = {"from": a.from_root, "to": a.to_root, "reason": a.reason.strip(), "dry_run": not a.apply}
        if a.member:
            body["plugin_id"] = a.member
        if a.allow_missing_target:
            body["allow_missing_target"] = True
        st, res = s.call("/api/scope/reroot", body)
        if a.json:
            print(json.dumps({"http": st, **(res if isinstance(res, dict) else {"body": res})}), file=out)
        else:
            what = "would move" if not a.apply else "moved"
            for m in (res.get("moved") or []) if isinstance(res, dict) else []:
                print(f"  {m.get('plugin_id')}  {m.get('from')} -> {m.get('to')}", file=out)
            print(f"reroot: HTTP {st}, {what} {res.get('matched', 0) if isinstance(res, dict) else 0} grant(s)"
                  + (f" ({res.get('note') or res.get('error')})" if isinstance(res, dict) and (res.get('note') or res.get('error')) else "")
                  + ("" if a.apply else ". Dry run: nothing changed."), file=out)
        return 0 if st == 200 else 1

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
    body = decide_body(a.request_id, a.grant, a.reason.strip(), a.standing, a.once, a.recursive, a.grant_path,
                       a.modes)
    if not a.apply:
        print("dry run, nothing sent. Would POST /api/scope/decide " + json.dumps(body), file=out)
        return 0
    st, res = s.call("/api/scope/decide", body)
    print(f"decide: HTTP {st} {json.dumps(res)[:800]}", file=out)
    return 0 if st == 200 else 1


if __name__ == "__main__":
    sys.exit(main())
