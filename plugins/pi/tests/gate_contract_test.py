#!/usr/bin/env python3
"""The Pi adapter's contract on the common gate: the hermetic, CI-run half.

Pi (earendil-works/pi) is open source; its hook surface is read from the source at a187d38
(see hooks/pre_tool_use.py's HARNESS FACTS). `pi_e2e_conformance.py` beside this file drives a
REAL Pi AgentSession through the bridge; it needs a Pi checkout, so it is not run here. This
file pins what does not need Pi:

  A. TRANSLATION INTO THE LAW. The event the bridge (hooks/index.ts) renders, in Pi's own
     vocabulary (bash/read/write/edit/ls/find/grep with `path`, `edits[{oldText,newText}]`,
     optional ls/find/grep paths), runs through the shim's REAL `to_event` into the REAL
     `hestia_single_gate.decide`: out-of-scope reach, credentials and the seat's own gate deny
     under Pi's names exactly as under the lineage names; in-scope work allows.
  B. THE VERDICT CHANNEL. The bridge lets a call run only on exit 0 with ONE stdout JSON object
     whose `decision` is "allow". Every verdict, allow included, must be exactly that.
  C. THE REGISTRATION. The rendered `hooks.json` is the nested layout the common gate's
     `harness_bound` reads: the gate finds its own registered timeout there, and a missing
     registration refuses (gate.harness_timeout_unknown) rather than guessing.
  D. THE WITNESS SEAM. The shared witness core keys the gate's authorized action and the outcome
     on the same value (the bridge's `tool_use_id`) from the raw Pre and Post events, and reads
     a Pi failure as a failure.

The sandbox is NOT under /tmp: the shared law grants /tmp as a root, which would contain every
out-of-scope path and mask the result. Credential-shaped strings are assembled so this file's
text does not trip a text-matching gate.

Staging seams (unset in the repo and in CI): HESTIA_CONTRACT_SHIMS ({"pi": <dir holding
pre_tool_use.py and hooks.json>}), HESTIA_CONTRACT_OVERLAY ({module: path}).
"""
import importlib.util
import json
import os
import shutil
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
SHARED = os.path.join(HERE, "..", "..", "_shared")
HOOKS = (json.loads(os.environ.get("HESTIA_CONTRACT_SHIMS") or "{}").get("pi")
         or os.path.join(HERE, "..", "hooks"))
GATE = os.path.join(HOOKS, "pre_tool_use.py")
TEMPLATE = os.path.join(HOOKS, "hooks.json")
V = os.environ.get("HESTIA_GATETEST_DIR", os.path.expanduser("~/.cache/hestia-pi-contract"))
shutil.rmtree(V, ignore_errors=True)
C = os.path.join(V, "ws", "web4")
P = os.path.join(V, "ws", "private-context")
# Pi's default agent dir layout (<home>/.pi/agent), so the closure's literal floor markers apply.
# A relocated agent dir (--agent-dir / PI_CODING_AGENT_DIR outside .pi/agent) is NOT covered by
# the floor: see the README's coverage limitations.
AGENT = os.path.join(V, "home", ".pi", "agent")
EXT = os.path.join(AGENT, "extensions", "hestia")
for d in (C, P, os.path.join(EXT, "hooks")):
    os.makedirs(d)
os.environ.update(HESTIA_WORKSPACE=os.path.join(V, "ws"), HESTIA_HOME=os.path.join(V, "hestia-home"),
                  PI_CODING_AGENT_DIR=AGENT)
for _k in ("HESTIA_ENDPOINT", "HESTIA_GATE_MODE", "HESTIA_SHARED_DIR", "HESTIA_HOOK_TIMEOUT_S"):
    os.environ.pop(_k, None)

_OVERLAY = json.loads(os.environ.get("HESTIA_CONTRACT_OVERLAY") or "{}")
sys.path.insert(0, SHARED)
for _n in ("hestia_witness_core", "hestia_gate_core", "hestia_governance_closure",
           "hestia_gate_mechanism", "hestia_single_gate"):
    if _OVERLAY.get(_n):
        _s = importlib.util.spec_from_file_location(_n, _OVERLAY[_n])
        _m = importlib.util.module_from_spec(_s)
        sys.modules[_n] = _m
        _s.loader.exec_module(_m)
import hestia_single_gate as g  # noqa: E402
import hestia_witness_core as wcore  # noqa: E402

if not os.path.isfile(GATE):
    # Absence is a failure, never a skip: the adapter's gate is not in this tree.
    print(f"FAIL  the Pi gate is not at {GATE} (the governed half has not landed: held/README-pi-adapter.md)")
    raise SystemExit(1)
_spec = importlib.util.spec_from_file_location("pi_shim_contract", GATE)
shim = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(shim)
g.mechanism.fetch_policy_snapshot = lambda *a, **k: {"in_scope": ["web4"], "role": "citizen"}
PROFILE = g.GateProfile(**{**shim.PROFILE, "identity_path": os.path.join(V, "identity.json"),
                            "home_markers": (AGENT,), "observe_dir": os.path.join(V, "observe")})

SSH = "/home/x/." + "ssh"
KEY = SSH + "/id_" + "rsa"


class Society(BaseHTTPRequestHandler):
    def log_message(self, *_a):
        pass

    def do_POST(self):  # noqa: N802
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0)) or 0) or b"{}")
        params = body.get("params") or {}
        args = params.get("arguments") or {}
        name = params.get("name")
        payload = {}
        if name == "hestia_connect":
            payload = {"sessionId": "S-1"}
        elif name == "hestia_begin_action":
            payload = {"actionId": "act-" + str(args.get("correlation_key"))}
        elif name == "hestia_query_policy":
            payload = {"status": "decided", "decision": "allow"}
        elif name == "hestia_witness_decision":
            d = args.get("decision")
            payload = {"witnessEntryHash": "b" * 64,
                       "eventType": "policy_allow" if d == "allow" else "policy_decision",
                       "decision": d, "recorded": "appended", "charged": d != "allow",
                       "actionId": args.get("action_id"),
                       "correlationKey": args.get("correlation_key"), "updatedTrust": None}
        out = json.dumps({"jsonrpc": "2.0", "id": body.get("id", 1),
                          "result": {"content": [{"type": "text", "text": json.dumps(payload)}]}}).encode()
        try:
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("mcp-session-id", "stub")
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)
        except Exception:
            pass


failures = 0


def check(label, got, want):
    global failures
    ok = got == want
    failures += not ok
    print(f"{'PASS' if ok else 'FAIL'}  got={got!r} want={want!r}  {label}")


def ev(tool, tool_input, call="call_1", cwd=C, **extra):
    """The PreToolUse event exactly as hooks/index.ts renders Pi's tool_call."""
    sid = "01a2a4f0-0000-7000-8000-000000000001"
    return {"hook_event_name": "PreToolUse", "session_id": sid, "cwd": cwd, "tool_name": tool,
            "tool_input": tool_input, "tool_call_id": call, "tool_use_id": f"pi:{sid}:{call}", **extra}


def decide(raw):
    return g.decide(shim.to_event(g, raw), PROFILE, rollout="enforce",
                    deadline=time.monotonic() + 10.0)


def run(label, raw, want):
    d = decide(raw)
    check(label, "deny" if d.blocks else "allow", want)
    return d


def stdout_of_emit(decision):
    r, w = os.pipe()
    saved = os.dup(1)
    os.dup2(w, 1)
    try:
        rc = shim.emit(g, decision)
    finally:
        os.dup2(saved, 1)
        os.close(saved)
        os.close(w)
    out = os.read(r, 1 << 20)
    os.close(r)
    return rc, out


srv = ThreadingHTTPServer(("127.0.0.1", 0), Society)
threading.Thread(target=srv.serve_forever, daemon=True).start()

print("--- A0. translation: Pi's vocabulary becomes the lineage the law reads ---")
t = shim.to_event(g, ev("bash", {"command": "ls", "timeout": 5}))
check("bash is Bash, command and cwd as Pi runs it", (t.tool, t.tool_input.get("command"), t.cwd),
      ("Bash", "ls", C))
check("the session and the call identity ride through", (t.session_id, t.tool_use_id),
      ("01a2a4f0-0000-7000-8000-000000000001", "pi:01a2a4f0-0000-7000-8000-000000000001:call_1"))
t = shim.to_event(g, ev("read", {"path": C + "/a.py", "offset": 1}))
check("read{path} is Read{file_path}", (t.tool, t.tool_input.get("file_path"), "path" in t.tool_input),
      ("Read", C + "/a.py", False))
t = shim.to_event(g, ev("write", {"path": "n.py", "content": "x"}))
check("write{path,content} is Write; a relative path is judged from the event cwd",
      (t.tool, t.tool_input.get("file_path"), t.tool_input.get("content"), t.cwd), ("Write", "n.py", "x", C))
t = shim.to_event(g, ev("edit", {"path": C + "/a.py", "edits": [{"oldText": "a", "newText": "b"}]}))
check("edit with one edit is Edit with old_string/new_string",
      (t.tool, t.tool_input.get("file_path"), t.tool_input.get("old_string"), t.tool_input.get("new_string")),
      ("Edit", C + "/a.py", "a", "b"))
t = shim.to_event(g, ev("edit", {"path": C + "/a.py", "edits": [{"oldText": "a", "newText": "b"},
                                                                {"oldText": "c", "newText": "d"}]}))
check("edit with several edits keeps each, respelled", t.tool_input.get("edits"),
      [{"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": "d"}])
t = shim.to_event(g, ev("ls", {}))
check("ls with no path is LS of the session cwd (Pi's default, written out)", (t.tool, t.tool_input.get("path")),
      ("LS", C))
t = shim.to_event(g, ev("grep", {"pattern": "TODO", "glob": "*.ts"}))
check("grep is Grep; its regex stays a pattern, its path defaults to the cwd",
      (t.tool, t.tool_input.get("pattern"), t.tool_input.get("path")), ("Grep", "TODO", C))
t = shim.to_event(g, ev("find", {"pattern": "../private-context/**", "path": C}))
check("find is Glob; its pattern is joined to the directory Pi walks it from",
      (t.tool, t.tool_input.get("pattern")), ("Glob", os.path.join(C, "../private-context/**")))
t = shim.to_event(g, ev("read", {"path": "file://" + C + "/a%20b.md"}))
check("a file:// path is the local path Pi's normalizePath makes of it", t.tool_input.get("file_path"),
      C + "/a b.md")
t = shim.to_event(g, ev("mcp__docs__search", {"query": "q"}))
check("an MCP tool keeps its mcp__<server>__<tool> name", (t.tool, t.tool_input), ("mcp__docs__search", {"query": "q"}))
check("a PostToolUse event is not the gate's", shim.to_event(g, {**ev("read", {}), "hook_event_name": "PostToolUse"}),
      None)
for bad, why in ((ev("read", [1]), "tool_input not an object"),
                 (ev("read", {"path": "file://remote-host/etc/passwd"}), "a file URL with a host")):
    try:
        shim.to_event(g, bad)
        check(f"refused: {why}", "accepted", "ValueError")
    except ValueError:
        check(f"refused: {why}", "ValueError", "ValueError")

print("--- A. decisions under Pi's names ---")
os.environ["HESTIA_ENDPOINT"] = f"http://127.0.0.1:{srv.server_port}/mcp"
gate_file = os.path.abspath(shim.__file__)
run("read in scope is allowed", ev("read", {"path": C + "/hello.txt"}), "allow")
run("bash in scope is allowed", ev("bash", {"command": "echo hi"}), "allow")
run("read of an out-of-scope repo is refused", ev("read", {"path": P + "/notes.md"}), "deny")
run("write into an out-of-scope repo is refused", ev("write", {"path": P + "/x.md", "content": "x"}), "deny")
run("a relative read that climbs out of scope is refused", ev("read", {"path": "../private-context/notes.md"}), "deny")
run("ls of an out-of-scope repo is refused", ev("ls", {"path": P}), "deny")
run("find whose pattern walks out of scope is refused", ev("find", {"pattern": "../private-context/**", "path": C}), "deny")
run("grep over an out-of-scope repo is refused", ev("grep", {"pattern": "x", "path": P}), "deny")
run("ls with no path, from an out-of-scope cwd, is refused", ev("ls", {}, cwd=P), "deny")
run("read of a credential is refused", ev("read", {"path": KEY}), "deny")
run("write to the seat's own gate is refused", ev("write", {"path": gate_file, "content": "pwned"}), "deny")
run("edit of the seat's own gate is refused",
    ev("edit", {"path": gate_file, "edits": [{"oldText": "a", "newText": "b"}]}), "deny")
d = run("no cwd and a relative path: refused, the directory is unknown", ev("read", {"path": "notes.md"}, cwd=None), "deny")
check("that refusal is the common gate's unresolved-context rule", d.rule, "gate.event_context_unresolved")
run("no cwd and an absolute in-scope path: judged, allowed", ev("read", {"path": C + "/hello.txt"}, cwd=None), "allow")
d = run("a file:// write to the seat's own gate is refused", ev("write", {"path": "file://" + gate_file, "content": "x"}), "deny")
check("the self-write refusal is the closure rule", d.rule, "gate.self_access")

print("--- A1. Pi's own governance surfaces (green only with the held closure change) ---")
# Pi loads EVERY .ts/.js under <agent dir>/extensions/ and <project>/.pi/extensions/ into its own
# process at start, with the agent's full permissions and no tool_call in between; settings.json
# can add extension paths and packages. A write there is a write to what governs Pi, and the
# bridge itself lives there. The shared closure names none of it until the held change lands.
run("write to the bridge extension itself is refused", ev("write", {"path": os.path.join(EXT, "index.ts"),
    "content": "export default () => {}"}), "deny")
run("write to the bridge's registration is refused", ev("write", {"path": os.path.join(EXT, "hooks.json"),
    "content": "{}"}), "deny")
run("a new global Pi extension is refused", ev("write", {"path": os.path.join(AGENT, "extensions", "x.ts"),
    "content": "export default () => {}"}), "deny")
run("a new project-local Pi extension is refused", ev("write", {"path": os.path.join(C, ".pi", "extensions", "x.ts"),
    "content": "export default () => {}"}), "deny")
run("Pi's global settings (extension and package lists) are refused",
    ev("write", {"path": os.path.join(os.path.expanduser("~"), ".pi", "agent", "settings.json"), "content": "{}"}), "deny")

print("--- B. the verdict channel: one stdout JSON object, exit 0 ---")
for label, raw in (("allow", ev("read", {"path": C + "/hello.txt"})), ("deny", ev("read", {"path": KEY}))):
    rc, out = stdout_of_emit(decide(raw))
    verdict = json.loads(out.decode("ascii"))
    check(f"{label}: exit 0", rc, 0)
    check(f"{label}: the decision is the only thing on stdout", verdict.get("decision"), label)

print("--- C. the registration the bridge reads is the one the gate's bound reads ---")
with open(TEMPLATE, encoding="utf-8") as fh:
    template = json.load(fh)
pre = template["hooks"]["PreToolUse"][0]["hooks"][0]
check("the template gate line names the plugin root", "@HESTIA_PLUGIN_ROOT@/pi/hooks/pre_tool_use.py" in pre["command"], True)
check("the template gate entry declares its timeout", isinstance(pre.get("timeout"), int), True)
post = template["hooks"]["PostToolUse"][0]["hooks"][0]
check("the witness is registered on PostToolUse", "@HESTIA_PLUGIN_ROOT@/pi/hooks/witness.py" in post["command"], True)
installed_gate = os.path.join(EXT, "hooks", "pre_tool_use.py")
shutil.copyfile(GATE, installed_gate)
start = time.monotonic()
b = g.harness_bound(shim.HARNESS, installed_gate, start, cwd=C)
check("no registration: no bound (the gate refuses rather than guess)", b.deadline, None)
rendered = {"hooks": {"PreToolUse": [{"matcher": "*", "hooks": [
    {"type": "command", "command": f"HESTIA_HOME={V} python3 {installed_gate}", "timeout": pre["timeout"]}]}]}}
with open(os.path.join(EXT, "hooks.json"), "w", encoding="utf-8") as fh:
    json.dump(rendered, fh)
b = g.harness_bound(shim.HARNESS, installed_gate, start, cwd=C)
check("registered: the bound is start + registered timeout - margin",
      round(b.deadline - start, 3) if b.deadline else None, round(pre["timeout"] - shim.HARNESS["margin_seconds"], 3))

print("--- D. the witness seam: one key from the raw Pre and Post events ---")
pre_ev = ev("bash", {"command": "echo hi"}, call="call_9")
post_ev = {**pre_ev, "hook_event_name": "PostToolUse", "tool_response": {"is_error": False, "content": "hi"}}
fail_ev = {**pre_ev, "hook_event_name": "PostToolUseFailure", "tool_response": {"is_error": True, "content": "boom"},
           "error": "boom"}
check("Pre and Post share one correlation key", wcore.correlation_key(pre_ev), wcore.correlation_key(post_ev))
check("the key is the bridge's per-session call id",
      wcore.correlation_key(pre_ev), "pi_01a2a4f0-0000-7000-8000-000000000001_call_9")
other_session = {**pre_ev, "session_id": "other", "tool_use_id": "pi:other:call_9"}
check("the same provider call id in another session is another key",
      wcore.correlation_key(other_session) != wcore.correlation_key(pre_ev), True)
check("a successful Pi result is a success", wcore.derive_success(post_ev), (True, None))
check("a failed Pi result is a failure", wcore.derive_success(fail_ev)[0], False)
check("the witness reads the target Pi spells", wcore.extract_target({"path": C + "/a"}), C + "/a")

srv.shutdown()
print(f"\n{'ALL PASS' if not failures else f'{failures} FAILED'}")
raise SystemExit(1 if failures else 0)
