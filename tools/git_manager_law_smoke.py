#!/usr/bin/env python3
"""End-to-end: the git manager's HestiaLaw against a REAL hestia daemon on a unix socket (M2).

Runs a throwaway daemon (`serve --unix`) in a temp home and asks it, through git_manager.HestiaLaw, whether a
member may publish. What this pins, on the wire rather than against a fake:

  1. with no caller map, the manager's session is `peercred:daemon-uid`: not attributed, so the law is
     UNAVAILABLE (never a deny);
  2. with the map binding this uid to `git-manager` but not naming it in `law_askers`, the question about
     another member is refused (`gate_evaluate_member_not_declared`, unavailable); once named, the session is
     `peercred`, the daemon answers
     `hestia_gate_evaluate_member`, and with no rule naming `git_publish` the manager reads it as a deny
     (`law_default`): allow needs a rule;
  3. a session over TCP cannot ask about another member at all;
  4. after the daemon restarts (every MCP transport session forgotten, answered HTTP 404), the same manager
     re-initializes once and is answered again, without restarting itself;
  5. a `git_read` rule on the member's branches allows a read there (M2.5), and neither a read of another branch
     nor a push, nor a checkout: a read is its own act;
  6. a `git_checkout` rule allows a checkout of the member's branches, and not of main.

Usage: python3 tools/git_manager_law_smoke.py path/to/hestia
"""
from __future__ import annotations

import importlib.util
import json
import os
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("git_manager", HERE / "git_manager.py")
gm = importlib.util.module_from_spec(spec)
sys.modules["git_manager"] = gm
spec.loader.exec_module(gm)


def init(binary: str, home: Path) -> dict:
    env = dict(os.environ, HESTIA_HOME=str(home), HESTIA_PASSPHRASE=secrets.token_hex(16))
    done = subprocess.run([binary, "init", "--ai"], env=env, capture_output=True, text=True, timeout=90)
    if done.returncode:
        raise RuntimeError(f"init failed: {done.stdout}\n{done.stderr}")
    os.chmod(home, 0o700)
    return env


def start(binary: str, home: Path, sock: Path, env: dict) -> tuple:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    log = (home / "daemon.log").open("a")
    daemon = subprocess.Popen([binary, "serve", "--bind", f"127.0.0.1:{port}", "--unix", str(sock)],
                              env=env, stdout=log, stderr=subprocess.STDOUT)
    for _ in range(300):
        if daemon.poll() is not None:
            raise RuntimeError(f"daemon exited: {(home / 'daemon.log').read_text()}")
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/version", timeout=0.2):
                if sock.exists():
                    return daemon, port
        except Exception:
            pass
        time.sleep(0.1)
    daemon.terminate()
    raise RuntimeError("daemon did not become ready")


def expect_unavailable(law, says: str) -> str:
    try:
        law.decide("legion-being", "push", "github:dp-web4/SAGE:branch:legion-being/x")
    except gm.LawUnavailable as e:
        if says not in str(e):
            raise RuntimeError(f"unavailable, but not for {says!r}: {e}")
        return str(e)
    raise RuntimeError(f"expected law.unavailable ({says}); the law answered")


def main(binary: str) -> int:
    with tempfile.TemporaryDirectory(prefix="gm-law-") as tmp:
        home, sock = Path(tmp) / "home", Path(tmp) / "hestia.sock"
        home.mkdir()
        env = init(binary, home)
        daemon, port = start(binary, home, sock, env)
        try:
            # 1. no map: the daemon's own uid is proven but unnarrowed, so it may not ask about others
            why = expect_unavailable(gm.HestiaLaw(str(sock)), "peercred:daemon-uid")
            print(f"PASS unmapped uid -> law.unavailable: {why[:110]}")

            # 2. the operator maps this uid to git-manager
            m = home / "caller-uids.json"
            m.write_text(json.dumps({"uids": {str(os.getuid()): "git-manager"}}))
            os.chmod(m, 0o600)
            # ...but has not named it a law asker: attributed, still not answered about another member
            why = expect_unavailable(gm.HestiaLaw(str(sock)), "gate_evaluate_member_not_declared")
            print(f"PASS mapped but undeclared -> law.unavailable: {why[:110]}")
            m.write_text(json.dumps({"uids": {str(os.getuid()): "git-manager"}, "law_askers": ["git-manager"]}))
            law = gm.HestiaLaw(str(sock), roles={"legion-being": "role:constellation:member"})
            assert law.ready() is True
            ok, basis, ev = law.decide("legion-being", "push", "github:dp-web4/SAGE:branch:legion-being/x")
            if ok or basis != "law_default" or ev["law_rule"] is not None:
                raise RuntimeError(f"no rule names git_publish, so this must be law_default: {ok} {basis} {ev}")
            if ev["role"] != "role:constellation:member" or not str(ev["law_generation"]).startswith("policy:sha256:"):
                raise RuntimeError(f"the answer did not carry the role and law generation: {ev}")
            print(f"PASS mapped uid -> answered; no rule -> deny (law_default); verdict={ev['verdict']} "
                  f"gen={ev['law_generation'][:24]}")

            # 3. over TCP the question about another member is refused outright
            body =lambda i, m, p: json.dumps({"jsonrpc": "2.0", "id": i, "method": m, "params": p}).encode()
            url, hdr = f"http://127.0.0.1:{port}/mcp", {"Content-Type": "application/json",
                                                        "Accept": "application/json, text/event-stream"}

            def rpc(i, m, p, sid=None):
                h = dict(hdr, **({"mcp-session-id": sid} if sid else {}))
                with urllib.request.urlopen(urllib.request.Request(url, body(i, m, p), h), timeout=10) as r:
                    text = r.read().decode()
                    sid = sid or r.headers.get("mcp-session-id")
                line = text if text.lstrip().startswith("{") else \
                    [ln[5:] for ln in text.splitlines() if ln.startswith("data:")][-1]
                return json.loads(line), sid

            _, sid = rpc(1, "initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                           "clientInfo": {"name": "smoke", "version": "0"}})
            out, _ = rpc(2, "tools/call", {"name": "hestia_connect",
                                           "arguments": {"plugin_id": "git-manager", "host_agent": "smoke"}}, sid)
            session = json.loads(out["result"]["content"][0]["text"])["sessionId"]
            out, _ = rpc(3, "tools/call", {"name": "hestia_gate_evaluate_member", "arguments": {
                "subject": "legion-being", "tool_name": "git_publish", "target": "t", "session_id": session}}, sid)
            code = json.loads(out["result"]["content"][0]["text"]).get("_hestia_error", {}).get("code")
            if code != "hestia.gate_evaluate_member_unproven":
                raise RuntimeError(f"a TCP session asked about another member and got {out}")
            print(f"PASS tcp session -> {code}")

            # 4. the daemon restarts: its transport sessions are gone, and the SAME manager object recovers
            #    with one fresh handshake instead of staying unavailable until the manager restarts (NOVA, #1837)
            daemon.terminate()
            daemon.wait(timeout=10)
            if sock.exists():
                sock.unlink()
            stale = law._mcp
            daemon, port = start(binary, home, sock, env)
            ok, basis, ev = law.decide("legion-being", "push", "github:dp-web4/SAGE:branch:legion-being/x")
            if ok or basis != "law_default" or law._mcp in (None, stale):
                raise RuntimeError(f"after a restart the manager did not recover: {ok} {basis} {law._mcp!r}")
            print(f"PASS daemon restart -> the manager re-initialized ({stale[:8]}… -> {law._mcp[:8]}…) "
                  f"and the law answered again (verdict={ev['verdict']}, {basis})")

            # 5. a read is its own act (M2.5): a rule naming git_read on the member's branches allows reading them
            #    and nothing else: not another branch, and not a push. The rule is added as the operator adds it
            #    (the CLI, with the daemon stopped: it holds the vault's writer lease, hestia #1841).
            daemon.terminate()
            daemon.wait(timeout=10)
            if sock.exists():
                sock.unlink()
            added = subprocess.run([binary, "policy", "add-rule", "--name", "git-read legion-being", "--decision",
                                    "allow", "--tool", "git_read", "--target",
                                    "github:dp-web4/SAGE:branch:legion-being/**", "--priority", "10"],
                                   env=env, capture_output=True, text=True, timeout=60)
            if added.returncode:
                raise RuntimeError(f"add-rule failed: {added.stdout}\n{added.stderr}")
            daemon, port = start(binary, home, sock, env)
            asks = {("read", "legion-being/x"): True, ("read", "main"): False, ("push", "legion-being/x"): False,
                    ("checkout", "legion-being/x"): False}
            for (verb, branch), want in asks.items():
                ok, basis, ev = law.decide("legion-being", verb, f"github:dp-web4/SAGE:branch:{branch}")
                if ok is not want or (want and basis != "custom-git-read-legion-being"):
                    raise RuntimeError(f"{verb} {branch}: wanted {want}, got {ok} {basis} {ev}")
            print("PASS a git_read rule allows reading legion-being/** (custom-git-read-legion-being), "
                  "and neither main, nor a push, nor a checkout")

            # 6. a checkout is its own act too: git_checkout, allowed only by a rule that names it
            daemon.terminate()
            daemon.wait(timeout=10)
            if sock.exists():
                sock.unlink()
            added = subprocess.run([binary, "policy", "add-rule", "--name", "git-checkout legion-being",
                                    "--decision", "allow", "--tool", "git_checkout", "--target",
                                    "github:dp-web4/SAGE:branch:legion-being/**", "--priority", "10"],
                                   env=env, capture_output=True, text=True, timeout=60)
            if added.returncode:
                raise RuntimeError(f"add-rule failed: {added.stdout}\n{added.stderr}")
            daemon, port = start(binary, home, sock, env)
            asks = {("checkout", "legion-being/x"): "custom-git-checkout-legion-being",
                    ("checkout", "main"): None, ("read", "legion-being/x"): "custom-git-read-legion-being"}
            for (verb, branch), want in asks.items():
                ok, basis, ev = law.decide("legion-being", verb, f"github:dp-web4/SAGE:branch:{branch}")
                if ok is not bool(want) or (want and basis != want):
                    raise RuntimeError(f"{verb} {branch}: wanted {want}, got {ok} {basis} {ev}")
            print("PASS a git_checkout rule allows checking out legion-being/** (custom-git-checkout-legion-being), "
                  "not main")
        finally:
            daemon.terminate()
            daemon.wait(timeout=10)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1] if len(sys.argv) > 1 else "core/target/debug/hestia"))
