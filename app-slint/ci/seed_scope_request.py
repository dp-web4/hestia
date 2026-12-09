#!/usr/bin/env python3
"""Give an ISOLATED daemon one pending scope request, so the app's live test has a real
decision to make.

Used by .github/workflows/app-slint.yml only. It connects as a registered member
(claude-code) through MCP, the way a member's gate does, and asks for read access to one
path outside its scope. The request then waits for the operator, which is what the live test
(app-slint/tests/live.rs) plays: it finds the request on the ledger screen and approves it
through the action the daemon describes.

Refuses port 7711 (the live daemon): this writes a member session and chain entries.

Run: python3 app-slint/ci/seed_scope_request.py --endpoint http://127.0.0.1:7796/mcp --path /tmp/x/ask.txt
"""
import argparse
import importlib.util
import pathlib
import sys
import time
import urllib.parse

REPO = pathlib.Path(__file__).resolve().parents[2]
# The MCP client the app-daemon contract job already uses: one copy, not two.
_spec = importlib.util.spec_from_file_location("app_contract_seed", REPO / "tools" / "app_contract_seed.py")
seed = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(seed)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--endpoint", required=True)
    ap.add_argument("--path", required=True)
    ap.add_argument("--member", default="claude-code")
    a = ap.parse_args(argv)
    if urllib.parse.urlparse(a.endpoint).port == 7711:
        print("refusing :7711 -- that is the live daemon; seed an isolated one", file=sys.stderr)
        return 2

    c = seed.Mcp(a.endpoint)
    c.n += 1
    c.post({"jsonrpc": "2.0", "id": c.n, "method": "initialize", "params": {
        "protocolVersion": "2024-11-05", "capabilities": {},
        "clientInfo": {"name": "app-slint-seed", "version": "1"}}})
    c.post({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}, notify=True)
    conn = c.tool("hestia_connect", {
        "plugin_id": a.member, "host_agent": "app-slint-seed", "requested_role": "citizen",
        "protocol_version": seed.PROTOCOL_VERSION, "instance_name": "app-slint-live",
        "host_session_id": f"app-slint-live-{int(time.time())}"})
    sid = conn.get("sessionId")
    if not sid:
        print(f"connect gave no sessionId: {str(conn)[:300]}", file=sys.stderr)
        return 1
    asked = c.tool("hestia_request_scope", {
        "session_id": sid, "plugin_id": a.member, "path": a.path,
        "reason": "Live test of the app: I need to read this one file to finish the task I was given."})
    print(f"asked for {a.path} as {a.member}: {str(asked)[:600]}")
    # Whether the request is really waiting is checked where it matters, on the ledger
    # screen, by the live test. Here only the daemon's plain "no" stops the job early, with
    # its own words on screen.
    if asked.get("status") == "not_filed" or asked.get("isError") or "error" in asked:
        print("the daemon did not open a scope request", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
