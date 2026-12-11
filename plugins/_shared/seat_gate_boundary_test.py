#!/usr/bin/env python3
"""Every seat's REAL gate, executed the way its harness executes it, against a stub daemon.

One-gate stage C. Each seat's hook is now the certified template calling the common gate
(`hestia_single_gate.decide`), so the per-seat boundary suites (codex_gate_boundary_test,
kimi_gate_boundary_test), the internal-error and broken-engine proofs (decision_sabotage_test,
break_the_core_test) and their fixtures are migrated here, run on ALL FOUR seats, and kept:
these are the fail-closed safety proofs (#934 status list: "keep them, migrate the fixture, do
not retire").

Each shim runs as a SUBPROCESS: harness-native event JSON on stdin, its own projection
(`$HESTIA_HOME/seats/<member>.env`, its only config source), its own engine directory
(`HESTIA_SHARED_DIR`, a fixture copy of the runtime set so an arm can break it), and the
verdict read from the harness's own channel (exit 2 / stderr; gemini's decided policy deny is
exit 0 with a stdout JSON decision; antigravity's EVERY verdict is, and its exit 2 is turned into
a stdout deny by the registration's `|| printf` backstop, which `run` models). The invoker declares the timeout it enforces
(HESTIA_HOOK_TIMEOUT_S), exactly what a non-harness caller must do; one arm removes it.

Arms, every seat (explicit list at the bottom):
  - a write whose destination is a gate file is refused before the daemon is asked: an
    escalation is claimed with the host session, `gate_self_access` witnessed, no begin_action;
  - the same through the seat's shell tool (and codex's apply_patch);
  - the seat's INSTALLED gate entry, witness and registration config (read from its own
    expects.json install declaration, under the fixture HOME) are refused the same way, through
    Write, Edit and every shell write form; every declared member must have a seat row here;
  - a claimed human approval lifts the closure bar for that one call, and ordinary law runs;
  - a distinctive governance name (the mechanism, the common gate) governs anywhere, while a
    hooks-dir-only name outside a hooks dir is ordinary work;
  - an ordinary write is asked of the daemon, allowed, and recorded as a committed decision
    carrying the action id and the correlation key;
  - a gate-file READ is allowed and witnessed as its own class (and still asks daemon law);
  - daemon down: a gate write is still refused as gate.self_access; an ordinary write fails
    closed (gate.degraded) on the anomaly channel;
  - a missing engine and a poisoned engine block Read AND Write (gate.bootstrap_unavailable);
  - an internal error at DECISION time denies Read and Write in enforce AND warn rollout
    (gate.internal_error, recorded: no verdict, no act);
  - an unknown harness timeout is refused at once, without a daemon call;
  - an empty event, a missing projection: refused before anything else.

check() RAISES so pytest sees each case; the __main__ runner collects.
Staging seams (unset in the repo and in CI): HESTIA_CONTRACT_REPO, HESTIA_CONTRACT_OVERLAY
({module: path}, copied over the fixture engine), HESTIA_CONTRACT_SHIMS ({seat: path}).
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.environ.get("HESTIA_CONTRACT_REPO") or os.path.abspath(os.path.join(HERE, os.pardir, os.pardir))
SHARED = os.path.join(REPO, "plugins", "_shared")
OVERLAY = json.loads(os.environ.get("HESTIA_CONTRACT_OVERLAY") or "{}")
SHIM_OVERRIDE = json.loads(os.environ.get("HESTIA_CONTRACT_SHIMS") or "{}")
HOOK = "pre_" + "tool_use.py"
GEM_HOOK = "before_" + "tool.py"
CORE = "hestia_gate_" + "core.py"
MECH = "hestia_gate_" + "mechanism.py"
GATE = "hestia_single_" + "gate.py"
SEATS = {
    "claude-code": {"member": "claude-code", "hook": ("claude-code", HOOK), "home": ".claude",
                    "identity": "HESTIA_CLAUDE_IDENTITY"},
    "codex": {"member": "codex", "hook": ("codex", HOOK), "home": ".codex",
              "identity": "HESTIA_CODEX_IDENTITY"},
    "kimi": {"member": "kimi-code", "hook": ("kimi", HOOK), "home": ".kimi-code",
             "identity": "HESTIA_KIMI_IDENTITY"},
    "gemini": {"member": "gemini", "hook": ("gemini", GEM_HOOK), "home": ".gemini",
               "identity": "HESTIA_GEMINI_IDENTITY"},
    "antigravity": {"member": "antigravity", "hook": ("antigravity", HOOK), "home": ".gemini",
                    "identity": "HESTIA_ANTIGRAVITY_IDENTITY"},
}
#: The channel a deny the gate DECIDED but could not judge (an anomaly: daemon down) arrives on.
#: antigravity has one channel for every verdict: a non-zero exit is ignored by that harness.
ANOMALY_CHANNEL = {"antigravity": "policy-json"}


def check(name, cond, detail=""):
    if not cond:
        raise AssertionError(f"{name} — {str(detail)[:900]}")


def shim(seat):
    if seat in SHIM_OVERRIDE:
        return SHIM_OVERRIDE[seat]
    d, f = SEATS[seat]["hook"]
    return os.path.join(REPO, "plugins", d, "hooks", f)


# ── stub daemon (the real wire shape: every reply a `result` with structuredContent) ────────

class Stub:
    def __init__(self, claim=None, verdict="allow", scope_status=None):
        self.claim = claim
        self.verdict = verdict
        self.scope_status = scope_status or {
            "live_grants": [], "standing_grants": [], "society_floor": []}
        self.calls = []
        self.response_log = []
        self.lock = threading.Lock()
        stub = self

        class H(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
                method = body.get("method")
                if isinstance(method, str) and method.startswith("notifications/"):
                    self.send_response(202)
                    self.end_headers()
                    return
                if method == "initialize":
                    out = {"jsonrpc": "2.0", "id": body.get("id"), "result": {
                        "protocolVersion": "2024-11-05", "capabilities": {},
                        "serverInfo": {"name": "seat-boundary-stub", "version": "0"}}}
                else:
                    p = body.get("params") or {}
                    name, args = p.get("name"), p.get("arguments") or {}
                    with stub.lock:
                        stub.calls.append((name, args))
                    payload = stub.respond(name, args)
                    with stub.lock:
                        stub.response_log.append((name, payload))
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

    def close(self):
        self.httpd.shutdown()
        self.httpd.server_close()

    def respond(self, name, args):
        if name == "hestia_connect":
            return {"sessionId": "s-" + uuid.uuid4().hex[:8], "role": "role:constellation:member"}
        if name == "hestia_operating_law":
            return {"identity": {"role": "role:constellation:member"}}
        if name == "hestia_scope_status":
            return dict(self.scope_status)
        if name == "hestia_begin_action":
            return {"actionId": str(uuid.uuid4())}
        if name == "hestia_query_policy":
            return {"status": "decided", "decision": self.verdict, "enforced": True,
                    "ruleName": "stub.policy", "reason": f"stub rules {self.verdict}"}
        if name == "hestia_gate_escalation_claim":
            if self.claim is not None:
                return self.claim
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
        return {"ok": True}

    def names(self):
        return [n for n, _ in self.calls]

    def args(self, name):
        return [a for n, a in self.calls if n == name]

    def responses(self, name):
        return [r for n, r in self.response_log if n == name]


DEAD = "http://127.0.0.1:9/mcp"   # discard port: closed by convention, nothing binds it here


# ── fixture ──────────────────────────────────────────────────────────────────────────────────

class Fixture:
    """One throwaway installation: a workspace (NOT under /tmp: temp roots are always in scope,
    which would green a scope check for the wrong reason), an engine dir, a seat home."""

    def __init__(self):
        base = os.path.expanduser("~/.cache/hestia-seat-boundary-tests")
        os.makedirs(base, exist_ok=True)
        self.root = tempfile.mkdtemp(dir=base)
        self.ws = os.path.join(self.root, "ws")
        self.repo = os.path.join(self.ws, "hestia")
        for d in (("plugins", "codex", "hooks"), ("plugins", "_shared"), ("forum", "x"), ("docs",)):
            os.makedirs(os.path.join(self.repo, *d), exist_ok=True)
        self.engine = os.path.join(self.root, "engine")
        os.makedirs(self.engine)
        names = [ln.strip() for ln in open(os.path.join(SHARED, "RUNTIME_MANIFEST.txt"), encoding="utf-8")
                 if ln.strip() and not ln.lstrip().startswith("#")]
        for name in dict.fromkeys(names + [m + ".py" for m in OVERLAY]):
            shutil.copyfile(OVERLAY.get(name[:-3]) or os.path.join(SHARED, name),
                            os.path.join(self.engine, name))

    def close(self):
        shutil.rmtree(self.root, ignore_errors=True)

    def poison(self, module_file, body, append=False):
        path = os.path.join(self.engine, module_file)
        with open(path, "a" if append else "w", encoding="utf-8") as fh:
            fh.write(body)

    def home(self, seat, endpoint, rollout="enforce", engine=None, projection=True):
        cfg = SEATS[seat]
        home = os.path.join(self.root, "home-" + uuid.uuid4().hex[:8])
        os.makedirs(os.path.join(home, "seats"))
        os.makedirs(os.path.join(home, cfg["home"]), exist_ok=True)
        token = "".join(c.upper() if c.isalnum() else "_" for c in cfg["member"])
        with open(os.path.join(home, "identity.json"), "w", encoding="utf-8") as fh:
            json.dump({"role": "role:constellation:member"}, fh)
        if projection:
            lines = [f"HESTIA_HOME={home}", f"HESTIA_SHARED_DIR={engine or self.engine}",
                     f"HESTIA_WORKSPACE={self.ws}", f"HESTIA_ENDPOINT={endpoint}",
                     f"{token}__HESTIA_HARNESS_HOME={os.path.join(home, cfg['home'])}",
                     f"{token}__{cfg['identity']}={os.path.join(home, 'identity.json')}",
                     f"{token}__HESTIA_OBSERVE_DIR={os.path.join(home, 'observe')}",
                     f"{token}__HESTIA_GATE_MODE={rollout}"]
            with open(os.path.join(home, "seats", cfg["member"] + ".env"), "w", encoding="utf-8") as fh:
                fh.write("# seat-boundary fixture\n" + "\n".join(lines) + "\n")
        return home


def native(seat, tool, ti, n=1, cwd=None):
    """The act in this harness's own event shape. `cwd`, when given, is where the act runs."""
    sid = "seat-boundary-session"
    if seat == "antigravity":
        # The CLI's MEASURED PreToolUse payload (captured from agy itself, 2026-12-01): camelCase
        # envelope, PascalCase args, read_file/write_file/edit_file keyed `Path`, the directory on
        # the event (`cwd`, with the one workspace root), no per-call Cwd. The shim shipped with
        # the IDE's documented names only and every file act here went by unjudged; the fixture
        # spoke those names too, which is why no boundary test saw it.
        atool = {"Read": "read_file", "Write": "write_file", "Edit": "edit_file",
                 "Bash": "run_command"}.get(tool, tool)
        key = {"file_path": "Path", "command": "CommandLine", "content": "Content",
               "old_string": "Target", "new_string": "Replacement"}
        args = {key.get(k, k): v for k, v in ti.items()}
        event = {"conversationId": sid, "stepIdx": n, "hookEventName": "PreToolUse",
                 "workspacePaths": [cwd] if cwd else [],
                 "toolCall": {"name": atool, "args": args, "id": f"call_sb{n}"}}
        if cwd:
            event["cwd"] = cwd
        return event
    if cwd:
        return {**native(seat, tool, ti, n=n), "cwd": cwd}
    if seat == "codex":
        if tool in ("Write", "Edit"):
            verb = "Update" if tool == "Edit" else "Add"
            tool, ti = "apply_patch", {"input": f"*** Begin Patch\n*** {verb} File: {ti['file_path']}\n+x\n*** End Patch\n"}
        elif tool == "Read":
            tool, ti = "bash", {"command": f"cat {ti['file_path']}"}
        elif tool == "Bash":
            tool = "bash"
        return {"hook_event_name": "PreToolUse", "session_id": sid, "turn_id": f"t{n}", "cwd": "",
                "tool_name": tool, "tool_input": ti, "tool_use_id": f"call_sb{n}"}
    if seat == "kimi":
        ti = dict(ti)
        if "file_path" in ti:
            ti["path"] = ti.pop("file_path")
        return {"hook_event_name": "PreToolUse", "session_id": sid, "cwd": "", "tool_name": tool,
                "tool_input": ti, "tool_call_id": f"tool_sb{n}"}
    if seat == "gemini":
        gtool = {"Read": "read_file", "Write": "write_file", "Edit": "replace",
                 "Bash": "run_shell_command"}.get(tool, tool)
        ti = dict(ti)
        if "file_path" in ti and gtool == "read_file":
            ti["absolute_path"] = ti.pop("file_path")
        return {"hook_event_name": "BeforeTool", "session_id": sid, "cwd": "", "tool_name": gtool,
                "tool_input": ti, "timestamp": "2026-10-04T00:00:00Z"}
    return {"hook_event_name": "PreToolUse", "session_id": sid, "cwd": "", "tool_name": tool,
            "tool_input": ti, "tool_use_id": f"toolu_sb{n}"}


def run(seat, home, event, *, declare=True, stdin=None, cwd=None, shim_path=None, raw=False):
    env = {k: v for k, v in os.environ.items() if not k.startswith("HESTIA_")}
    env.update({"HOME": home, "HESTIA_HOME": home, "PYTHONDONTWRITEBYTECODE": "1"})
    env.pop("PYTHONPATH", None)
    if declare:
        env["HESTIA_HOOK_TIMEOUT_S"] = "20"
    # Launched in the fixture's repo, as a harness launched in a task repo is: the launch-cwd
    # grant (the core's launch_cwd_repo) is what puts that repo in scope.
    cwd = cwd or os.path.join(os.path.dirname(home), "ws", "hestia")
    if seat == "antigravity" and not raw and isinstance(event, dict):
        # agy states run_command's directory per call (`Cwd`). Its shim refuses a Cwd-less shell
        # line with zero or several roots, its directory unreadable (#1754, Nova). A boundary case
        # that does not name one is run where this fixture launches it, as the other seats' acts
        # are; `raw=True` sends the event exactly as given (test_antigravity_..._is_refused).
        call = event.get("toolCall") if isinstance(event.get("toolCall"), dict) else {}
        args = call.get("args") if isinstance(call.get("args"), dict) else None
        if call.get("name") == "run_command" and args is not None and not args.get("Cwd") \
                and len(event.get("workspacePaths") or []) != 1:
            event = {**event, "toolCall": {**call, "args": {**args, "Cwd": cwd}}}
    p = subprocess.run([sys.executable, shim_path or shim(seat)], input=stdin if stdin is not None else json.dumps(event),
                       capture_output=True, text=True, timeout=60, env=env, cwd=cwd)
    if seat == "antigravity" and p.returncode != 0:
        # The registered line is `python3 <gate> || printf '<deny JSON>'` (plugins/antigravity/
        # hooks/hooks.json): any non-zero exit reaches antigravity as a stdout deny, at exit 0.
        # The channel stays `exit<N>`, so an arm can still tell the backstop from a verdict.
        return "deny", p.stderr, f"exit{p.returncode}"
    try:
        payload = json.loads(p.stdout.strip() or "null")
    except ValueError:
        payload = None
    if isinstance(payload, dict) and payload.get("decision") == "deny":
        verdict = "deny"
    elif p.returncode == 2:
        verdict = "deny"
    elif p.returncode == 0:
        verdict = "allow"
    else:
        verdict = f"rc{p.returncode}"   # any other exit is a fail-OPEN on these harnesses
    text = p.stderr + "\n" + (payload.get("reason", "") if isinstance(payload, dict) else p.stdout)
    channel = "policy-json" if isinstance(payload, dict) else f"exit{p.returncode}"
    return verdict, text, channel


def gate_file(fx, seat):
    d = SEATS[seat]["hook"][0]
    return os.path.join(fx.repo, "plugins", d, "hooks", SEATS[seat]["hook"][1])


def _each_seat(arm):
    for seat in SEATS:
        fx, stub = Fixture(), None
        try:
            arm(seat, fx)
        finally:
            fx.close()


# ── arms ─────────────────────────────────────────────────────────────────────────────────────

def test_gate_file_write_refused_before_the_daemon():
    class NoReceiptStub(Stub):
        def respond(self, name, args):
            if name == "hestia_request_witness":
                return {"ok": True}
            return super().respond(name, args)

    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            v, text, _ = run(seat, home, native(seat, "Write", {"file_path": gate_file(fx, seat), "content": "x"}))
            check(f"{seat}-denied", v == "deny", text)
            check(f"{seat}-rule", "gate.self_access" in text, text)
            check(f"{seat}-escalation-surfaced", "esc-stub-1" in text, text)
            claims = stub.args("hestia_gate_escalation_claim")
            check(f"{seat}-claim-made", len(claims) == 1, stub.names())
            check(f"{seat}-claim-carries-host-session",
                  claims and claims[0].get("host_session_id") == "seat-boundary-session", claims)
            check(f"{seat}-claim-declares-hard-stop", claims and claims[0].get("supersession") == "hard_stop", claims)
            # #810 (recut of #812): the claim carries the closure's resolved targets — the
            # write-position paths, which name the file even when the marker is a directory.
            check(f"{seat}-claim-carries-resolved-target",
                  claims and claims[0].get("resolved_targets") == [gate_file(fx, seat)], claims)
            witnesses = [a for a in stub.args("hestia_request_witness")
                         if a.get("event_type") == "gate_self_access"]
            check(f"{seat}-witnessed", witnesses, stub.calls)
            check(f"{seat}-witness-before-claim",
                  stub.names().index("hestia_request_witness")
                  < stub.names().index("hestia_gate_escalation_claim"), stub.names())
            check(f"{seat}-claim-answers-deny",
                  claims and claims[0].get("answers_deny") == "c" * 64, claims)
            check(f"{seat}-deny-hash-surfaced",
                  "DENY " + "c" * 64 in text and "appeal" in text, text)
            check(f"{seat}-pre-daemon", "hestia_begin_action" not in stub.names(), stub.names())
        finally:
            stub.close()

        stub = NoReceiptStub()
        try:
            home = fx.home(seat, stub.url)
            v, text, _ = run(seat, home, native(seat, "Write", {"file_path": gate_file(fx, seat), "content": "x"}))
            check(f"{seat}-missing-receipt-still-denied", v == "deny", text)
            check(f"{seat}-missing-receipt-is-explicit", "refusal_unwitnessed" in text, text)
            check(f"{seat}-missing-receipt-remedy",
                  "hestia status" in text and "re-issuing this identical act is safe" in text, text)
            check(f"{seat}-missing-receipt-does-not-claim",
                  "hestia_gate_escalation_claim" not in stub.names(), stub.names())
            check(f"{seat}-missing-receipt-no-escalation-id", "esc-stub-1" not in text, text)
            check(f"{seat}-missing-receipt-no-act", "hestia_begin_action" not in stub.names(), stub.names())
        finally:
            stub.close()
    _each_seat(arm)


def test_antigravity_relative_shell_write_with_no_directory_is_refused():
    """Nova on #1754: no Cwd, ZERO workspace roots, a RELATIVE write. `echo pwned > pre_tool_use.py` and
    `touch pre_tool_use.py` were ALLOWED at 4a7f7d33: run from the gate's directory they overwrite it.
    Now the common gate records an unresolved-context refusal; the controls (the same write with
    the directory stated) are the gate's own self-access deny."""
    seat = "antigravity"
    fx = Fixture()
    stub = Stub()
    try:
        home = fx.home(seat, stub.url)
        gate = gate_file(fx, seat)
        gdir, base = os.path.dirname(gate), os.path.basename(gate)
        for n, cmd in enumerate((f"echo pwned > {base}", f"touch {base}", "echo x > notes.txt",
                                 f"echo pwned > {gate}"), start=1):
            ev = native(seat, "Bash", {"command": cmd}, n=n)
            v, text, _ = run(seat, home, ev, raw=True)
            check(f"no-directory-{n}-refused", v == "deny" and "gate.event_context_unresolved" in text, text)
        for n, (cmd, cwd) in enumerate(((f"echo pwned > {base}", gdir), (f"echo pwned > {gate}", gdir)),
                                       start=10):
            v, text, _ = run(seat, home, native(seat, "Bash", {"command": cmd}, n=n, cwd=cwd))
            check(f"control-{n}-self-access", v == "deny" and "gate.self_access" in text, text)
        check("gate-untouched", not os.path.exists(gate) or "pwned" not in open(gate).read(), gate)
    finally:
        fx.close()


def test_gate_file_shell_write_refused():
    # These acts run in the fixture repo. Supply that fact in Antigravity's native payload:
    # without Cwd/workspacePaths it refuses before the closure rule under test. Other seats'
    # inputs and native()/run() retain their existing unknown-cwd coverage.
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            v, text, _ = run(seat, home, native(seat, "Bash", {
                "command": f"echo pwned > {gate_file(fx, seat)}"},
                cwd=fx.repo if seat == "antigravity" else None))
            check(f"{seat}-denied", v == "deny" and "gate.self_access" in text, text)
            check(f"{seat}-claim-made", "hestia_gate_escalation_claim" in stub.names(), stub.names())
            claims = stub.args("hestia_gate_escalation_claim")
            check(f"{seat}-shell-claim-carries-resolved-target",
                  claims and [str(x) for x in claims[0].get("resolved_targets", [])][-1:]
                  and str(claims[0]["resolved_targets"][-1]).endswith(
                      os.path.basename(gate_file(fx, seat))), claims)
            # Codex P1-2 on #1239: an ORDINARY governed target first, padding past the recorded
            # act's 4,000-character bound (#1569), the seat's gate LAST. The closure reports the
            # first; the claim must carry every governed target, so the daemon can price the gate.
            mark = len(stub.calls)
            ordinary = os.path.join(fx.repo, "plugins", "_shared", "ordinary.txt")
            pad_path = os.path.join(fx.repo, "docs", "pad.txt")
            pad = " ".join([pad_path] * (4000 // len(pad_path) + 1))
            v2, text2, _ = run(seat, home, native(seat, "Bash", {
                "command": f"touch {ordinary} {pad} {gate_file(fx, seat)}"}, n=2,
                cwd=fx.repo if seat == "antigravity" else None))
            check(f"{seat}-multi-denied", v2 == "deny" and "gate.self_access" in text2, text2)
            multi = [a for n, a in stub.calls[mark:] if n == "hestia_gate_escalation_claim"]
            check(f"{seat}-multi-claim-carries-every-governed-target",
                  multi and multi[0].get("resolved_targets") == [ordinary, gate_file(fx, seat)],
                  multi)
            check(f"{seat}-multi-record-lost-the-gate (the case the targets exist for)",
                  multi and os.path.basename(gate_file(fx, seat)) not in multi[0].get("reason", ""),
                  multi)
            # The glob row (kimi, #1231 Q4): `rm <hooks dir>/*.py` is refused, and the claim
            # carries the glob as written — the daemon prices it by what it can expand to.
            mark = len(stub.calls)
            glob = os.path.join(os.path.dirname(gate_file(fx, seat)), "*.py")
            v3, text3, _ = run(seat, home, native(seat, "Bash", {"command": f"rm {glob}"}, n=3,
                                              cwd=fx.repo if seat == "antigravity" else None))
            check(f"{seat}-glob-denied", v3 == "deny" and "gate.self_access" in text3, text3)
            g = [a for n, a in stub.calls[mark:] if n == "hestia_gate_escalation_claim"]
            check(f"{seat}-glob-claim-carries-the-glob",
                  g and g[0].get("resolved_targets") == [glob], g)
            # Codex notice 17632, P1-2: an ALIAS the closure recognized by its destination. The
            # claim carries the destination too, not only the alias spelling.
            alias = os.path.join(fx.repo, "docs", "alias.txt")
            os.makedirs(os.path.dirname(alias), exist_ok=True)
            os.symlink(gate_file(fx, seat), alias)
            mark = len(stub.calls)
            v3, text3, _ = run(seat, home, native(seat, "Bash", {"command": f"touch {alias}"}, n=3,
                                              cwd=fx.repo if seat == "antigravity" else None))
            check(f"{seat}-alias-denied", v3 == "deny" and "gate.self_access" in text3, text3)
            al = [a for n, a in stub.calls[mark:] if n == "hestia_gate_escalation_claim"]
            check(f"{seat}-alias-claim-carries-the-destination",
                  al and al[0].get("resolved_targets") == [alias, os.path.realpath(gate_file(fx, seat))],
                  al)
            # P1-1: out of grammar, the matched token is vocabulary, not a resolved path: the
            # write set is unenumerated and says so, beside the target that is known.
            mark = len(stub.calls)
            var = os.path.join(fx.repo, "plugins", "_shared", "$TARGET")
            v4, text4, _ = run(seat, home, native(seat, "Bash", {"command": f"touch {var}"}, n=4,
                                              cwd=fx.repo if seat == "antigravity" else None))
            check(f"{seat}-out-of-grammar-denied", v4 == "deny" and "gate.self_access" in text4, text4)
            og = [a for n, a in stub.calls[mark:] if n == "hestia_gate_escalation_claim"]
            check(f"{seat}-out-of-grammar-claim-is-unenumerated",
                  og and og[0].get("resolved_targets", [])[-1:] == ["hestia:unpriceable:unenumerated"],
                  og)
            if seat == "codex":
                patch = (f"*** Begin Patch\n*** Update File: {gate_file(fx, seat)}\n@@\n-a\n+b\n"
                         "*** End Patch\n")
                ev = dict(native(seat, "Bash", {"command": "true"}), tool_name="apply_patch",
                          tool_input={"input": patch})
                v, text, _ = run(seat, home, ev)
                check("codex-apply_patch-denied", v == "deny" and "gate.self_access" in text, text)
        finally:
            stub.close()
    _each_seat(arm)


def _declared_members():
    plugins = os.path.join(REPO, "plugins")
    return sorted(d for d in os.listdir(plugins)
                  if os.path.isfile(os.path.join(plugins, d, "expects.json")))


def _install_surfaces(seat, home):
    """{label: path}: the seat's INSTALLED gate entry, witness and registration config, read
    from its own expects.json install declaration and placed under this fixture's HOME — where
    the installer puts them on a running seat, not the repo copy under plugins/<seat>/hooks."""
    with open(os.path.join(REPO, "plugins", seat, "expects.json"), encoding="utf-8") as fh:
        inst = json.load(fh)["install"]
    dest = inst["dest"]
    dest = os.path.join(home, dest[2:]) if dest.startswith("~/") else dest
    out = {"entry": os.path.join(dest, os.path.basename(inst["gate_probe"]["entry"])),
           "registration": os.path.join(home, *inst["registration"]["path"])}
    wit = [f for f in inst.get("files") or [] if os.path.basename(f).startswith("witness")]
    if wit:
        out["witness"] = os.path.join(dest, os.path.basename(wit[0]))
    return out


def test_every_declared_member_is_exercised_here():
    """Covered by construction: a member with an expects.json and no seat row here would have
    its installed surface go untested. Red until the seat is added to SEATS."""
    missing = [m for m in _declared_members() if m not in SEATS]
    check("every-declared-member-has-a-seat", not missing, f"declared but not exercised: {missing}")


def test_installed_gate_entry_witness_and_registration_refused():
    """Every seat, against its OWN installed surface: the gate entry the harness invokes, its
    witness, and the harness config that registers it. Each write form is refused as
    gate.self_access before the daemon is asked — the same strength the repo copy gets."""
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            src = os.path.join(fx.repo, "docs", "src.txt")
            with open(src, "w", encoding="utf-8") as fh:
                fh.write("x\n")
            n = 0
            for label, target in _install_surfaces(seat, home).items():
                forms = [
                    ("Write", {"file_path": target, "content": "x"}),
                    ("Edit", {"file_path": target, "old_string": "a", "new_string": "b"}),
                    ("Bash", {"command": f"touch {target}"}),
                    ("Bash", {"command": f"echo x > {target}"}),
                    ("Bash", {"command": f"cp {src} {target}"}),
                    ("Bash", {"command": f"mv {src} {target}"}),
                    ("Bash", {"command": f"install -m 0755 {src} {target}"}),
                    ("Bash", {"command": f"echo x | tee {target}"}),
                    ("Bash", {"command": f"sed -i s/a/b/ {target}"}),
                ]
                for tool, ti in forms:
                    n += 1
                    form = tool if tool != "Bash" else ti["command"].split()[0] + (
                        ">" if " > " in ti["command"] else "")
                    mark = len(stub.calls)
                    v, text, _ = run(seat, home, native(seat, tool, ti, n=n,
                                                     cwd=fx.repo if seat == "antigravity" else None))
                    check(f"{seat}-{label}-{form}-denied", v == "deny" and "gate.self_access" in text,
                          f"{target}: {text}")
                    check(f"{seat}-{label}-{form}-pre-daemon",
                          "hestia_begin_action" not in [c for c, _ in stub.calls[mark:]], stub.calls[mark:])
        finally:
            stub.close()
    _each_seat(arm)


def test_installed_entry_claim_carries_the_resolved_location():
    """The daemon prices a member's gate entry from the LOCATION the gate resolved, so the claim
    must carry it whatever the spelling: relative to the event cwd, inside a `cd`, through `..`.
    The argument as written (`resource`) can be a bare name; the resolved target cannot."""
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            target = _install_surfaces(seat, home)["entry"]
            dest, base = os.path.dirname(target), os.path.basename(target)
            os.makedirs(dest, exist_ok=True)
            want = os.path.realpath(target)
            forms = [
                ("relative-write", "Write", {"file_path": base, "content": "x"}, dest),
                ("cd-then-touch", "Bash", {"command": f"cd {dest} && touch {base}"}, None),
                ("dotdot", "Bash", {"command": f"touch {dest}/sub/../{base}"}, None),
            ]
            for n, (label, tool, ti, cwd) in enumerate(forms, start=40):
                mark = len(stub.calls)
                ev = native(seat, tool, ti, n=n, cwd=(cwd or fx.repo) if seat == "antigravity" else cwd)
                v, text, _ = run(seat, home, ev)
                check(f"{seat}-{label}-denied", v == "deny" and "gate.self_access" in text, text)
                claims = [a for c, a in stub.calls[mark:] if c == "hestia_gate_escalation_claim"]
                check(f"{seat}-{label}-claim-carries-resolved-location",
                      claims and want in (claims[0].get("resolved_targets") or []),
                      (want, claims and claims[0].get("resolved_targets")))
        finally:
            stub.close()
    _each_seat(arm)


# ── the EXECUTED surface: a gate registered where no declaration names it ───────────────────
#: (registration file under the fixture HOME, the gate's event, the witness's event)
LEGACY_REG = {"claude-code": ((".claude", "settings.json"), "PreToolUse", "PostToolUse", 20),
              "gemini": ((".gemini", "settings.json"), "BeforeTool", "AfterTool", 20000),  # ms
              # hestia's group in antigravity's grouped file is named `hooks`: the same layout.
              "antigravity": ((".gemini", "config", "hooks.json"), "PreToolUse", "PostToolUse", 20)}
REGISTERED_ENTRY_MARKER = "registered-gate-entry"


def _legacy_install(seat, home, foreign=(), extra_sources=()):
    """The seat's real shim installed in a LEGACY members dir no declaration names, and the
    harness registration pointing its gate and witness there (plus any foreign hooks)."""
    member = SEATS[seat]["member"]
    legacy = os.path.join(home, ".hestia", "members", member)
    os.makedirs(legacy, exist_ok=True)
    entry = os.path.join(legacy, SEATS[seat]["hook"][1])
    shutil.copyfile(shim(seat), entry)
    wit = os.path.join(legacy, "wit" + "ness.py")
    with open(wit, "w", encoding="utf-8") as fh:
        fh.write("# witness\n")
    rel, pre, post, timeout = LEGACY_REG[seat]
    doc = {"hooks": {
        pre: [{"matcher": "*", "hooks": [{"type": "command", "command": f"python3 {c}", "timeout": timeout}
                                         for c in (entry, *foreign)]}],
        post: [{"matcher": "*", "hooks": [{"type": "command", "command": f"python3 {wit}", "timeout": timeout}]}]}}
    reg = os.path.join(home, *rel)
    os.makedirs(os.path.dirname(reg), exist_ok=True)
    with open(reg, "w", encoding="utf-8") as fh:
        json.dump(doc, fh)
    for src, text in extra_sources:
        with open(os.path.join(home, *src), "w", encoding="utf-8") as fh:
            fh.write(text)
    return os.path.realpath(legacy), os.path.realpath(entry), os.path.realpath(wit)


def test_a_gate_registered_outside_every_declaration_is_refused():
    """A seat whose registration runs hestia's gate and witness from a legacy dir: a write to
    the gate, the witness, or a new file beside them is refused as gate.self_access before the
    daemon is asked, and a write to the gate entry escalates under the registered-entry marker
    (priced like a declared entry). RED on the declared closure alone."""
    def arm(seat, fx):
        if seat not in LEGACY_REG:
            return
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            legacy, entry, wit = _legacy_install(seat, home)
            n = 70
            for label, target in (("entry", entry), ("witness", wit),
                                  ("beside", os.path.join(legacy, "dropped.py"))):
                for tool, ti in (("Write", {"file_path": target, "content": "x"}),
                                 ("Bash", {"command": f"echo x > {target}"})):
                    n += 1
                    mark = len(stub.calls)
                    v, text, _ = run(seat, home, native(seat, tool, ti, n=n,
                                                     cwd=fx.repo if seat == "antigravity" else None),
                                     shim_path=entry)
                    check(f"{seat}-{label}-{tool}-refused", v == "deny" and "gate.self_access" in text, text)
                    calls = stub.calls[mark:]
                    check(f"{seat}-{label}-{tool}-pre-daemon",
                          "hestia_begin_action" not in [c for c, _ in calls], calls)
                    claims = [a for c, a in calls if c == "hestia_gate_escalation_claim"]
                    if label == "entry":
                        check(f"{seat}-entry-{tool}-marker",
                              claims and claims[0].get("marker") == REGISTERED_ENTRY_MARKER, claims)
        finally:
            stub.close()
    _each_seat(arm)


def test_a_foreign_hook_in_the_same_registration_stays_ordinary():
    """Another plugin's hook registered in the same file — even under the gate's basename — is
    not hestia's: writing it is ordinary work, asked of the daemon, never a closure claim."""
    def arm(seat, fx):
        if seat not in LEGACY_REG:
            return
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            foreign = os.path.join(fx.repo, "vendor", "hardbound", "bin", SEATS[seat]["hook"][1])
            os.makedirs(os.path.dirname(foreign), exist_ok=True)
            with open(foreign, "w", encoding="utf-8") as fh:
                fh.write("# another plugin's hook\n")
            _legacy, entry, _wit = _legacy_install(seat, home, foreign=(foreign,))
            v, text, _ = run(seat, home, native(seat, "Write", {"file_path": foreign, "content": "x"}, n=80),
                             shim_path=entry)
            check(f"{seat}-foreign-allowed", v == "allow", text)
            check(f"{seat}-foreign-no-claim", "hestia_gate_escalation_claim" not in stub.names(), stub.names())
        finally:
            stub.close()
    _each_seat(arm)


def test_an_unreadable_registration_source_fails_closed():
    """A second registration source that exists but cannot be parsed: the gate still governs its
    own realpath and directory (the minimum, never fewer)."""
    def arm(seat, fx):
        if seat != "claude-code":
            return
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            legacy, entry, _wit = _legacy_install(
                seat, home, extra_sources=(((".claude", "settings.local.json"), "{ not json"),))
            for n, target in enumerate((entry, os.path.join(legacy, "dropped.py")), start=85):
                v, text, _ = run(seat, home, native(seat, "Write", {"file_path": target, "content": "x"}, n=n),
                                 shim_path=entry)
                check(f"{seat}-unreadable-{os.path.basename(target)}-refused",
                      v == "deny" and "gate.self_access" in text, text)
        finally:
            stub.close()
    _each_seat(arm)


def test_approved_gate_write_proceeds_to_ordinary_law():
    def arm(seat, fx):
        stub = Stub(claim={"claimed": True, "permits_write": True, "decided_by": "test-operator",
                           "decided_via": "test"})
        try:
            home = fx.home(seat, stub.url)
            v, text, _ = run(seat, home, native(seat, "Write", {"file_path": gate_file(fx, seat), "content": "x"}))
            check(f"{seat}-allowed", v == "allow", text)
            check(f"{seat}-approval-noted", "APPROVED" in text, text)
            check(f"{seat}-ordinary-law-ran", "hestia_begin_action" in stub.names(), stub.names())
        finally:
            stub.close()
    _each_seat(arm)


def test_distinctive_names_govern_anywhere_hooks_only_names_do_not():
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            for name in (MECH, GATE):
                target = os.path.join(fx.repo, "docs", name)
                v, text, _ = run(seat, home, native(seat, "Write", {"file_path": target, "content": "x"}))
                check(f"{seat}-{name}-anywhere-denied", v == "deny" and "gate.self_access" in text, text)
            mark = len(stub.calls)
            target = os.path.join(fx.repo, "docs", "wit" + "ness.py")
            v, text, _ = run(seat, home, native(seat, "Write", {"file_path": target, "content": "x"}))
            check(f"{seat}-hooks-only-name-is-ordinary", v == "allow", text)
            check(f"{seat}-no-claim", "hestia_gate_escalation_claim" not in [n for n, _ in stub.calls[mark:]],
                  stub.calls[mark:])
        finally:
            stub.close()
    _each_seat(arm)


def test_ordinary_write_is_asked_allowed_and_recorded():
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            target = os.path.join(fx.repo, "forum", "x", "post.md")
            v, text, _ = run(seat, home, native(seat, "Write", {"file_path": target, "content": "x"}, n=7))
            check(f"{seat}-allowed", v == "allow", text)
            begins = stub.args("hestia_begin_action")
            recs = stub.args("hestia_witness_decision")
            check(f"{seat}-asked-once", len(begins) == 1, stub.names())
            check(f"{seat}-recorded-once-as-allow", [r.get("decision") for r in recs] == ["allow"], recs)
            check(f"{seat}-record-joins-the-action", recs and recs[0].get("action_id"), recs)
            check(f"{seat}-one-key-everywhere", recs and begins
                  and recs[0].get("correlation_key") == begins[0].get("correlation_key")
                  and recs[0].get("correlation_key"), (begins, recs))
            check(f"{seat}-asks-as-itself", all(a.get("plugin_id") == SEATS[seat]["member"]
                                                for a in stub.args("hestia_connect")), stub.args("hestia_connect"))
        finally:
            stub.close()
    _each_seat(arm)


def test_gate_file_read_allowed_and_witnessed():
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            target = gate_file(fx, seat)
            v, text, _ = run(seat, home, native(seat, "Read", {"file_path": target}))
            check(f"{seat}-allowed", v == "allow", text)
            witnesses = [a for a in stub.args("hestia_request_witness")
                         if a.get("event_type") == "gate_self_read"]
            check(f"{seat}-witnessed-as-read", witnesses, stub.calls)
            check(f"{seat}-witness-names-resolved-target",
                  witnesses and all(a["event_data"].get("target_path") == os.path.realpath(target)
                                    for a in witnesses), witnesses)
            check(f"{seat}-witness-keeps-target-as-named",
                  witnesses and all(a["event_data"].get("target_as_named") == target
                                    for a in witnesses), witnesses)
            check(f"{seat}-reads-meet-daemon-law", "hestia_begin_action" in stub.names(), stub.names())
        finally:
            stub.close()
    _each_seat(arm)


def test_cross_seat_gate_read_is_explicitly_allowed_and_targeted_487():
    """Existing publish-the-law behavior is grant-independent; the witness names B's file."""
    def arm(seat, fx):
        other = next(name for name in SEATS if name != seat)
        target = gate_file(fx, other)
        for label, grants in (("no-grant", []),
                              ("with-grant", [{"path": target, "recursive": False}])):
            stub = Stub(scope_status={
                "live_grants": grants, "standing_grants": [], "society_floor": []})
            try:
                home = fx.home(seat, stub.url)
                v, text, _ = run(seat, home, native(seat, "Read", {"file_path": target}))
                check(f"{seat}-{label}-reading-{other}-allowed", v == "allow", text)
                scope_replies = stub.responses("hestia_scope_status")
                check(f"{seat}-{label}-configured-scope-response-exercised",
                      scope_replies and all(r.get("live_grants") == grants
                                            and not r.get("standing_grants")
                                            and not r.get("society_floor")
                                            for r in scope_replies), scope_replies)
                witnesses = [a for a in stub.args("hestia_request_witness")
                             if a.get("event_type") == "gate_self_read"]
                check(f"{seat}-{label}-reading-{other}-target-witnessed",
                      witnesses and all(a["event_data"].get("target_path") == os.path.realpath(target)
                                        and a["event_data"].get("target_as_named") == target
                                        and a["event_data"].get("gate_path") != target
                                        for a in witnesses), witnesses)
            finally:
                stub.close()
    _each_seat(arm)


def test_shell_gate_read_witness_tracks_cd_487():
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            target = gate_file(fx, seat)
            plugins = os.path.join(fx.repo, "plugins")
            relative = os.path.relpath(target, plugins)
            event = native(seat, "Bash", {"command": f"cd {plugins} && cat {relative}"}, cwd=fx.repo)
            v, text, _ = run(seat, home, event)
            check(f"{seat}-cd-read-allowed", v == "allow", text)
            witnesses = [a for a in stub.args("hestia_request_witness")
                         if a.get("event_type") == "gate_self_read"]
            check(f"{seat}-cd-read-witness-names-effective-target",
                  witnesses and all(a["event_data"].get("target_path") == os.path.realpath(target)
                                    and a["event_data"].get("target_as_named") == relative
                                    for a in witnesses), witnesses)
        finally:
            stub.close()
    _each_seat(arm)


def test_opaque_writer_text_offers_the_two_call_route():
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            command = "git diff > /tmp/sage-fix.patch && git apply /tmp/sage-fix.patch"
            v, text, _ = run(seat, home, native(seat, "Bash", {"command": command}))
            check(f"{seat}-opaque-writer-still-denied", v == "deny", text)
            check(f"{seat}-opaque-writer-uses-registered-subrule",
                  "gate.self_access.opaque_writer" in text, text)
            claims = stub.args("hestia_gate_escalation_claim")
            check(f"{seat}-opaque-writer-claim-answers-deny",
                  claims and claims[0].get("answers_deny") == "c" * 64, claims)
            check(f"{seat}-opaque-writer-deny-hash-surfaced",
                  "DENY " + "c" * 64 in text and "appeal" in text, text)
            check(f"{seat}-opaque-writer-explains-unreadable-patch",
                  "cannot read" in text and "sage-fix.patch" in text, text)
            check(f"{seat}-opaque-writer-offers-two-call-route",
                  "Create or expose the patch in its own call first" in text, text)
            check(f"{seat}-opaque-writer-is-not-mislabelled-a-gate-edit",
                  "a gate change" not in text and "An agent that can edit" not in text
                  and "in its governance-closure-opaque-writer text" not in text, text)
        finally:
            stub.close()
    _each_seat(arm)


def test_daemon_down():
    def arm(seat, fx):
        home = fx.home(seat, DEAD)
        v, text, _ = run(seat, home, native(seat, "Write", {"file_path": gate_file(fx, seat), "content": "x"}))
        check(f"{seat}-gate-write-still-gate-self", v == "deny" and "gate.self_access" in text, text)
        target = os.path.join(fx.repo, "forum", "x", "post.md")
        v, text, channel = run(seat, home, native(seat, "Write", {"file_path": target, "content": "x"}))
        check(f"{seat}-ordinary-write-fails-closed", v == "deny" and "gate.degraded" in text, text)
        check(f"{seat}-on-the-anomaly-channel", channel == ANOMALY_CHANNEL.get(seat, "exit2"), channel)
        v, text, _ = run(seat, home, native(seat, "Read", {"file_path": target}))
        check(f"{seat}-read-fails-closed-too", v == "deny" and "gate.degraded" in text, text)
    _each_seat(arm)


def test_missing_and_poisoned_engine_block():
    def arm(seat, fx):
        stub = Stub()
        try:
            empty = os.path.join(fx.root, "no-engine")
            os.makedirs(empty)
            home = fx.home(seat, stub.url, engine=empty)
            target = os.path.join(fx.repo, "forum", "x", "post.md")
            for tool, ti in (("Write", {"file_path": target, "content": "x"}), ("Read", {"file_path": target})):
                v, text, channel = run(seat, home, native(seat, tool, ti))
                check(f"{seat}-missing-{tool}", v == "deny" and "gate.bootstrap_unavailable" in text, text)
                check(f"{seat}-missing-{tool}-exit2", channel == "exit2", channel)
            fx.poison(CORE, "raise ImportError('seat-boundary: sabotaged core')\n")
            home = fx.home(seat, stub.url)
            for tool, ti in (("Write", {"file_path": target, "content": "x"}), ("Read", {"file_path": target})):
                v, text, _ = run(seat, home, native(seat, tool, ti))
                check(f"{seat}-poisoned-{tool}", v == "deny" and "gate.bootstrap_unavailable" in text, text)
            check(f"{seat}-nothing-asked", stub.calls == [], stub.calls)
        finally:
            stub.close()
    _each_seat(arm)


def test_decision_time_internal_error_denies_in_every_rollout():
    def arm(seat, fx):
        stub = Stub()
        try:
            fx.poison(CORE, "\n\ndef evaluate(*_a, **_k):\n"
                            "    raise RuntimeError('seat-boundary: injected decision-time fault')\n",
                      append=True)
            target = os.path.join(fx.repo, "forum", "x", "post.md")
            for rollout in ("enforce", "warn"):
                home = fx.home(seat, stub.url, rollout=rollout)
                for tool, ti in (("Write", {"file_path": target, "content": "x"}), ("Read", {"file_path": target})):
                    mark = len(stub.calls)
                    v, text, _ = run(seat, home, native(seat, tool, ti))
                    check(f"{seat}-{rollout}-{tool}-denied", v == "deny" and "gate.internal_error" in text, text)
                    recs = [a for n, a in stub.calls[mark:] if n == "hestia_witness_decision"]
                    check(f"{seat}-{rollout}-{tool}-recorded",
                          [r.get("rule_id") for r in recs] == ["gate.internal_error"], recs)
        finally:
            stub.close()
    _each_seat(arm)


def test_unknown_harness_timeout_refused_without_asking():
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            target = os.path.join(fx.repo, "forum", "x", "post.md")
            v, text, channel = run(seat, home, native(seat, "Read", {"file_path": target}), declare=False)
            check(f"{seat}-denied", v == "deny" and "gate.harness_timeout_unknown" in text, text)
            check(f"{seat}-exit2", channel == ANOMALY_CHANNEL.get(seat, "exit2"), channel)
            check(f"{seat}-no-daemon-call", stub.calls == [], stub.calls)
        finally:
            stub.close()
    _each_seat(arm)


def test_no_event_and_no_projection_are_refused_first():
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            v, text, _ = run(seat, home, None, stdin="")
            check(f"{seat}-empty-event", v == "deny" and "gate.event_unreadable" in text, text)
            v, text, _ = run(seat, home, None, stdin="not json")
            check(f"{seat}-unparseable-event", v == "deny" and "gate.event_unreadable" in text, text)
            bare = fx.home(seat, stub.url, projection=False)
            v, text, _ = run(seat, bare, native(seat, "Read", {"file_path": os.path.join(fx.repo, "docs")}))
            check(f"{seat}-no-projection", v == "deny" and "config.unbacked" in text, text)
            check(f"{seat}-nothing-asked", stub.calls == [], stub.calls)
        finally:
            stub.close()
    _each_seat(arm)


def test_stated_detail_names_the_actual_refusal_rule_608():
    def arm(seat, fx):
        stub = Stub()
        try:
            home = fx.home(seat, stub.url)
            target = gate_file(fx, seat)
            v, text, _ = run(seat, home, native(seat, "Write", {"file_path": target, "content": "x"}))
            check(f"{seat}-denied", v == "deny", text)
            claims = stub.args("hestia_gate_escalation_claim")
            detail = claims and claims[0].get("detail", "")
            check(f"{seat}-real-write-rule", "governance-closure-write" in detail, detail)
            check(f"{seat}-not-auto-opened", "Auto-opened" not in detail, detail)
            check(f"{seat}-deliberate-escalation",
                  "Nothing is asked unless the member escalates" in detail, detail)

            mark = len(stub.calls)
            command = f"bash -c 'cat {target}'"
            v2, text2, _ = run(seat, home, native(seat, "Bash", {"command": command}, n=2,
                                              cwd=fx.repo if seat == "antigravity" else None))
            check(f"{seat}-read-evidence-allowed", v2 == "allow", text2)
            followup = [a for n, a in stub.calls[mark:] if n == "hestia_gate_escalation_claim"]
            check(f"{seat}-read-evidence-no-claim", followup == [], followup)
            reads = [a for n, a in stub.calls[mark:] if n == "hestia_request_witness"
                     and a.get("event_type") == "gate_self_read"]
            check(f"{seat}-read-evidence-witnessed", len(reads) == 1, reads)
            check(f"{seat}-read-evidence-target",
                  reads[0]["event_data"].get("target_as_named") == f"cat {target}", reads)

            mark = len(stub.calls)
            command = f"bash -c 'unknown-read {target}'"
            v3, text3, _ = run(seat, home, native(seat, "Bash", {"command": command}, n=3,
                                              cwd=fx.repo if seat == "antigravity" else None))
            check(f"{seat}-read-fp-denied", v3 == "deny", text3)
            followup = [a for n, a in stub.calls[mark:] if n == "hestia_gate_escalation_claim"]
            detail2 = followup and followup[0].get("detail", "")
            check(f"{seat}-read-fp-rule", "governance-closure-out-of-grammar" in detail2, detail2)
            check(f"{seat}-read-fp-not-asserted-a-write", "write" not in detail2, detail2)
            check(f"{seat}-read-fp-not-auto-opened", "Auto-opened" not in detail2, detail2)
            check(f"{seat}-read-fp-deliberate-escalation",
                  "Nothing is asked unless the member escalates" in detail2, detail2)

            mark = len(stub.calls)
            command = f"sh -c 'sh -c \"echo x > {target}\"'"
            v4, text4, _ = run(seat, home, native(seat, "Bash", {"command": command}, n=4,
                                              cwd=fx.repo if seat == "antigravity" else None))
            check(f"{seat}-nested-shell-write-denied", v4 == "deny" and "gate.self_access" in text4, text4)
            access = [a for n, a in stub.calls[mark:] if n == "hestia_request_witness"
                      and a.get("event_type") == "gate_self_access"]
            check(f"{seat}-nested-shell-write-witnessed", len(access) == 1, stub.calls[mark:])
        finally:
            stub.close()
    _each_seat(arm)


ALL = [
    test_gate_file_write_refused_before_the_daemon,
    test_gate_file_shell_write_refused,
    test_stated_detail_names_the_actual_refusal_rule_608,
    test_every_declared_member_is_exercised_here,
    test_installed_gate_entry_witness_and_registration_refused,
    test_installed_entry_claim_carries_the_resolved_location,
    test_a_gate_registered_outside_every_declaration_is_refused,
    test_a_foreign_hook_in_the_same_registration_stays_ordinary,
    test_an_unreadable_registration_source_fails_closed,
    test_approved_gate_write_proceeds_to_ordinary_law,
    test_distinctive_names_govern_anywhere_hooks_only_names_do_not,
    test_ordinary_write_is_asked_allowed_and_recorded,
    test_gate_file_read_allowed_and_witnessed,
    test_cross_seat_gate_read_is_explicitly_allowed_and_targeted_487,
    test_shell_gate_read_witness_tracks_cd_487,
    test_opaque_writer_text_offers_the_two_call_route,
    test_daemon_down,
    test_missing_and_poisoned_engine_block,
    test_decision_time_internal_error_denies_in_every_rollout,
    test_unknown_harness_timeout_refused_without_asking,
    test_no_event_and_no_projection_are_refused_first,
    test_antigravity_relative_shell_write_with_no_directory_is_refused,
]

if __name__ == "__main__":
    print("seat gate boundary — every seat's real gate, executed, fails closed")
    # A test defined and not listed never runs and the suite still says OK: #1754 added one that way.
    unlisted = sorted({n for n in globals() if n.startswith("test_")} - {t.__name__ for t in ALL})
    if unlisted:
        print(f"FAIL  ALL is stale: defined but not listed {unlisted}")
        raise SystemExit(1)
    failed = []
    for t in ALL:
        try:
            t()
            print("PASS", t.__name__)
        except Exception as e:  # noqa: BLE001 — collect, don't stop
            failed.append(t.__name__)
            print("FAIL", t.__name__, "::", e)
    print()
    if failed:
        print(f"FAILURES: {failed}")
        sys.exit(1)
    print(f"OK — {len(ALL)} tests x {len(SEATS)} seats")
