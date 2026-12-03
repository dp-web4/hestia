#!/usr/bin/env python3
"""The shared gate and the shared witness reach the daemon through HESTIA_SOCKET when it is named (#1751).

The daemon's unix listener landed with the kernel naming the caller's uid, but neither shared client
learned the transport. The first being cut over to its own account (Thor, 2026-12-03) therefore had
no path from its gate to the daemon: every act came back `gate.degraded`.

The contract pinned here, against real stub daemons (one on TCP, one on a unix socket), through each
module's own `_McpHttp`:
  A  with no socket named, both clients use the configured TCP endpoint, as before (control);
  B  with a socket named, both clients' requests arrive on the socket, carry the endpoint's path,
     and nothing reaches the TCP endpoint;
  C  NO FALLBACK: a named socket that cannot be reached raises, and nothing reaches TCP;
  D  an `http_proxy` in the environment does not capture or rewrite a socket request;
  E  neither module calls `urllib.request.urlopen` outside the one transport function.

Negative control: arms B, C, D and E are red on the head before this change (e5d8ebf2).

Run:  python3 plugins/_shared/daemon_socket_transport_test.py
"""
from __future__ import annotations

import json
import os
import socketserver
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import hestia_gate_mechanism as gate  # noqa: E402
import hestia_witness_core as core  # noqa: E402

FAILURES: list[str] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    print(("  ok    " if ok else "  FAIL  ") + name + ("" if ok else "   " + detail))
    if not ok:
        FAILURES.append(name)


def make_handler(where: str, seen: list):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_POST(self):  # noqa: N802
            n = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(n) or b"{}")
            seen.append({"request_line": self.requestline, "path": self.path, "method": body.get("method")})
            out = json.dumps({"jsonrpc": "2.0", "id": body.get("id"), "result": {"where": where}}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(out)))
            self.send_header("mcp-session-id", "sess-" + where)
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(out)

        def address_string(self):  # a unix peer has no (host, port)
            return where

        def log_message(self, *a):
            pass
    return Handler


class UnixHTTPServer(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True


def clients(endpoint: str):
    """Each module's own client, built the way the module builds it."""
    return (("gate", gate._McpHttp(endpoint, time.monotonic() + 5.0)),
            ("witness", core._McpHttp(endpoint)))


def where_of(reply) -> str:
    return str(((reply or {}).get("result") or {}).get("where"))


def main() -> int:
    saved = {k: os.environ.get(k) for k in ("HESTIA_SOCKET", "http_proxy", "HTTP_PROXY", "no_proxy", "NO_PROXY")}
    for k in saved:
        os.environ.pop(k, None)
    tmp = tempfile.mkdtemp(prefix="hsock-")
    sock_path = os.path.join(tmp, "d.sock")
    tcp_seen: list = []
    unix_seen: list = []
    tcp = ThreadingHTTPServer(("127.0.0.1", 0), make_handler("tcp", tcp_seen))
    unix = UnixHTTPServer(sock_path, make_handler("unix", unix_seen))
    for s in (tcp, unix):
        threading.Thread(target=s.serve_forever, daemon=True).start()
    endpoint = f"http://127.0.0.1:{tcp.server_address[1]}/mcp"
    try:
        print("A  no socket named: the configured TCP endpoint, as before")
        for name, c in clients(endpoint):
            check(f"A {name} reaches the TCP daemon", where_of(c.initialize()) == "tcp")
            check(f"A {name} keeps the session id it was given", c.session_id == "sess-tcp", str(c.session_id))
        check("A nothing arrived on the socket", unix_seen == [], json.dumps(unix_seen))

        print("B  socket named: requests arrive on the socket")
        os.environ["HESTIA_SOCKET"] = sock_path
        tcp_seen.clear()
        for name, c in clients(endpoint):
            unix_seen.clear()
            try:
                reply = c.initialize()
                c.initialized()
                call = c.call_tool("hestia_ping", {})
            except Exception as e:  # red on the old head: reported, not a crash
                reply, call = {"error": repr(e)}, {}
            check(f"B {name} initialize answered by the socket daemon", where_of(reply) == "unix", json.dumps(reply))
            check(f"B {name} tool call answered by the socket daemon", where_of(call) == "unix", json.dumps(call))
            check(f"B {name} session id is the socket daemon's", c.session_id == "sess-unix", str(c.session_id))
            check(f"B {name} all three requests arrived, on the endpoint's path",
                  [r["path"] for r in unix_seen] == ["/mcp"] * 3, json.dumps(unix_seen))
        check("B nothing reached the TCP endpoint", tcp_seen == [], json.dumps(tcp_seen))

        print("C  no fallback: an unreachable socket raises, TCP is not tried")
        os.environ["HESTIA_SOCKET"] = os.path.join(tmp, "absent.sock")
        tcp_seen.clear()
        for name, c in clients(endpoint):
            raised = None
            try:
                c.initialize()
            except Exception as e:
                raised = e
            check(f"C {name} raises", raised is not None, "returned a reply")
        check("C nothing reached the TCP endpoint", tcp_seen == [], json.dumps(tcp_seen))

        print("D  a proxy in the environment does not capture a socket request")
        os.environ["HESTIA_SOCKET"] = sock_path
        os.environ["http_proxy"] = f"http://127.0.0.1:{tcp.server_address[1]}"
        os.environ["HTTP_PROXY"] = os.environ["http_proxy"]
        tcp_seen.clear()
        # A host the no-proxy defaults do not exempt, so an honoured proxy WOULD capture it.
        for name, c in clients("http://daemon.invalid:7711/mcp"):
            unix_seen.clear()
            try:
                reply = c.initialize()
            except Exception as e:
                reply = {"error": repr(e)}
            check(f"D {name} answered by the socket daemon", where_of(reply) == "unix", json.dumps(reply))
            check(f"D {name} request line is origin form, not proxy form",
                  [r["request_line"] for r in unix_seen] == ["POST /mcp HTTP/1.1"], json.dumps(unix_seen))
        check("D nothing reached the proxy", tcp_seen == [], json.dumps(tcp_seen))

        print("E  one transport function")
        needle = "urllib.request." + "urlopen("
        gate_src = (HERE / "hestia_gate_mechanism.py").read_text()
        core_src = (HERE / "hestia_witness_core.py").read_text()
        check("E the gate mechanism never opens a URL itself", gate_src.count(needle) == 0,
              str(gate_src.count(needle)))
        check("E the witness core opens a URL in exactly one place", core_src.count(needle) == 1,
              str(core_src.count(needle)))
        check("E that place is daemon_urlopen",
              needle in core_src.split("def daemon_urlopen(", 1)[-1].split("\ndef ", 1)[0])
    finally:
        tcp.shutdown()
        unix.shutdown()
        for k, v in saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v

    print()
    if FAILURES:
        print(f"{len(FAILURES)} FAILURE(S): {FAILURES}")
        return 1
    print("ALL CHECKS PASSED")
    return 0


if __name__ == "__main__":
    sys.exit(main())
