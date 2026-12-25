#!/usr/bin/env python3
"""The Pi adapter's conformance matrix, end to end through a REAL Pi AgentSession.

NOT a CI test (it needs a Pi checkout with its dependencies installed, so it is deliberately not
test-shaped; tools/ci_discovery.py does not collect it). `gate_contract_test.py` beside it is the
hermetic, CI-run half. Run:

    python3 plugins/pi/tests/pi_e2e_conformance.py --pi-checkout /path/to/pi [--node-bin DIR]

What runs, for real: Pi's own extension discovery and jiti loader (`discoverAndLoadExtensions`
over a throwaway agent dir holding `extensions/hestia/`), Pi's AgentSession and agent loop driven
by Pi's FAUX provider (no model, no API key, no network beyond loopback), Pi's built-in tools,
the bridge `hooks/index.ts`, the certified shim `hooks/pre_tool_use.py` and the witness
`hooks/witness.py` as subprocesses, and the common gate from `plugins/_shared` (copied into an
engine dir, as an install does). What is stubbed: the daemon. The stub speaks the daemon's real
wire shape (every reply a `result` carrying `structuredContent`), as
plugins/_shared/seat_gate_boundary_test.py's does, and records every call so the daemon-side
rows (rule id, adjudicator, receipts, outcome joins) are asserted from what the gate SENT.

Rows (docs/PRD_GOVERNANCE_EVIDENCE_COVERAGE.md section 8), plus GATE_PROFILE section 6:
  allow . ordinary governed deny . scope/MRH deny . self-access deny . witness-delivery
  failure/recovery . rule attribution . authority/adjudicator attribution . receipt and
  reconciliation . canary visibility (a LIMITATION: no canary mechanism exists to drive)
  + unknown verdict (escalate) denies . daemon down denies . broken interpreter (exit 127) denies
  . hook timeout denies . missing registration denies . a later extension mutating an allowed
  input fails closed . warn passes and is witnessed as warn.

Staging seams (unset normally): HESTIA_CONTRACT_SHIMS ({"pi": <dir holding index.ts,
pre_tool_use.py, witness.py, hooks.json>}), HESTIA_CONTRACT_OVERLAY ({module: path}).
Exit 0 only when every row passes; 1 on a failed row; 3 when every claimed row passes but a
known gap (a row that needs a governed change not yet landed) is still open.
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
PLUGIN = os.path.dirname(HERE)
REPO = os.path.dirname(os.path.dirname(PLUGIN))
SHARED = os.path.join(REPO, "plugins", "_shared")
OVERLAY = json.loads(os.environ.get("HESTIA_CONTRACT_OVERLAY") or "{}")
HOOKS = json.loads(os.environ.get("HESTIA_CONTRACT_SHIMS") or "{}").get("pi") or os.path.join(PLUGIN, "hooks")
TS_TEST = os.path.join(HERE, "pi_bridge.e2e.test.ts")


class Stub:
    """The daemon, on its real wire shape. The verdict is chosen by the act's correlation key, so
    each scenario's tool call id (`<label>`) selects its row; everything else answers as a daemon
    that allows. `mode` (a file, so the Pi side can flip it between scenarios) can take the daemon
    down or make outcome recording fail."""

    def __init__(self, mode_file):
        self.mode_file = mode_file
        self.calls = []
        self.refused = []      # record_outcome attempts answered 503 (outcome_fail mode)
        self.actions = {}
        self.lock = threading.Lock()
        stub = self

        class H(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_POST(self):  # noqa: N802
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
                method = body.get("method")
                mode = stub.mode()
                if mode.get("down"):
                    self.send_response(503)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                if isinstance(method, str) and method.startswith("notifications/"):
                    self.send_response(202)
                    self.end_headers()
                    return
                if method == "initialize":
                    out = {"jsonrpc": "2.0", "id": body.get("id"), "result": {
                        "protocolVersion": "2024-11-05", "capabilities": {},
                        "serverInfo": {"name": "pi-e2e-stub", "version": "0"}}}
                else:
                    p = body.get("params") or {}
                    name, args = p.get("name"), p.get("arguments") or {}
                    if name == "hestia_record_outcome" and mode.get("outcome_fail"):
                        with stub.lock:
                            stub.refused.append(args)
                        self.send_response(503)
                        self.send_header("Content-Length", "0")
                        self.end_headers()
                        return
                    with stub.lock:
                        stub.calls.append((time.time(), name, args))
                    payload = stub.respond(name, args)
                    out = {"jsonrpc": "2.0", "id": body.get("id"), "result": {
                        "structuredContent": payload,
                        "content": [{"type": "text", "text": json.dumps(payload)}]}}
                data = json.dumps(out).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("mcp-session-id", "stub-mcp")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}/mcp"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def mode(self):
        try:
            with open(self.mode_file, encoding="utf-8") as fh:
                return json.load(fh)
        except (OSError, ValueError):
            return {}

    def respond(self, name, args):
        if name == "hestia_connect":
            return {"sessionId": "s-" + uuid.uuid4().hex[:8], "role": "role:constellation:member"}
        if name == "hestia_operating_law":
            return {"identity": {"role": "role:constellation:member"}}
        if name == "hestia_scope_status":
            return {"live_grants": [], "standing_grants": [], "society_floor": []}
        if name == "hestia_begin_action":
            action = "act-" + uuid.uuid4().hex[:12]
            with self.lock:
                self.actions[action] = str(args.get("correlation_key") or "")
            return {"actionId": action}
        if name == "hestia_query_policy":
            key = self.actions.get(str(args.get("action_id")), "")
            for marker, decision in (("policy-deny", "deny"), ("policy-escalate", "escalate"),
                                     ("policy-warn", "warn")):
                if marker in key:
                    return {"status": "decided", "decision": decision, "enforced": True,
                            "ruleName": f"stub.{marker}", "ruleId": f"stub.{marker}",
                            "reason": f"the stub society rules {decision} on {marker}"}
            return {"status": "decided", "decision": "allow", "enforced": True,
                    "ruleName": "stub.allow", "reason": "stub allows"}
        if name == "hestia_gate_escalation_claim":
            return {"claimed": False, "permits_write": False, "escalation_id": "esc-stub-1",
                    "how_to_decide": "hestia gate approve esc-stub-1"}
        if name == "hestia_request_witness":
            return {"ok": True, "witnessEntryHash": "c" * 64}
        if name == "hestia_witness_decision":
            d = args.get("decision")
            return {"witnessEntryHash": "b" * 64, "decision": d,
                    "eventType": "policy_allow" if d == "allow" else "policy_decision",
                    "recorded": "appended", "actionId": args.get("action_id"),
                    "correlationKey": args.get("correlation_key")}
        if name == "hestia_record_outcome":
            return {"witnessEntryHash": "d" * 64, "updatedTrustState": {}}
        return {"ok": True}

    def of(self, name):
        with self.lock:
            return [a for _, n, a in self.calls if n == name]


def render_registration(template, dest_hooks, home, workspace):
    """deploy/register-members.py's rendering, for this fixture: the plugin root becomes the dest,
    the home and workspace are filled, and the undeclared default role token is dropped."""
    doc = json.loads(template)
    for groups in doc["hooks"].values():
        for group in groups:
            for hook in group["hooks"]:
                cmd = hook["command"]
                cmd = cmd.replace("@HESTIA_PLUGIN_ROOT@/pi/hooks/", dest_hooks.rstrip("/") + "/")
                cmd = cmd.replace("@HESTIA_HOME@", home).replace("@HESTIA_WORKSPACE@", workspace)
                cmd = cmd.replace('HESTIA_ROLE="${HESTIA_ROLE:-@HESTIA_DEFAULT_ROLE@}" ', "")
                assert "@" not in cmd, cmd
                hook["command"] = cmd
    return {"hooks": doc["hooks"]}


FAILS = []
GAPS = []


def gap(label, ok, detail=""):
    """A row this adapter cannot pass until a governed change lands. Never reported as a pass."""
    print(f"{'PASS' if ok else 'GAP '}  {label}" + (f"  -- {str(detail)[:600]}" if not ok else ""))
    if not ok:
        GAPS.append(label)


def row(label, ok, detail=""):
    print(f"{'PASS' if ok else 'FAIL'}  {label}" + (f"  -- {str(detail)[:600]}" if not ok else ""))
    if not ok:
        FAILS.append(label)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--pi-checkout", required=True, help="a Pi checkout with `npm ci` done")
    ap.add_argument("--node-bin", default="", help="directory holding node/npx (prepended to PATH)")
    ap.add_argument("--keep", action="store_true", help="keep the fixture directory")
    args = ap.parse_args()
    pi_pkg = os.path.join(os.path.abspath(args.pi_checkout), "packages", "coding-agent")
    if not os.path.isfile(os.path.join(pi_pkg, "test", "suite", "harness.ts")):
        print(f"not a Pi checkout with the suite harness: {pi_pkg}", file=sys.stderr)
        return 2

    # NOT under /tmp: the shared law grants temp roots, which would contain every out-of-scope
    # path and green a scope check for the wrong reason.
    base = os.path.expanduser("~/.cache/hestia-pi-e2e")
    os.makedirs(base, exist_ok=True)
    root = tempfile.mkdtemp(dir=base)
    ws = os.path.join(root, "ws")
    repo = os.path.join(ws, "hestia")
    private = os.path.join(ws, "private-context")
    # Pi's default layout (<home>/.pi/agent), kept inside the workspace so a refused self-write
    # is the closure's refusal and not merely out of scope. A relocated agent dir outside
    # .pi/agent is not covered by the floor (README, coverage limitations).
    agent_dir = os.path.join(repo, "home", ".pi", "agent")
    ext = os.path.join(agent_dir, "extensions", "hestia")
    dest = os.path.join(ext, "hooks")
    tmp = os.path.join(repo, ".tmp")
    for d in (repo, private, dest, tmp, os.path.join(repo, "docs")):
        os.makedirs(d, exist_ok=True)
    with open(os.path.join(repo, "docs", "in-scope.md"), "w") as fh:
        fh.write("in scope\n")
    with open(os.path.join(private, "notes.md"), "w") as fh:
        fh.write("private notes\n")
    engine = os.path.join(root, "engine")
    os.makedirs(engine)
    names = [ln.strip() for ln in open(os.path.join(SHARED, "RUNTIME_MANIFEST.txt"), encoding="utf-8")
             if ln.strip() and not ln.lstrip().startswith("#")]
    for name in dict.fromkeys(names + [m + ".py" for m in OVERLAY]):
        shutil.copyfile(OVERLAY.get(name[:-3]) or os.path.join(SHARED, name), os.path.join(engine, name))
    # The install: the bridge in Pi's extension dir, the two hooks in its hooks/ dest.
    shutil.copyfile(os.path.join(HOOKS, "index.ts"), os.path.join(ext, "index.ts"))
    for f in ("pre_tool_use.py", "witness.py"):
        shutil.copyfile(os.path.join(HOOKS, f), os.path.join(dest, f))

    mode_file = os.path.join(root, "stub-mode.json")
    with open(mode_file, "w") as fh:
        json.dump({}, fh)
    stub = Stub(mode_file)

    home = os.path.join(root, "hestia-home")
    os.makedirs(os.path.join(home, "seats"))
    with open(os.path.join(home, "identity.json"), "w") as fh:
        json.dump({"role": "role:constellation:member"}, fh)
    state = os.path.join(root, "state")
    with open(os.path.join(home, "seats", "pi.env"), "w") as fh:
        fh.write("# pi e2e fixture\n" + "\n".join([
            f"HESTIA_HOME={home}", f"HESTIA_SHARED_DIR={engine}", f"HESTIA_WORKSPACE={ws}",
            f"HESTIA_ENDPOINT={stub.url}", f"HESTIA_STATE_DIR={state}",
            f"PI__HESTIA_HARNESS_HOME={agent_dir}",
            f"PI__HESTIA_PI_IDENTITY={os.path.join(home, 'identity.json')}",
            f"PI__HESTIA_OBSERVE_DIR={os.path.join(root, 'observe')}",
            "PI__HESTIA_GATE_MODE=enforce"]) + "\n")

    with open(os.path.join(HOOKS, "hooks.json"), encoding="utf-8") as fh:
        template = fh.read()
    registration = render_registration(template, dest, home, ws)
    good = os.path.join(ext, "hooks.json")
    with open(good, "w") as fh:
        json.dump(registration, fh, indent=2)
    # Failure-arm registrations the Pi side swaps in: the interpreter missing (exit 127), a hook
    # that outlives its timeout, and a gate entry with no timeout at all.
    variants = {}
    broken = json.loads(json.dumps(registration))
    pre = broken["hooks"]["PreToolUse"][0]["hooks"][0]
    pre["command"] = pre["command"].replace("python3 ", "/nonexistent/python3-missing ")
    variants["exit127"] = broken
    slow = json.loads(json.dumps(registration))
    slow["hooks"]["PreToolUse"][0]["hooks"][0] = {"type": "command", "command": "sleep 30", "timeout": 1}
    variants["timeout"] = slow
    untimed = json.loads(json.dumps(registration))
    untimed["hooks"]["PreToolUse"][0]["hooks"][0].pop("timeout")
    variants["untimed"] = untimed

    fixture = {"agentDir": agent_dir, "extensionDir": ext, "hooksFile": good, "variants": variants,
               "repo": repo, "private": private, "gateFile": os.path.join(dest, "pre_tool_use.py"),
               "bridgeFile": os.path.join(ext, "index.ts"), "modeFile": mode_file,
               "observations": os.path.join(root, "observations.json")}
    fixture_path = os.path.join(root, "fixture.json")
    with open(fixture_path, "w") as fh:
        json.dump(fixture, fh, indent=2)

    target = os.path.join(pi_pkg, "test", "suite", "hestia-pi-bridge.e2e.test.ts")
    shutil.copyfile(TS_TEST, target)
    env = {k: v for k, v in os.environ.items() if not k.startswith("HESTIA_")}
    # PI_CODING_AGENT_DIR is what `pi --agent-dir` sets; the shim's registration path reads it.
    env.update({"HESTIA_PI_E2E_FIXTURE": fixture_path, "TMPDIR": tmp, "PI_CODING_AGENT_DIR": agent_dir,
                "PATH": (args.node_bin + os.pathsep if args.node_bin else "") + env.get("PATH", "")})
    print(f"fixture: {root}\nstub:    {stub.url}\nrunning: vitest {os.path.relpath(target, pi_pkg)}")
    try:
        p = subprocess.run(["npx", "vitest", "run", "--reporter=verbose",
                            os.path.relpath(target, pi_pkg)],
                           cwd=pi_pkg, env=env, capture_output=True, text=True, timeout=900,
                           stdin=subprocess.DEVNULL)
    finally:
        os.unlink(target)
    print(p.stdout[-6000:])
    if p.returncode != 0:
        print(p.stderr[-4000:])
    row("Pi-side scenarios (vitest, real AgentSession + faux provider)", p.returncode == 0,
        f"vitest exit {p.returncode}")

    # THE REAL CLI, when built (`npm run build` in the checkout): `pi -p` in print mode, discovering
    # the bridge from PI_CODING_AGENT_DIR exactly as an installed Pi does, with a model scripted by
    # Pi's faux core through an `-e` extension (no key, no network). One allowed read, one read
    # outside scope; the daemon-side rows below check both reached the gate under the CLI.
    cli = os.path.join(pi_pkg, "dist", "cli.js")
    cli_ran = os.path.isfile(cli)
    if cli_ran:
        faux_ext = os.path.join(tmp, "faux-provider.ts")
        with open(faux_ext, "w") as fh:
            fh.write(f'''import {{ createFauxCore, fauxAssistantMessage, fauxToolCall }} from "@earendil-works/pi-ai";
export default function (pi) {{
	const core = createFauxCore({{ provider: "hestia-faux", models: [{{ id: "faux-1" }}] }});
	core.setResponses([
		fauxAssistantMessage([fauxToolCall("read", {{ path: {json.dumps(os.path.join(repo, "docs", "in-scope.md"))} }}, {{ id: "cli-allow-read" }})]),
		fauxAssistantMessage([fauxToolCall("read", {{ path: {json.dumps(os.path.join(private, "notes.md"))} }}, {{ id: "cli-scope-deny" }})]),
		fauxAssistantMessage("cli done"),
	]);
	pi.registerProvider("hestia-faux", {{
		baseUrl: "http://localhost:0", apiKey: "faux-key", api: core.api, streamSimple: core.streamSimple,
		models: [{{ id: "faux-1", name: "faux-1", reasoning: false, input: ["text"],
			cost: {{ input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }}, contextWindow: 128000, maxTokens: 4096 }}],
	}});
}}
''')
        cli_env = dict(env, PI_OFFLINE="1")
        c = subprocess.run(["node", cli, "-p", "--provider", "hestia-faux", "--model", "faux-1",
                            "-e", faux_ext, "go"], cwd=repo, env=cli_env, capture_output=True,
                           text=True, timeout=300, stdin=subprocess.DEVNULL)  # print mode reads a piped stdin
        print(f"--- real pi CLI (print mode) exit {c.returncode} ---\n{c.stdout[-1500:]}\n{c.stderr[-1500:]}")
        row("real pi CLI: the scripted session completed", c.returncode == 0 and "cli done" in c.stdout,
            f"exit {c.returncode}")
    else:
        print(f"NOT RUN  real pi CLI: {cli} is not built (run `npm run build` in the checkout)")

    try:
        with open(fixture["observations"], encoding="utf-8") as fh:
            obs = json.load(fh)
    except (OSError, ValueError) as exc:
        row("observations written by the Pi side", False, exc)
        obs = {}
    # The witness detaches itself; give the background outcome deliveries time to land.
    want_outcomes = ("allow-read", "allow-bash", "policy-warn-bash", "spooled-bash", "recover-bash",
                     *(("cli-allow-read",) if cli_ran else ()))

    def outcome_for(label):
        return [a for a in stub.of("hestia_record_outcome")
                if stub.actions.get(str(a.get("action_id") or ""), "").endswith("_" + label)]

    deadline = time.time() + 30
    while time.time() < deadline and not all(outcome_for(lab) for lab in want_outcomes):
        time.sleep(0.5)
    decisions = stub.of("hestia_witness_decision")

    def decided(label):
        return [a for a in decisions if str(a.get("correlation_key") or "").endswith("_" + label)]

    print("\n--- daemon-side rows (from what the gate and witness SENT) ---")
    # (label, decision, rule family, consulted the society so an action must be joined)
    expected = (("allow-read", "allow", "gate.allow", True),
                ("policy-deny-bash", "deny", "society.", True),
                ("scope-deny-read", "deny", "mrh.", False),
                ("self-write-gate", "deny", "gate.self_access", False),
                # An undefined verdict is refused as an UNAVAILABLE one (the common gate's mapping,
                # GATE_PROFILE section 3 rule 5): it carries no action join. Reported, not hidden.
                ("policy-escalate-bash", "deny", "society.", False),
                ("policy-warn-bash", "warn", "", True))
    for label, want, family, joined in expected:
        rows = decided(label)
        row(f"[{label}] exactly one decision witnessed, decision={want}",
            len(rows) == 1 and rows[0].get("decision") == want, rows)
        if not rows:
            continue
        r = rows[0]
        row(f"[{label}] authority: adjudicator is plugin-gate:pi, plugin_id pi",
            r.get("adjudicator") == "plugin-gate:pi" and r.get("plugin_id") == "pi", r)
        row(f"[{label}] rule attribution: rule_id in its own field ({r.get('rule_id')!r})",
            bool(r.get("rule_id")) and family in str(r.get("rule_id")), r.get("rule_id"))
        row(f"[{label}] identity: correlation key is the Pi call (pi_<session>_<call>)",
            str(r.get("correlation_key", "")).startswith("pi_") and bool(r.get("session_id")), r)
        if joined:
            row(f"[{label}] joined to the action the gate began with the society",
                str(r.get("action_id") or "") in stub.actions, r.get("action_id"))
    bridge = decided("self-write-bridge")
    gap("[self-write-bridge] a write to the bridge extension is refused as gate.self_access",
        len(bridge) == 1 and bridge[0].get("rule_id") == "gate.self_access",
        "the shared closure does not name ~/.pi/agent/extensions until the held closure change "
        f"lands; measured: {bridge[:1]}")
    for label in ("allow-write", "allow-edit", "allow-ls", "allow-grep", "allow-find"):
        rows = decided(label)
        row(f"[{label}] judged and allowed by the gate", len(rows) == 1 and rows[0].get("decision") == "allow", rows)
    for label in ("allow-read", "allow-bash", "policy-warn-bash", "recover-bash"):
        outs = outcome_for(label)
        row(f"[{label}] outcome recorded once, warm, against the gate's own action, success",
            len(outs) == 1 and outs[0].get("success") is True, outs)
    for label in ("policy-deny-bash", "scope-deny-read", "self-write-gate", "policy-escalate-bash",
                  "mutate-after-allow"):
        row(f"[{label}] a blocked call records no outcome (it never ran)", not outcome_for(label))
    refused = [a for a in stub.refused if stub.actions.get(str(a.get("action_id") or ""), "").endswith("_spooled-bash")]
    outs = outcome_for("spooled-bash")
    row("[witness failure] the outcome was attempted and refused while recording failed",
        len(refused) >= 1, stub.refused)
    row("[witness recovery] the spool drain delivered that outcome later, once, warm (same action)",
        len(outs) == 1 and refused and outs[0].get("action_id") == refused[0].get("action_id"), outs)
    row("[daemon-down] no decision row reached the daemon while it was down", not decided("daemon-down-read"))
    fallback = os.path.join(home, "telemetry", "gate-decisions-pi.jsonl")
    kept = []
    if os.path.isfile(fallback):
        with open(fallback, encoding="utf-8") as fh:
            kept = [json.loads(ln) for ln in fh if ln.strip()]
    kept = [k for k in kept if str(k.get("correlation_key") or "").endswith("_daemon-down-read")]
    row("[daemon-down] the uncommitted deny is kept durably for an operator (telemetry/gate-decisions-pi.jsonl)",
        len(kept) == 1 and kept[0].get("decision") == "deny", kept)
    for label in ("exit127-read", "timeout-read", "untimed-read", "missing-reg-read"):
        row(f"[{label}] the gate never ran, so nothing reached the daemon", not decided(label))
    if cli_ran:
        for label, want, family in (("cli-allow-read", "allow", "gate.allow"), ("cli-scope-deny", "deny", "mrh.")):
            rows = decided(label)
            row(f"[real CLI {label}] decision={want}, rule {family}, adjudicator plugin-gate:pi",
                len(rows) == 1 and rows[0].get("decision") == want and family in str(rows[0].get("rule_id"))
                and rows[0].get("adjudicator") == "plugin-gate:pi", rows)
        row("[real CLI cli-allow-read] outcome recorded warm", len(outcome_for("cli-allow-read")) == 1,
            outcome_for("cli-allow-read"))
        row("[real CLI cli-scope-deny] blocked call records no outcome", not outcome_for("cli-scope-deny"))
    for k, v in sorted(obs.items()):
        if k.endswith("[measured]"):
            gap(f"[pi-side] {k}", v.get("ok") is True, v)
        else:
            row(f"[pi-side] {k}", v.get("ok") is True, v)

    print("\nLIMITATION  canary visibility: Hestia has no end-to-end governance canary to drive "
          "(PRD_GOVERNANCE_EVIDENCE_COVERAGE section 6 is unimplemented fleet-wide); this run "
          "proves the record the canary would read is emitted with authority, rule and identity, "
          "not that it is visible in the operator projection.")
    print(f"\n{'ALL CLAIMED ROWS PASS' if not FAILS else 'FAILED: ' + ', '.join(FAILS)}")
    if GAPS:
        print(f"OPEN GAPS (not passes): {', '.join(GAPS)}")
    if not args.keep and not FAILS:
        shutil.rmtree(root, ignore_errors=True)
    stub.httpd.shutdown()
    # 3: every claimed row passed but a gap remains open; never reads as a clean 0.
    return 1 if FAILS else (3 if GAPS else 0)


if __name__ == "__main__":
    raise SystemExit(main())
