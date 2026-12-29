#!/usr/bin/env python3
"""egress-drain.sh says, in its own log, where it stands as the machine's forwarder (#1856).

Drives the REAL script, `--once`, against a stub daemon and a stub hub-notify:

  A  undesignated: the mail still goes, and the daemon's warning reaches the log
  B  refused: nothing is sent, and the log says so instead of reading as an empty queue
  C  designated: the mail goes and there is no warning
"""
import json
import os
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
DRAIN = os.path.join(os.path.dirname(HERE), "egress-drain.sh")
WARNING = 'No mesh forwarder is designated on this machine. Name it in "mesh_forwarders".'
ROW = {"id": 7, "dest_peer": "thor", "forward_on": "thor", "forward_on_is_lct": False,
       "kind": "coordination", "pointer_uri": "shared-context/x.md"}
CASE = {"mode": "", "marks": []}


class Stub(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])) or "{}")
        params = body.get("params", {})
        if body.get("method") != "tools/call":
            return self._send(b"{}", "application/json")
        if params["name"] == "hestia_connect":
            return self._tool(body["id"], {"sessionId": "s-1"})
        args = params["arguments"]
        if CASE["mode"] == "refused":
            return self._tool(body["id"], {"_hestia_error": {
                "code": "hestia.egress_not_forwarder", "message": 'not named in "mesh_forwarders"'}})
        if "mark_forwarded" in args:
            CASE["marks"].append(args["mark_forwarded"])
            return self._tool(body["id"], {"marked": args["mark_forwarded"]})
        out = {"pending": [ROW], "total": 1, "scope": "all"}
        if CASE["mode"] == "undesignated":
            out["forwarder_warning"] = WARNING
        self._tool(body["id"], out)

    def _tool(self, rid, payload):
        frame = {"jsonrpc": "2.0", "id": rid,
                 "result": {"content": [{"type": "text", "text": json.dumps(payload)}]}}
        self._send(f"data: {json.dumps(frame)}\n\n".encode(), "text/event-stream")

    def _send(self, raw, ctype):
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


def drain(mode, port):
    """One pass. Returns (log text, what hub-notify was called with, ids marked forwarded)."""
    CASE.update(mode=mode, marks=[])
    with tempfile.TemporaryDirectory() as tmp:
        sent, log = os.path.join(tmp, "sent"), os.path.join(tmp, "drain.log")
        notify = os.path.join(tmp, "hub-notify")
        with open(notify, "w") as f:
            f.write(f'#!/usr/bin/env bash\necho "$@" >> "{sent}"\n')
        os.chmod(notify, 0o755)
        env = {"PATH": os.environ["PATH"], "HOME": tmp, "HESTIA_HUB_NOTIFY": notify,
               "EGRESS_DRAIN_LOG": log, "HESTIA_ENDPOINT": f"http://127.0.0.1:{port}/mcp"}
        subprocess.run(["bash", DRAIN, "--once"], env=env, check=True, capture_output=True, timeout=60)
        said = open(log).read() if os.path.exists(log) else ""
        calls = open(sent).read().split("\n")[:-1] if os.path.exists(sent) else []
    return said, calls, list(CASE["marks"])


def main():
    server = HTTPServer(("127.0.0.1", 0), Stub)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    port = server.server_port
    failures = []

    def check(name, ok, detail):
        print(("PASS " if ok else "FAIL ") + name)
        if not ok:
            failures.append(name)
            print(f"     {detail}")

    said, calls, marks = drain("undesignated", port)
    check("A the mail still goes", len(calls) == 1 and marks == [7], (calls, marks))
    check("A the warning reaches the log", "UNDESIGNATED" in said and "mesh_forwarders" in said, said)

    said, calls, marks = drain("refused", port)
    check("B nothing is sent or marked", not calls and not marks, (calls, marks))
    check("B the refusal is not an empty queue",
          "UNREADABLE" in said and "egress_not_forwarder" in said and "NOT an empty queue" in said, said)

    said, calls, marks = drain("designated", port)
    check("C the mail goes", len(calls) == 1 and marks == [7], (calls, marks))
    check("C with no warning", "UNDESIGNATED" not in said and "FORWARDED" in said, said)

    server.shutdown()
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
